package top.qyvega.hu.media

import android.annotation.SuppressLint
import android.app.Activity
import android.graphics.Color
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.view.Surface
import android.view.View
import android.webkit.WebView
import android.widget.FrameLayout
import androidx.webkit.JavaScriptReplyProxy
import androidx.webkit.WebMessageCompat
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import java.io.Closeable
import java.nio.ByteBuffer
import java.nio.ByteOrder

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
