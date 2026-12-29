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
    internal class Device(
        val name: String, val hardware: Boolean, val lowLatency: Boolean,
        val rates: (Int, Int, Double) -> Boolean = { _, _, _ -> false },
        val supports: (Int, Int) -> Boolean,
    ) {
        fun atRate(w: Int, rows: Int, stripes: Int) =
            runCatching { rates(w, rows, videoOperatingRate(stripes).toDouble()) }.getOrDefault(false)
    }

    private val list by lazy { MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos }
    private val avc by lazy { devices(MediaFormat.MIMETYPE_VIDEO_AVC) }
    private val planar by lazy { devices(MediaFormat.MIMETYPE_VIDEO_HEVC) }
    private val software by lazy { SessionNative.hasHevc() }

    @Suppress("DEPRECATION")
    private fun devices(mime: String): List<Device> = list.mapNotNull { info ->
        runCatching {
            if (info.isEncoder || info.isAlias || mime !in info.supportedTypes) return@runCatching null
            val caps = info.getCapabilitiesForType(mime)
            if (mime == MediaFormat.MIMETYPE_VIDEO_HEVC && !caps.colorFormats.any {
                    it == MediaCodecInfo.CodecCapabilities.COLOR_FormatYUV444Flexible ||
                    it == MediaCodecInfo.CodecCapabilities.COLOR_FormatYUV444Interleaved
                }) return@runCatching null
            val video = checkNotNull(caps.videoCapabilities)
            Device(info.name, info.isHardwareAccelerated,
                caps.isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_LowLatency),
                video::areSizeAndRateSupported, video::isSizeSupported)
        }.getOrNull()
    }

    internal fun preferred(devices: List<Device>, width: Int, rows: Int, stripes: Int): Device? =
        devices.filter { runCatching { it.supports(width, rows) }.getOrDefault(false) }
            .maxWithOrNull(compareBy({ it.hardware }, { it.atRate(width, rows, stripes) }, { it.lowLatency }))

    // Use the same ordered list and coded raster as engine(). AVC keeps
    // the platform decoder-by-MIME attempt when size metadata is incomplete.
    internal fun formats(width: Int, height: Int, avc: List<Device>, planar: List<Device>,
                         hasSoftwareHevc: () -> Boolean): Int {
        val rows = codedVideoHeight(height, 4)
        val full = preferred(avc, width, height, 1)
        // A software decoder may accept a tall portrait raster that exceeds
        // the hardware height limit. Only trade direct output for GLES when
        // hardware explicitly covers all four input pictures per refresh.
        val bands = if (full?.hardware == true) null else preferred(avc, width, rows, 4)?.takeIf {
            full == null || it.hardware && it.atRate(width, rows, 4)
        }
        val hevc = preferred(planar, width, rows, 4)
        // The Rust selector allows a codec change only in Auto. Prefer the
        // known AVC path when both offer hardware decoding at this size.
        val preferHevc = hevc?.hardware == true && (bands ?: full)?.hardware != true
        return (if (avc.isNotEmpty()) 1 else 0) or
            (if (hevc != null || hasSoftwareHevc()) 2 else 0) or
            (if (preferHevc) 4 else 0) or (if (bands != null) 8 else 0)
    }

    fun settings(options: JSONObject): String {
        if (options.optString("mode") == "highperf") {
            val requested = options.getString("codec")
            val size = options.getJSONArray("virtualSize")
            val scale = size.getInt(2)
            val mask = formats(size.getInt(0) * scale, size.getInt(1) * scale,
                if (requested == "hevc") emptyList() else avc,
                if (requested == "h264") emptyList() else planar
            ) { requested != "h264" && software }
            options.put("videoFormats", mask)
        }
        return options.toString()
    }

    fun engine(hevc: Boolean, width: Int, height: Int, stripes: Int, parallel: Boolean = false): VideoEngine {
        val rows = codedVideoHeight(height, stripes)
        val candidates = if (hevc) planar else avc
        val choice = preferred(candidates, width, rows, stripes)
        if (choice != null) return VideoEngine(name = choice.name)
        if (!hevc) return VideoEngine() // Let MediaCodec handle an unreported AVC size.
        check(stripes == 4 && software)
        return VideoEngine(planar = Hevc444(width, height, parallel))
    }
}

/** The GL owner drives this API. The optional CPU worker takes compressed
 * packets from Rust, and returns an owned AVFrame for upload or retirement.
 * Only the offline diagnostics and inline decoder require a direct buffer. */
internal class Hevc444(
    private val width: Int,
    private val height: Int,
    private val parallel: Boolean,
) : PlanarDecoder {
    private var input: ByteBuffer? = null

    override fun start(signal: Runnable): Boolean {
        if (parallel && SessionNative.startHevc(width, height, signal)) return true
        check(SessionNative.openHevc(width, height))
        return false
    }

    private fun read(feed: VideoFeed, token: Int, size: Int): ByteBuffer? {
        require(size in 1..16*1024*1024)
        val capacity = size + 64
        val target = input?.takeIf { it.capacity() >= capacity }
            ?: ByteBuffer.allocateDirect(maxOf(262144, capacity)).also { input = it }
        target.clear()
        val filled = feed.fill(token, target)
        if (filled == 0) return null
        check(filled == size)
        return target
    }

    override fun decode(feed: VideoFeed, token: Int, size: Int, image: IntArray): Int {
        val target = read(feed, token, size) ?: return -1
        return SessionNative.decodeHevc(token, target, size, image)
    }

    override fun submit(feed: VideoFeed, token: Int, size: Int): Boolean {
        feed.queueHevc(token, size)?.let { return it }
        return SessionNative.queueHevc(0, 0, 0, token, size, read(feed, token, size) ?: return false)
    }

    override fun poll(image: IntArray) = SessionNative.pollHevc(image)
    override fun resolve(image: IntArray?) = SessionNative.resolveHevc(image)

    override fun close() {
        SessionNative.closeHevc()
        input = null
    }
}
