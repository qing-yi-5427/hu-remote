package top.qyvega.hu.media

import android.graphics.Color
import android.graphics.PixelFormat
import android.media.ImageReader
import android.os.Handler
import android.os.HandlerThread
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference

// One generated solid image per producer signal. No device screen reads.
class StripeDiscardAndroidTest {
    @Test fun obsoleteOutputsConsumeOneImageWithoutOccupyingSlots() {
        val thread = HandlerThread("Hu test GL").apply { start() }
        val handler = Handler(thread.looper)
        val compositor = StripeCompositor(96, 64, 4)
        val target = ImageReader.newInstance(96, 64, PixelFormat.RGBA_8888, 2)
        val completed = CountDownLatch(1)
        val errors = AtomicReference<Throwable?>()
        val bands = intArrayOf(Color.RED, Color.YELLOW, Color.GREEN, Color.BLUE)
        var token = 0
        var acquired = 0
        fun guard(body: () -> Unit) {
            if (errors.get() != null) return
            try { body() } catch (error: Throwable) {
                errors.compareAndSet(null, error)
                completed.countDown()
            }
        }
        fun submit() {
            val input = checkNotNull(compositor.input)
            val canvas = input.lockCanvas(null)
            try {
                canvas.drawColor(if (token < 20) Color.MAGENTA else bands[token - 20])
            } finally {
                input.unlockCanvasAndPost(canvas)
            }
        }
        try {
            target.setOnImageAvailableListener({ reader ->
                guard {
                    checkNotNull(reader.acquireNextImage()).use { image ->
                        val plane = image.planes.single()
                        val bytes = plane.buffer
                        bands.forEachIndexed { stripe, color ->
                            val at = (16 * stripe + 8) * plane.rowStride + 48 * plane.pixelStride
                            val expected = intArrayOf(Color.red(color), Color.green(color), Color.blue(color))
                            expected.forEachIndexed { channel, value ->
                                val actual = bytes[at + channel].toInt() and 255
                                assertTrue("stripe $stripe channel $channel", kotlin.math.abs(actual - value) <= 16)
                            }
                        }
                        assertEquals(24, acquired)
                        assertEquals(24, token)
                    }
                    completed.countDown()
                }
            }, handler)
            handler.post {
                guard {
                    compositor.open(target.surface, p3 = true, wide = false, handler = handler) {
                        guard {
                            ++token
                            val discard = token <= 20
                            compositor.stage(token, 96, 16, discard) { ++acquired }
                            assertEquals(token, acquired)
                            assertTrue(compositor.canStage)
                            if (token == 20) {
                                // A discarded token must be impossible to commit.
                                val result = runCatching { compositor.present(intArrayOf(1, 16, 0, token), false) }
                                assertTrue(result.exceptionOrNull() is IllegalStateException)
                            }
                            if (token == 24) {
                                compositor.present(intArrayOf(2, 16, 0, 21, 1, 22, 2, 23, 3, 24), true)
                            } else submit()
                        }
                    }
                    submit()
                }
            }
            assertTrue("no complete synthetic image", completed.await(8, TimeUnit.SECONDS))
            errors.get()?.let { throw it }
        } finally {
            target.setOnImageAvailableListener(null, null)
            handler.post {
                try { compositor.close() } finally { target.close() }
            }
            thread.quitSafely()
            thread.join(2000)
        }
    }
}
