package top.qyvega.hu.media

import android.annotation.SuppressLint
import android.app.Activity
import android.graphics.Color
import android.graphics.Rect
import android.graphics.SurfaceTexture
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.TextureView
import android.view.View
import android.webkit.WebView
import android.widget.FrameLayout
import androidx.webkit.JavaScriptReplyProxy
import androidx.webkit.WebMessageCompat
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import java.io.Closeable
import java.lang.ref.WeakReference
import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlin.math.ceil
import kotlin.math.floor

/**
 * Private binary WebMessage endpoint. The JS video scheduler keeps all Apple
 * transport and capture ordering. A decoded stripe is represented by a token
 * only, so a full-resolution frame never travels back across the WebView IPC.
 *
 * Install on the UI thread before loading the bundled viewer. Older WebViews
 * use WebCodecs and AudioWorklet without registering a native endpoint.
 */
class AndroidMedia(
    private val web: WebView,
    origin: String,
    private val audioInterrupted: () -> Unit,
) : Closeable {
    private val layers = FrameLayout(web.context)
    private val main = Handler(Looper.getMainLooper())
    private val video = mutableMapOf<Int, VideoLayer>()
    private val audio = mutableMapOf<Int, RemoteAudio>()
    private var desktop: RawSurface? = null
    private var desktopId = 0
    private var generation = 0
    private var installed = false

    init {
        val parent = web.parent as? FrameLayout
        if (parent != null && origin.matches(Regex("""http://127\.0\.0\.1:\d{1,5}""")) &&
            WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_LISTENER) &&
            WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_ARRAY_BUFFER)
        ) {
            WebViewCompat.addWebMessageListener(web, "HuMedia", setOf(origin)) { sender, msg, source, top, reply ->
                if (installed && sender === web && top && source.toString().trimEnd('/') == origin &&
                    msg.type == WebMessageCompat.TYPE_ARRAY_BUFFER
                ) dispatch(msg.arrayBuffer, reply)
            }
            web.setBackgroundColor(Color.TRANSPARENT)
            layers.importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
            parent.addView(layers, parent.indexOfChild(web), FrameLayout.LayoutParams(-1, -1))
            installed = true
        }
    }

    // Only installed listeners reach here. The WebView feature check is
    // performed once in init and the generation guard drops late callbacks.
    @SuppressLint("RequiresFeature")
    private fun replyIfCurrent(reply: JavaScriptReplyProxy, epoch: Int, message: String) {
        if (installed && generation == epoch) runCatching { reply.postMessage(message) }
    }

    private fun dispatch(data: ByteArray, reply: JavaScriptReplyProxy) {
        if (data.size !in 8..(8 * 1024 * 1024 + 16)) return
        val packet = ByteBuffer.wrap(data).order(ByteOrder.LITTLE_ENDIAN)
        val id = packet.int
        val op = packet.int
        if (id <= 0) return
        val epoch = generation
        fun respond(message: String) {
            main.post { replyIfCurrent(reply, epoch, "$id $message") }
        }
        try {
            when (op) {
                1 -> {
                    require(packet.remaining() == 16 && id !in video && video.size < 2)
                    closeDesktop()
                    val width = packet.int
                    val height = packet.int
                    val stripes = packet.int
                    val flags = packet.int
                    require(width in 16..7680 && height in 16..4320 && width * height <= 8_388_608)
                    require(stripes == 1 || stripes == 4)
                    // The WebView's canvas gamut can be narrower than the
                    // Android window used for direct video presentation.
                    val wide = (web.context as? Activity)?.window?.isWideColorGamut == true
                    val replies = VideoReplies(id, { main.post(it) }) { replyIfCurrent(reply, epoch, it) }
                    video[id] = VideoLayer(layers, width, height, stripes, if (wide) flags or 1 else flags,
                        video.values.singleOrNull(), replies::post)
                }
                2 -> {
                    require(packet.remaining() > 8)
                    val token = packet.int
                    val key = packet.int != 0
                    require(token > 0)
                    video[id]?.decode(token, key, data)
                }
                3 -> {
                    require(packet.remaining() in 16..40 && packet.remaining() % 8 == 0)
                    video[id]?.present(IntArray(packet.remaining() / 4) { packet.int })
                }
                4 -> {
                    require(packet.remaining() == 4 || packet.remaining() == 36)
                    val serial = packet.int
                    val place = if (packet.hasRemaining()) IntArray(8) { packet.int } else null
                    video[id]?.place(serial, place)
                }
                5 -> if (packet.remaining() == 4) video[id]?.discard(packet.int)
                6 -> video[id]?.hold()
                7 -> video.remove(id)?.close()
                8 -> {
                    require(audio.isEmpty())
                    audio[id] = RemoteAudio(web.context.applicationContext, ::respond, audioInterrupted)
                }
                9 -> if (packet.remaining() == 480 * 4) audio[id]?.pcm(data)
                10 -> if (packet.remaining() == 4) audio[id]?.mute(packet.int != 0)
                11 -> audio[id]?.flush()
                12 -> audio.remove(id)?.close()
                13 -> if (packet.remaining() in 4..768 && packet.remaining() % 4 == 0) {
                    video[id]?.omit(IntArray(packet.remaining() / 4) { packet.int })
                }
                14 -> {
                    // A standard desktop has one fixed, uncropped Surface below
                    // the transparent WebView. Never share a plane with HP video.
                    require(Build.VERSION.SDK_INT >= 34 && packet.remaining() == 24)
                    require(desktop == null && video.isEmpty() && audio.isEmpty())
                    desktop = RawSurface(layers, packet.int, packet.int, packet.int, packet.int,
                        packet.int, packet.int, web) { message ->
                        // Swap completion and failure both arrive on the UI thread.
                        replyIfCurrent(reply, epoch, "$id $message")
                    }
                    desktopId = id
                }
                15 -> {
                    require(id == desktopId && packet.remaining() > 20)
                    val token = packet.int
                    require(token == 1 || data.size <= 28 + 256 * 1024)
                    desktop?.submit(token, packet.int, packet.int, packet.int, packet.int, data)
                }
                16 -> if (id == desktopId && !packet.hasRemaining()) closeDesktop()
            }
        } catch (_: RuntimeException) {
            if (op in 14..16 && id == desktopId) closeDesktop()
            respond("5 1")
        }
    }

    private fun closeDesktop() {
        desktop?.close()
        desktop = null
        desktopId = 0
    }

    /** Close the current channels before a document reload, retaining the origin rule. */
    fun reset() {
        generation++
        closeDesktop()
        audio.values.forEach { it.close() }
        video.values.forEach { it.close() }
        audio.clear()
        video.clear()
    }

    override fun close() {
        if (!installed) return
        installed = false
        reset()
        (layers.parent as? FrameLayout)?.removeView(layers)
        // The owner disposes this WebView. Keep its endpoint registered until
        // then. The installed flag drops late packets and pending replies.
    }
}

private class VideoLayer(
    private val parent: FrameLayout,
    private val width: Int,
    private val height: Int,
    private val stripes: Int,
    flags: Int,
    previousLayer: VideoLayer?,
    private val reply: (String) -> Unit,
) : TextureView.SurfaceTextureListener, SurfaceHolder.Callback, Closeable {
    private val frame = FrameLayout(parent.context)
    // Android 14 introduced attachment-based SurfaceView lifetime. Direct
    // H.264 can stay on a compositor plane while the app is backgrounded.
    // A same-size restart can keep direct output. Don't use overlapping
    // surfaces for resizes, unconfirmed first pictures or multi-stripe video.
    // Bit 3 requests the ordinary TextureView path after a replacement
    // could not present its first frame on a second compositor plane.
    private val replacing: WeakReference<VideoLayer>? = if (flags and 8 == 0 && stripes == 1 &&
        previousLayer?.canReplace(width, height) == true) WeakReference(previousLayer) else null
    private val direct = flags and 8 == 0 && Build.VERSION.SDK_INT >= 34 && stripes == 1 &&
        (parent.childCount == 0 || replacing != null)
    private val texture: View = if (direct) SurfaceView(parent.context) else TextureView(parent.context)
    // A fully transparent view may not acquire a SurfaceTexture. Keep an
    // opaque cover until the encrypted virtual-display gate approves reveal.
    private val cover = View(parent.context)
    private val decoder = AvcDecoder(width, height, stripes, flags, reply,
        if (direct) ::rendered else null, replacing != null)
    private val measure = flags and 4 != 0
    private var updates = 0
    private var refreshHz = 0f
    private var previous = 0L
    private val intervals = IntArray(120)
    private val placement = VideoPlacement()
    private var closed = false
    private var lost = false
    private var presented = false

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
            texture.setSurfaceLifecycle(SurfaceView.SURFACE_LIFECYCLE_FOLLOWS_ATTACHMENT)
            texture.holder.setFixedSize(width, height)
            texture.holder.addCallback(this)
        } else (texture as TextureView).surfaceTextureListener = this
        texture.pivotX = 0f
        texture.pivotY = 0f
        frame.addView(texture, FrameLayout.LayoutParams(width, height))
        cover.setBackgroundColor(Color.BLACK)
        frame.addView(cover, FrameLayout.LayoutParams(-1, -1))
        // A replacement warms up underneath the last good desktop.
        parent.addView(frame, 0, FrameLayout.LayoutParams(-1, -1))
    }

    override fun surfaceCreated(holder: SurfaceHolder) {
        runCatching { holder.surface.setFrameRate(60f, Surface.FRAME_RATE_COMPATIBILITY_DEFAULT) }
        decoder.start(holder.surface)
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) = Unit

    override fun surfaceDestroyed(holder: SurfaceHolder) = lostSurface()

    override fun onSurfaceTextureAvailable(surface: SurfaceTexture, w: Int, h: Int) {
        val producer = Surface(surface)
        runCatching { producer.setFrameRate(60f, Surface.FRAME_RATE_COMPATIBILITY_DEFAULT) }
        decoder.start(producer)
    }

    override fun onSurfaceTextureSizeChanged(surface: SurfaceTexture, w: Int, h: Int) = Unit

    override fun onSurfaceTextureUpdated(surface: SurfaceTexture) {
        rendered(SystemClock.elapsedRealtimeNanos())
    }

    private fun updateDisplayRate() {
        val rate = texture.display?.refreshRate?.takeIf { it in 60f..240f } ?: 60f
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
            reply("6 $updates $p95 $hz$detail")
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

    fun decode(token: Int, key: Boolean, data: ByteArray) = decoder.decode(token, key, data)
    fun present(words: IntArray) = decoder.present(words)
    fun discard(token: Int) = decoder.discard(token)
    fun omit(tokens: IntArray) = decoder.omit(tokens)
    fun hold() = decoder.close()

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
        decoder.pause(false)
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
            // reached the window, before JS is allowed to dispose of it.
            frame.viewTreeObserver.registerFrameCommitCallback { confirmVisible(handoff) }
            frame.invalidate()
        } else confirmVisible(handoff)
    }

    private fun confirmVisible(handoff: Int) {
        val serial = placement.takeVisible(handoff)
        if (serial == 0) return
        if (!presented && direct) updateDisplayRate()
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
        MediaLifetime.release { parent.removeView(frame) }
        if (presented) MediaLifetime.release { restorePrevious() }
    }
}
