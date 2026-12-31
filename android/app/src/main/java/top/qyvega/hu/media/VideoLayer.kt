package top.qyvega.hu.media

import android.graphics.Color
import android.graphics.Rect
import android.graphics.SurfaceTexture
import android.os.Build
import android.os.SystemClock
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.TextureView
import android.view.View
import android.widget.FrameLayout
import java.io.Closeable
import java.lang.ref.WeakReference
import kotlin.math.ceil
import kotlin.math.floor

internal class VideoLayer(
    private val parent: FrameLayout,
    private val width: Int,
    private val height: Int,
    private val stripes: Int,
    flags: Int,
    previousLayer: VideoLayer?,
    private val reply: (String) -> Unit,
    feed: VideoFeed? = null,
) : TextureView.SurfaceTextureListener, SurfaceHolder.Callback, Closeable {
    private object Retiring
    private val frame = FrameLayout(parent.context)
    private val native = feed != null
    // Android 14 introduced attachment-based SurfaceView lifetime. Direct
    // H.264 can stay on a compositor plane while the app is backgrounded.
    // A same-size restart can keep direct output. Don't use overlapping
    // surfaces for resizes, unconfirmed first pictures or multi-stripe video.
    // Bit 3 requests the ordinary TextureView path after a replacement
    // could not present its first frame on a second compositor plane.
    private val replacing: WeakReference<VideoLayer>? = if (flags and 8 == 0 && stripes == 1 &&
        previousLayer?.canReplace(width, height) == true) WeakReference(previousLayer) else null
    private val direct = flags and 8 == 0 && Build.VERSION.SDK_INT >= 34 && stripes == 1 &&
        (replacing != null || (0 until parent.childCount).all { parent.getChildAt(it).tag === Retiring })
    private val texture: View = if (direct) SurfaceView(parent.context) else TextureView(parent.context)
    private val rates = if (direct) feed?.outputTiming?.rates else null
    private val nativeTexture = !direct && feed?.activeCadence == true
    // A fully transparent view may not acquire a SurfaceTexture. Keep an
    // opaque cover until the encrypted virtual-display gate approves reveal.
    private val cover = View(parent.context)
    private val decoder = VideoDecoder(width, height, stripes, flags, reply,
        if (direct) ::rendered else null, replacing != null, feed)
    private val measure = flags and 4 != 0
    private var updates = 0
    private var refreshHz = 0f
    private var previous = 0L
    private val intervals = IntArray(120)
    private val placement = VideoPlacement()
    private var closed = false
    private var lost = false
    private var presented = false
    private var background = false

    private fun canReplace(w: Int, h: Int): Boolean = direct && !closed && !lost && presented &&
        width == w && height == h && frame.visibility == View.VISIBLE && cover.visibility == View.GONE

    init {
        MediaLifetime.initialize({ close() }) { attach() }
    }

    private fun attach() {
        // A second SurfaceView may show through the first one's window hole.
        // Queue the pause before the surface can be attached. A paused codec
        // still acknowledges commits but keeps the latest buffer off screen
        // until the viewer authorizes a non-empty placement.
        if (replacing != null) decoder.pause(true)
        frame.setBackgroundColor(Color.BLACK)
        if (texture is SurfaceView && Build.VERSION.SDK_INT >= 34) {
            if (rates?.panelVote == true && Build.VERSION.SDK_INT >= 35) {
                texture.requestedFrameRate = View.REQUESTED_FRAME_RATE_CATEGORY_HIGH
                frame.requestedFrameRate = View.REQUESTED_FRAME_RATE_CATEGORY_HIGH
            }
            texture.setSurfaceLifecycle(SurfaceView.SURFACE_LIFECYCLE_FOLLOWS_ATTACHMENT)
            texture.holder.setFixedSize(width, height)
            texture.holder.addCallback(this)
        } else {
            // A texture is sampled by the app window on its frame cadence.
            // A vote on the producer alone never reaches that window on
            // devices assigning an idle 30 Hz cadence to its View hierarchy.
            if (nativeTexture && Build.VERSION.SDK_INT >= 35) {
                texture.requestedFrameRate = View.REQUESTED_FRAME_RATE_CATEGORY_HIGH
                frame.requestedFrameRate = View.REQUESTED_FRAME_RATE_CATEGORY_HIGH
            }
            (texture as TextureView).surfaceTextureListener = this
        }
        texture.pivotX = 0f
        texture.pivotY = 0f
        frame.addView(texture, FrameLayout.LayoutParams(width, height))
        cover.setBackgroundColor(Color.BLACK)
        frame.addView(cover, FrameLayout.LayoutParams(-1, -1))
        // A replacement warms up underneath the last good desktop.
        parent.addView(frame, 0, FrameLayout.LayoutParams(-1, -1))
    }

    override fun surfaceCreated(holder: SurfaceHolder) {
        if (rates == null) {
            runCatching { holder.surface.setFrameRate(60f, Surface.FRAME_RATE_COMPATIBILITY_DEFAULT) }
        } else {
            rates.vote(texture.display?.mode?.refreshRate) {
                holder.surface.setFrameRate(it, Surface.FRAME_RATE_COMPATIBILITY_DEFAULT)
            }
        }
        decoder.start(holder.surface)
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) = Unit

    override fun surfaceDestroyed(holder: SurfaceHolder) = lostSurface()

    override fun onSurfaceTextureAvailable(surface: SurfaceTexture, w: Int, h: Int) {
        val producer = Surface(surface)
        val active = if (nativeTexture) texture.display?.mode?.refreshRate else null
        val rate = active?.takeIf { it in 60f..240f } ?: 60f
        runCatching { producer.setFrameRate(rate, Surface.FRAME_RATE_COMPATIBILITY_DEFAULT) }
        decoder.start(producer)
    }

    override fun onSurfaceTextureSizeChanged(surface: SurfaceTexture, w: Int, h: Int) = Unit

    override fun onSurfaceTextureUpdated(surface: SurfaceTexture) {
        rendered(SystemClock.elapsedRealtimeNanos())
    }

    private fun updateDisplayRate() {
        val display = texture.display
        val assigned = display?.refreshRate
        rates?.read(display?.mode?.refreshRate, assigned)
        val rate = assigned?.takeIf { it in 60f..240f } ?: 60f
        if (rate == refreshHz) return
        refreshHz = rate
        decoder.visible(rate)
    }

    private fun rendered(now: Long) {
        if (closed || lost || now <= previous) return
        val resumed = previous != 0L && now - previous >= 500_000_000L
        if (previous != 0L) intervals[(updates - 1) % intervals.size] = ((now - previous) / 1000).coerceAtMost(10_000_000).toInt()
        previous = now
        ++updates
        if (updates == 1) reply("6 1 0 0")
        if (presented && direct && (resumed || updates % 60 == 0)) updateDisplayRate()
        if (updates % 10 == 0) {
            val times = intervals.copyOf(minOf(updates - 1, intervals.size)).apply { sort() }
            val p95 = times[(times.size * 95 - 1) / 100]
            val hz = (10_000_000L * times.size / times.sumOf { it.toLong() }.coerceAtLeast(1))
            // Debug trials receive actual callback intervals. Ten per
            // message keeps the normal callback rate and avoids extra IPC.
            val detail = if (measure) buildString {
                val end = updates - 1
                for (i in maxOf(0, end - 10) until end) append(' ').append(intervals[i % intervals.size])
            } else {
                // Reuse this bounded sample. No extra bridge messages or
                // frame-by-frame logging on a normal connection.
                " ${times.count { it > 50_000 }} ${times.size}"
            }
            val pacing = if (native && !measure) " ${decoder.spreadCount} ${decoder.spreadMaxUs}" else ""
            reply("6 $updates $p95 $hz$detail$pacing")
        }
        reveal()
    }

    override fun onSurfaceTextureDestroyed(surface: SurfaceTexture): Boolean {
        lostSurface()
        return true
    }

    private fun lostSurface() {
        if (!closed && !lost) {
            lost = true
            MediaLifetime.surfaceLosses.incrementAndGet()
            decoder.close()
            MediaLifetime.release { cancelPlacement() }
            reply("5 2")
        }
    }

    fun decode(token: Int, key: Boolean, data: ByteArray) = decoder.decode(token, key, data.size - 16, data)
    fun decode(token: Int, key: Boolean, size: Int, restart: Boolean = false) =
        decoder.decode(token, key, size, restart = restart)
    fun present(words: IntArray) = decoder.present(words)
    fun discard(token: Int) = decoder.discard(token)
    fun omit(tokens: IntArray) = decoder.omit(tokens)
    fun hold() = decoder.close()

    // Suspension only affects the last step of an authorized presentation.
    // Keep decoding references and the newest complete picture off screen.
    fun background(value: Boolean) {
        if (closed || lost || background == value) return
        background = value
        if (presented && cover.visibility == View.GONE) decoder.pause(value)
    }

    fun place(serial: Int, rect: IntArray?) {
        if (closed || lost) return
        if (rect == null) {
            cancelPlacement()
            cover.visibility = View.VISIBLE
            decoder.pause(true)
            reply("4 $serial 0")
            return
        }
        require(rect.all { it in -131072..131072 } && rect[2] > 0 && rect[3] > 0 && rect[6] > 0 && rect[7] > 0)
        val sx = rect[2].toFloat() / width
        val sy = rect[3].toFloat() / height
        texture.translationX = rect[0].toFloat()
        texture.translationY = rect[1].toFloat()
        texture.scaleX = sx
        texture.scaleY = sy
        val x = rect[4] - rect[0]
        val y = rect[5] - rect[1]
        texture.clipBounds = Rect(
            floor(x / sx).toInt().coerceAtLeast(0),
            floor(y / sy).toInt().coerceAtLeast(0),
            ceil((x + rect[6]) / sx).toInt().coerceAtMost(width),
            ceil((y + rect[7]) / sy).toInt().coerceAtMost(height),
        )
        // Coalesce only after applying the latest coordinates. Continuous
        // movement must not postpone the first decoder release indefinitely.
        if (!placement.request(serial)) return
        // A retiring layer can still receive its own viewport updates.
        // Only a new, previously cancelled handoff may show itself here.
        if (!presented && replacing != null) frame.visibility = View.VISIBLE
        if (replacing != null && !presented && frame.isHardwareAccelerated) {
            // Do not release a buffer at the unscaled default location.
            frame.viewTreeObserver.registerFrameCommitCallback { commitPlace(serial) }
            frame.invalidate()
            return
        }
        commitPlace(serial)
    }

    private fun commitPlace(serial: Int) {
        if (!placement.commit(serial)) return
        decoder.pause(background && presented)
        reveal()
    }

    private fun reveal() {
        val handoff = placement.beginReveal(updates > 0)
        if (handoff == 0) return
        if (!presented) {
            replacing?.get()?.takeUnless { it.closed }?.frame?.visibility = View.INVISIBLE
            if (parent.getChildAt(parent.childCount - 1) !== frame) frame.bringToFront()
        }
        cover.visibility = View.GONE
        if (!presented && replacing != null && frame.isHardwareAccelerated) {
            // A codec callback does not commit the removal of the cover or
            // the change of layer order. Keep the old layer until both have
            // reached the window, before the controller disposes of it.
            frame.viewTreeObserver.registerFrameCommitCallback { confirmVisible(handoff) }
            frame.invalidate()
        } else confirmVisible(handoff)
    }

    private fun confirmVisible(handoff: Int) {
        val serial = placement.takeVisible(handoff)
        if (serial == 0) return
        if (!presented && direct) updateDisplayRate()
        if (!presented && background) decoder.pause(true)
        presented = true
        reply("4 $serial 1")
    }

    private fun restorePrevious() {
        val old = replacing?.get()?.takeUnless { it.closed || it.lost } ?: return
        // Its own cover may have been requested independently. Never lift it.
        old.frame.visibility = View.VISIBLE
        if (parent.getChildAt(parent.childCount - 1) !== old.frame) old.frame.bringToFront()
    }

    private fun cancelPlacement() {
        val interrupted = placement.cancel()
        if (!presented && replacing != null) {
            cover.visibility = View.VISIBLE
            frame.visibility = View.INVISIBLE
        }
        if (interrupted) restorePrevious()
    }

    override fun close() {
        if (closed) return
        closed = true
        hold()
        MediaLifetime.release { cancelPlacement() }
        MediaLifetime.release {
            if (texture is SurfaceView) texture.holder.removeCallback(this)
            else (texture as TextureView).surfaceTextureListener = null
        }
        val ui = frame.handler
        val detach = Runnable {
            if (frame.parent === parent) MediaLifetime.release { parent.removeView(frame) }
        }
        if (native && ui != null && !lost) {
            // Hide immediately without invalidating a surface still in use
            // by MediaCodec or EGL. No retiring layer influences the next
            // decoder's choice of direct output or stays eligible for reveal.
            frame.tag = Retiring
            frame.visibility = View.GONE
            decoder.afterRelease(ui, detach)
        } else detach.run()
        if (presented) MediaLifetime.release { restorePrevious() }
    }
}
