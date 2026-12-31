package top.qyvega.hu.media

import android.app.Presentation
import android.graphics.Color
import android.graphics.PixelFormat
import android.graphics.drawable.ColorDrawable
import android.hardware.display.DisplayManager
import android.media.ImageReader
import android.os.SystemClock
import android.view.Display
import android.view.SurfaceView
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager.LayoutParams
import android.widget.FrameLayout
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.filters.SdkSuppress
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import java.util.concurrent.CountDownLatch
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import kotlin.math.abs

@RunWith(AndroidJUnit4::class)
@SdkSuppress(minSdkVersion = 34)
class RawSurfaceAndroidTest {
    private val instrument = InstrumentationRegistry.getInstrumentation()
    private val replies = LinkedBlockingQueue<String>()
    private lateinit var layers: FrameLayout
    private lateinit var raw: RawSurface
    private val origin = IntArray(2)

    private companion object {
        const val W = 64
        const val H = 48
        const val LEFT = 24
        const val TOP = 16
        const val SCALE = 2
    }

    // Propagate assertions on the test thread without crashing the target's main looper.
    private fun main(block: () -> Unit) {
        var failure: Throwable? = null
        instrument.runOnMainSync { failure = runCatching(block).exceptionOrNull() }
        failure?.let { throw it }
    }

    // The EGL producer is a child SurfaceControl, not the holder's own buffer.
    // Compose just this private display. Never mirror or read the device display.
    private fun withDisplay(test: (ImageReader) -> Unit) {
        val context = instrument.targetContext
        val manager = checkNotNull(context.getSystemService(DisplayManager::class.java))
        ImageReader.newInstance(320, 240, PixelFormat.RGBA_8888, 3).use { reader ->
            val virtual = checkNotNull(manager.createVirtualDisplay("Hu RAW test", 320, 240, 160,
                reader.surface, DisplayManager.VIRTUAL_DISPLAY_FLAG_OWN_CONTENT_ONLY or
                    DisplayManager.VIRTUAL_DISPLAY_FLAG_PRESENTATION))
            var dialog: Presentation? = null
            try {
                val display = checkNotNull(virtual.display)
                check(display.displayId != Display.DEFAULT_DISPLAY && display.flags and Display.FLAG_PRIVATE != 0)
                val ready = CountDownLatch(1)
                main {
                    val host = Presentation(context, display, android.R.style.Theme_Material_NoActionBar_Fullscreen)
                    dialog = host
                    checkNotNull(host.window).apply {
                        addFlags(LayoutParams.FLAG_NOT_FOCUSABLE or LayoutParams.FLAG_NOT_TOUCHABLE)
                        setWindowAnimations(0)
                        setBackgroundDrawable(ColorDrawable(Color.CYAN))
                        setDecorFitsSystemWindows(false)
                    }
                    layers = FrameLayout(host.context).apply {
                        setBackgroundColor(Color.CYAN)
                        addOnLayoutChangeListener { _, _, _, _, _, _, _, _, _ -> ready.countDown() }
                    }
                    host.setContentView(layers)
                    host.show()
                }
                assertTrue("test display layout timed out", ready.await(5, TimeUnit.SECONDS))
                main {
                    assertEquals(display.displayId, layers.display?.displayId)
                    layers.getLocationOnScreen(origin)
                }
                test(reader)
            } finally {
                try {
                    main {
                        if (::raw.isInitialized) raw.close()
                        dialog?.dismiss()
                    }
                } finally {
                    virtual.release()
                }
            }
        }
    }

    private fun open() {
        raw = RawSurface(layers, W, H, LEFT, TOP, W * SCALE, H * SCALE) { replies.add(it) }
    }

    private fun rgba(w: Int, h: Int, pixel: (Int, Int) -> Int): ByteArray {
        val bytes = ByteArray(28 + w * h * 4) { 0x5a }
        var index = 28
        for (y in 0 until h) for (x in 0 until w) {
            val color = pixel(x, y)
            bytes[index++] = Color.red(color).toByte()
            bytes[index++] = Color.green(color).toByte()
            bytes[index++] = Color.blue(color).toByte()
            bytes[index++] = 0xff.toByte()
        }
        return bytes
    }

    private val full = rgba(W, H) { x, y ->
        if (y < H / 2) { if (x < W / 2) Color.RED else Color.GREEN }
        else { if (x < W / 2) Color.BLUE else Color.YELLOW }
    }
    private val patch = rgba(12, 8) { _, _ -> Color.MAGENTA }

    private fun reply(message: String) = assertEquals(message, replies.poll(5, TimeUnit.SECONDS))

    // A swap acknowledgement can precede composition. Require all samples in the same image.
    private fun pixels(reader: ImageReader, patches: Int = 0, cleared: Boolean = false) {
        val points = listOf(
            Triple(-3, -3, Color.CYAN), Triple(W + 2, H + 2, Color.CYAN),
            Triple(2, 2, Color.RED), Triple(W - 3, H - 3, Color.YELLOW),
            Triple(W - 3, 2, if (patches >= 1) Color.MAGENTA else Color.GREEN),
            Triple(W - 15, 2, Color.GREEN), Triple(W - 3, 10, Color.GREEN),
            Triple(2, H - 3, if (patches >= 2) Color.MAGENTA else Color.BLUE),
            Triple(14, H - 3, Color.BLUE), Triple(2, H - 11, Color.BLUE)
        )
        val deadline = SystemClock.uptimeMillis() + 5000
        var reason = "no composed image"
        while (SystemClock.uptimeMillis() < deadline) {
            reader.acquireLatestImage()?.use { image ->
                val plane = image.planes.single()
                val bytes = plane.buffer
                val mismatch = points.firstOrNull { (x, y, color) ->
                    val at = (origin[1] + TOP + y * SCALE) * plane.rowStride +
                        (origin[0] + LEFT + x * SCALE) * plane.pixelStride
                    val expected = if (cleared) Color.CYAN else color
                    (0..2).any { channel ->
                        val actual = bytes[at + channel].toInt() and 255
                        val wanted = (expected ushr (16 - 8 * channel)) and 255
                        abs(actual - wanted) > 16
                    }
                }
                if (mismatch == null) return
                reason = "unexpected color at (${mismatch.first}, ${mismatch.second})"
            }
            SystemClock.sleep(16)
        }
        fail(reason)
    }

    private fun assertClosed() {
        // Removal is posted to the main queue. A second main turn also tests late messages.
        main {
            assertEquals(0, layers.childCount)
            raw.submit(1, 0, 0, W, H, full)
            raw.submit(0, 0, 0, 0, 0, ByteArray(0))
            raw.close()
        }
        assertNull(replies.poll(100, TimeUnit.MILLISECONDS))
    }

    @Test fun fullFrameThenEdgePatchPreservesNeighborsAndCloseHidesLayer() = withDisplay { reader ->
        main {
            open()
            val surface = layers.getChildAt(0) as SurfaceView
            assertFalse(surface.isFocusable || surface.isClickable)
            raw.submit(1, 0, 0, W, H, full)
        }
        reply("14 1")
        pixels(reader)
        main { raw.submit(2, W - 12, 0, 12, 8, patch) }
        reply("14 2")
        pixels(reader, patches = 1)
        main {
            // Three outstanding updates must be accepted and acknowledged in order.
            for (token in 3..5) raw.submit(token, 0, H - 8, 12, 8, patch)
        }
        for (token in 3..5) reply("14 $token")
        pixels(reader, patches = 2)
        main {
            raw.submit(6, 0, 0, W, H, full)
            raw.close() // No queued acknowledgement may escape after close.
        }
        assertClosed()
        pixels(reader, cleared = true)
    }

    @Test fun detachingLiveSurfaceFailsOnceAndAllowsReuseOfParent() = withDisplay { reader ->
        main { open(); raw.submit(1, 0, 0, W, H, full) }
        reply("14 1")
        pixels(reader)
        main { layers.removeAllViews() }
        reply("5 2")
        assertClosed()
        pixels(reader, cleared = true)
        main {
            // Reopening the same physical viewport in an RTL layout must
            // preserve the pixel locations and the remote pointer mapping.
            layers.layoutDirection = android.view.View.LAYOUT_DIRECTION_RTL
            open()
            raw.submit(1, 0, 0, W, H, full)
        }
        reply("14 1")
        pixels(reader)
    }

    @Test fun transientStartupLayoutValidatesSeedBeforeRetryAndNeverAttachesStaleLayer() = withDisplay { reader ->
        main {
            val web = View(layers.context)
            val parent = layers.parent as ViewGroup
            parent.addView(web)
            fun attempt(displayWidth: Int = W * SCALE) {
                raw = RawSurface(layers, W, H, LEFT, TOP, displayWidth, H * SCALE, web) { replies.add(it) }
            }
            fun retry() {
                assertEquals(0, layers.childCount)
                assertTrue(replies.isEmpty())
                raw.submit(1, 0, 0, W, H, full)
                assertEquals("5 2", replies.poll())
                raw.submit(1, 0, 0, W, H, full)
                assertTrue(replies.isEmpty())
            }
            web.layout(layers.left, layers.top, layers.right - 1, layers.bottom)
            attempt()
            retry()
            web.layout(layers.left, layers.top, layers.right, layers.bottom)
            attempt(layers.width - LEFT + 1)
            retry()
            web.visibility = View.INVISIBLE
            attempt()
            retry()
            attempt()
            raw.submit(1, 0, 0, W, H, full.copyOf(full.size - 1))
            assertEquals("5 1", replies.poll())
            attempt()
            raw.close()
            raw.submit(1, 0, 0, W, H, full)
            assertTrue(replies.isEmpty())
            web.visibility = View.VISIBLE
            val retiring = View(layers.context)
            layers.addView(retiring)
            attempt()
            layers.removeView(retiring)
            retry()
            attempt()
            assertEquals(1, layers.childCount)
            raw.submit(1, 0, 0, W, H, full)
        }
        reply("14 1")
        pixels(reader)
    }

    @Test fun malformedOrOutOfSequenceUpdatesAndQueueOverflowAreTerminal() = withDisplay {
        main {
            for ((width, height, left) in listOf(Triple(0, H, LEFT),
                Triple(2048, 1024, LEFT), Triple(W, H, -1), Triple(W, H, Int.MAX_VALUE))) {
                val error = runCatching {
                    RawSurface(layers, width, height, left, TOP, W, H) { replies.add(it) }.close()
                }.exceptionOrNull()
                assertTrue("invalid desktop accepted", error is IllegalArgumentException)
            }
            assertEquals(0, layers.childCount)
        }
        val invalid = listOf<RawSurface.() -> Unit>(
            { submit(1, 0, 0, 12, 8, patch) },
            { submit(1, 0, 0, W, H, full.copyOf(full.size - 1)) },
            { submit(1, 0, 0, W, H, full.copyOf(full.size + 1)) },
            { submit(0, 0, 0, W, H, full) },
            { submit(1, 0, 0, W, H, full); submit(1, 0, 0, 12, 8, patch) },
            { submit(1, 0, 0, W, H, full); submit(3, 0, 0, 12, 8, patch) },
            { submit(1, 0, 0, W, H, full); submit(2, Int.MAX_VALUE, 0, 12, 8, patch) },
            { submit(1, 0, 0, W, H, full); submit(2, 0, H - 7, 12, 8, patch) },
            { for (token in 1..4) submit(token, 0, 0, W, H, full) }
        )
        for (send in invalid) {
            // One main turn prevents render callbacks from draining the three outstanding slots.
            main { open(); raw.send() }
            reply("5 1")
            assertClosed()
        }
    }
}
