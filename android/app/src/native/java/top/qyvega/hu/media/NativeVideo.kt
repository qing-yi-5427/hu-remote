package top.qyvega.hu.media

import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import org.json.JSONObject
import top.qyvega.hu.SessionNative
import java.nio.ByteBuffer

/** Query regular, non-secure decoders on the connection thread. Merely
 * advertising "video/hevc" usually means Main/Main10 (4:2:0). Apple's
 * four-band session needs a full 8-bit sample at every chroma position. */
internal object NativeVideo {
    private data class Device(
        val name: String, val hardware: Boolean, val lowLatency: Boolean,
        val video: MediaCodecInfo.VideoCapabilities,
    )

    private val list by lazy { MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos }
    private val avc by lazy { devices(MediaFormat.MIMETYPE_VIDEO_AVC) }
    private val planar by lazy { devices(MediaFormat.MIMETYPE_VIDEO_HEVC) }
    private val software by lazy { SessionNative.hasHevc() }

    @Suppress("DEPRECATION")
    private fun devices(mime: String): List<Device> = list.mapNotNull { info ->
        if (info.isEncoder || info.isAlias || mime !in info.supportedTypes) return@mapNotNull null
        runCatching {
            val caps = info.getCapabilitiesForType(mime)
            if (mime == MediaFormat.MIMETYPE_VIDEO_HEVC && !caps.colorFormats.any {
                    it == MediaCodecInfo.CodecCapabilities.COLOR_FormatYUV444Flexible ||
                    it == MediaCodecInfo.CodecCapabilities.COLOR_FormatYUV444Interleaved
                }) return@runCatching null
            Device(info.name, info.isHardwareAccelerated,
                caps.isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_LowLatency),
                checkNotNull(caps.videoCapabilities))
        }.getOrNull()
    }.sortedWith(compareByDescending<Device> { it.hardware }.thenByDescending { it.lowLatency })

    // Flags are consumed by native::media::select. Never change a saved
    // preference or hide an unavailable explicit codec behind another one.
    fun settings(options: JSONObject): String {
        if (options.optString("mode") == "highperf") {
            val requested = options.getString("codec")
            val h264 = requested != "hevc" && avc.isNotEmpty()
            val hevc = requested != "h264" && (planar.isNotEmpty() || software)
            val preferHevc = hevc && planar.any { it.hardware } && avc.none { it.hardware }
            val mask = (if (h264) 1 else 0) or (if (hevc) 2 else 0) or (if (preferHevc) 4 else 0)
            options.put("videoFormats", mask)
        }
        return options.toString()
    }

    fun engine(hevc: Boolean, width: Int, height: Int, stripes: Int): VideoEngine {
        val rows = if (stripes == 1) height else (height + 63) / 64 * 16
        val candidates = if (hevc) planar else avc
        val choice = candidates.firstOrNull {
            runCatching { it.video.isSizeSupported(width, rows) }.getOrDefault(false)
        }
        if (choice != null) return VideoEngine(name = choice.name)
        if (!hevc) return VideoEngine() // Let MediaCodec handle an unreported AVC size.
        check(stripes == 4 && software)
        return VideoEngine(planar = Hevc444(width, height))
    }
}

/** Opened, driven and closed exclusively by the GL owner's HandlerThread.
 * Only compressed input crosses this boundary. All three full-resolution
 * decoded planes are uploaded directly from the native frame. */
internal class Hevc444(width: Int, height: Int) : PlanarDecoder {
    init { check(SessionNative.openHevc(width, height)) }

    private var input: ByteBuffer? = null

    override fun decode(feed: VideoFeed, token: Int, size: Int, image: IntArray): Int {
        require(size in 1..16*1024*1024)
        val capacity = size + 64
        val target = input?.takeIf { it.capacity() >= capacity }
            ?: ByteBuffer.allocateDirect(maxOf(262144, capacity)).also { input = it }
        target.clear()
        val filled = feed.fill(token, target)
        if (filled == 0) return -1
        check(filled == size)
        return SessionNative.decodeHevc(token, target, size, image)
    }

    override fun close() {
        SessionNative.closeHevc()
        input = null
    }
}
