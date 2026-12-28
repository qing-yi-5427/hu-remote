package top.qyvega.hu.media

import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test
import top.qyvega.hu.SessionNative
import top.qyvega.hu.isTestEmulator
import java.io.DataInputStream
import java.io.IOException
import java.nio.ByteBuffer
import java.util.concurrent.Semaphore
import java.util.concurrent.TimeUnit

/** Exercise native credits and detached frames without a GL context. Only
 * reference-only outputs may be resolved without a current EGL surface. */
class HevcWorkerAndroidTest {
    private fun reject(call: () -> Unit) {
        try {
            call()
            fail("accepted invalid HEVC operation")
        } catch (_: IOException) {}
    }

    @Test fun restartWithOutstandingOrUnconsumedFrames() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("huMedia") == "true")
        assertTrue(isTestEmulator())
        val assets = InstrumentationRegistry.getInstrumentation().context.assets
        val units = assets.open("media-hevc444-640x384.bin").use { stream ->
            val input = DataInputStream(stream.buffered())
            List(3) {
                val unit = ByteArray(input.readInt().also { check(it in 1..1_048_576) })
                input.readFully(unit)
                ByteBuffer.allocateDirect(unit.size).apply { put(unit); flip() }
            }
        }
        val info = IntArray(10)
        fun submit(token: Int) {
            val buffer = units[token - 1]
            assertTrue(SessionNative.queueHevc(0, 0, 0, token, buffer.remaining(), buffer))
        }

        repeat(12) { iteration ->
            val signal = Semaphore(0)
            assertTrue(SessionNative.startHevc(640, 384) { signal.release() })
            try {
                assertEquals(-1, SessionNative.pollHevc(info))
                reject { SessionNative.openHevc(640, 384) }
                reject { SessionNative.resolveHevc(null) }
                reject { SessionNative.queueHevc(0, 0, 0, 1, units[0].capacity() + 1, units[0]) }
                submit(1)
                submit(2)
                // Even when the CPU completes both, only the owner can
                // consume a credit. The third packet must remain rejected.
                reject { submit(3) }
                if (iteration % 4 == 0) return@repeat
                assertTrue(signal.tryAcquire(2, 3, TimeUnit.SECONDS))
                if (iteration % 4 == 1) return@repeat
                assertEquals(1, SessionNative.pollHevc(info))
                assertArrayEquals(intArrayOf(640, 96, 12, 13, 1, 0), info.copyOfRange(4, 10))
                reject { SessionNative.pollHevc(info) }
                reject { SessionNative.resolveHevc(info) } // zero texture names
                if (iteration % 4 == 2) return@repeat
                SessionNative.resolveHevc(null)
                submit(3)
                assertEquals(2, SessionNative.pollHevc(info))
                SessionNative.resolveHevc(null)
                assertTrue(signal.tryAcquire(3, TimeUnit.SECONDS))
                assertEquals(3, SessionNative.pollHevc(info))
                SessionNative.resolveHevc(null)
                assertEquals(-1, SessionNative.pollHevc(info))
            } finally {
                SessionNative.closeHevc()
                SessionNative.closeHevc()
            }
        }
        reject { SessionNative.pollHevc(info) }
        assertTrue(SessionNative.openHevc(640, 384))
        try {
            reject { SessionNative.startHevc(640, 384) {} }
        } finally {
            SessionNative.closeHevc()
        }
    }
}
