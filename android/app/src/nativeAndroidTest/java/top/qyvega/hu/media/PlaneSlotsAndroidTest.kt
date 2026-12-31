package top.qyvega.hu.media

import android.graphics.PixelFormat
import android.media.ImageReader
import android.opengl.GLES20 as GL
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test
import top.qyvega.hu.isTestEmulator
import java.nio.ByteBuffer
import kotlin.math.abs

/** Synthetic textures only. Exercise crop, omitted outputs, retained regions
 * and explicit holds independently of codec output and network scheduling. */
class PlaneSlotsAndroidTest {
    @Test fun sparseBandsKeepTheirPixelsAndNeverBorrowLiveTextures() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("huMedia") == "true")
        assertTrue(isTestEmulator())
        val target = ImageReader.newInstance(96, 60, PixelFormat.RGBA_8888, 2)
        val gpu = StripeCompositor(96, 60, 4)
        val occupied = mutableSetOf<Int>()

        fun stage(token: Int, base: Int, w: Int = 100, h: Int = 20) {
            val image = gpu.planes
            assertSame(image, gpu.planes) // an empty decoder poll keeps its slot
            for (plane in 0..2) {
                if (token <= 16) assertTrue(occupied.add(image[plane]))
                val data = ByteBuffer.allocateDirect(w * h)
                repeat(h) { row ->
                    repeat(w) { col ->
                        data.put(when {
                            plane != 0 -> 128
                            row >= 16 || col >= 96 -> 250 // codec padding must stay invisible
                            else -> base + row
                        }.toByte())
                    }
                }
                data.flip()
                GL.glActiveTexture(GL.GL_TEXTURE0 + plane)
                GL.glBindTexture(GL.GL_TEXTURE_2D, image[plane])
                GL.glTexImage2D(GL.GL_TEXTURE_2D, 0, GL.GL_LUMINANCE, w, h, 0,
                    GL.GL_LUMINANCE, GL.GL_UNSIGNED_BYTE, data)
            }
            GL.glActiveTexture(GL.GL_TEXTURE0)
            assertEquals(GL.GL_NO_ERROR, GL.glGetError())
            intArrayOf(w, h, 1, 13, 1, 1).copyInto(image, 4)
            gpu.stagePlanar(token)
        }

        fun read(base: IntArray) {
            val start = SystemClock.elapsedRealtime()
            var frame = target.acquireNextImage()
            while (frame == null && SystemClock.elapsedRealtime() - start < 2000) {
                SystemClock.sleep(2)
                frame = target.acquireNextImage()
            }
            checkNotNull(frame).use { image ->
                val plane = image.planes.single()
                val bytes = plane.buffer
                repeat(60) { row ->
                    val expected = base[row / 16] + row % 16
                    for (x in intArrayOf(0, 31, 95)) {
                        val at = row * plane.rowStride + x * plane.pixelStride
                        repeat(3) { channel ->
                            val value = bytes[at + channel].toInt() and 255
                            assertTrue("x=$x y=$row expected=$expected actual=$value", abs(value - expected) <= 1)
                        }
                    }
                }
            }
        }

        try {
            gpu.open(target.surface, p3 = false, wide = false, handler = Handler(Looper.getMainLooper()),
                usePlanes = true, keepPlanes = true) { error("No external codec texture") }
            val bands = intArrayOf(24, 72, 120, 168)
            repeat(4) { stage(it + 1, bands[it]) }
            gpu.present(intArrayOf(1, 16, 0, 1, 1, 2, 2, 3, 3, 4), true)
            read(bands)

            for (token in 5..16) stage(token, if (token == 16) 208 else 200)
            assertFalse(gpu.canStage)
            assertEquals(48, occupied.size)
            assertTrue(runCatching { gpu.planes }.exceptionOrNull() is IllegalStateException)
            for (token in 5..15) gpu.discard(token)
            assertTrue(gpu.canStage)
            gpu.present(intArrayOf(2, 16, 1, 16), false)
            target.acquireNextImage()?.use { fail("Held frame was visible") }
            gpu.draw()
            bands[1] = 208
            read(bands)

            stage(17, 42, 96, 16)
            gpu.present(intArrayOf(3, 16, 3, 17), true)
            bands[3] = 42
            read(bands)
        } finally {
            gpu.close()
            target.close()
        }
    }
}
