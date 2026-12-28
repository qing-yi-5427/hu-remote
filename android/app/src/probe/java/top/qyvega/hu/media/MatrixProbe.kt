package top.qyvega.hu.media

import android.content.res.AssetManager
import android.os.SystemClock
import org.json.JSONObject
import java.io.DataInputStream
import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicInteger

/**
 * Isolate Android's treatment of CICP matrix and range. The legacy sample
 * enters the shared MediaCodec path with the original 16-byte header and
 * callback protocol. Only the new HEVC path receives unconverted planes.
 * All readbacks are synthetic. Nothing is displayed or played.
 */
internal class MatrixProbe(
    private val mode: String,
    private val assets: AssetManager,
    private val result: JSONObject,
    private val guard: () -> Unit,
) {
    private val legacy = mode == "matrix-legacy"
    private val retain = mode == "matrix-planes"
    private val source = when {
        legacy -> "avc"
        retain -> "hevc444"
        else -> mode.removePrefix("matrix-")
    }
    private val planar = source == "hevc444"
    private val width = 1920
    private val height = 1080
    private var hardware = -1

    fun run() {
        check(source in setOf("avc", "hevc420", "hevc444"))
        val errors = MediaLifetime.releaseErrors.get()
        var completed = 0
        for (matrix in intArrayOf(1, 2, 6)) {
            for (full in 0..1) {
                guard()
                verify(matrix, full)
                result.put("matrixSets", ++completed)
            }
        }
        val failures = MediaLifetime.releaseErrors.get() - errors
        result.put("hardware", hardware == 1).put("planarHevc", planar).put("releaseErrors", failures)
            .put("planeSlots", retain)
        check(hardware in 0..1 && failures == 0 && (!planar || hardware == 0))
    }

    private fun verify(matrix: Int, full: Int) {
        val stream = "media-color-$source-$matrix-$full.bin"
        val units = DataInputStream(assets.open(stream).buffered()).use { file ->
            List(4) {
                ByteArray(file.readInt().also { check(it in 1..1_048_576) }).also { file.readFully(it) }
            }.also { check(file.read() == -1) }
        }
        val failure = AtomicInteger()
        val seen = AtomicInteger(-1)
        val commits = AtomicInteger()
        var next = 0
        lateinit var decoder: VideoDecoder

        fun ready(token: Int, w: Int, h: Int) {
            check(w == width && h == 272 && token == ++next)
            if (token % 4 != 0) return
            decoder.present(intArrayOf(token / 4, h, 0, token - 3, 1, token - 2, 2, token - 1, 3, token))
        }

        val feed = object : VideoFeed {
            override val planeSlots = retain
            override fun engine(): VideoEngine {
                if (source == "avc") return NativeVideo.engine(false, width, height, 4)
                if (!planar) return VideoEngine()
                val codec = Hevc444(width, height, false)
                return VideoEngine(planar = object : PlanarDecoder by codec {
                    override fun decode(feed: VideoFeed, token: Int, size: Int, image: IntArray): Int {
                        val id = codec.decode(feed, token, size, image)
                        if (id > 0) check(image[6] == 1 && image[7] == 13 && image[8] == matrix && image[9] == full)
                        return id
                    }
                })
            }

            override fun fill(token: Int, input: ByteBuffer): Int {
                val bytes = units[(token - 1) % 4]
                input.put(bytes)
                return bytes.size
            }

            override fun decoded(token: Int, width: Int, height: Int) = ready(token, width, height)
            override fun committed(serial: Int) { check(commits.incrementAndGet() == serial) }
            override fun retired(token: Int) = error("Unexpected skipped color sample")
        }

        ProbeTexture().use { texture ->
            val surface = texture.open(width, height)
            val before = MediaLifetime.avcEnds.get()
            val flags = if (source == "avc") 0 else 16
            decoder = VideoDecoder(width, height, 4, flags, { message ->
                val parts = message.split(' ')
                when (parts[0]) {
                    "1" -> {
                        check((parts.getOrNull(8) == "1") == planar)
                        check((parts.getOrNull(10) == "1") == retain)
                        seen.set(parts[1].toInt())
                    }
                    "2" -> ready(parts[1].toInt(), parts[2].toInt(), parts[3].toInt())
                    "3" -> feed.committed(parts[1].toInt())
                    "5" -> failure.set(parts[1].toInt())
                }
            }, null, false, if (legacy) null else feed)
            try {
                decoder.start(surface)
                val started = SystemClock.elapsedRealtime()
                fun waitStep() {
                    guard()
                    check(failure.get() == 0 && SystemClock.elapsedRealtime() - started < 3000)
                    SystemClock.sleep(2)
                }
                while (seen.get() < 0) waitStep()
                check(hardware == -1 || hardware == seen.get())
                hardware = seen.get()
                // Allow the same bounded three-picture lookahead used by
                // the production diagnostic. All three are identical.
                repeat(12) { i ->
                    val data = units[i % 4]
                    decoder.decode(i + 1, i % 4 == 0, data.size, if (legacy) ByteArray(16) + data else null)
                }
                while (commits.get() == 0 || texture.latched == 0) {
                    waitStep()
                    texture.consume()
                }
                val mask = texture.markerMask(width, 4, planar, false) { index, rgb ->
                    result.put("rgb_" + matrix + "_" + full + "_" + index, rgb)
                }
                check(mask == 15 && failure.get() == 0)
            } finally {
                decoder.close()
                val stop = SystemClock.elapsedRealtime()
                while (MediaLifetime.avcEnds.get() == before && SystemClock.elapsedRealtime() - stop < 2000) {
                    SystemClock.sleep(2)
                }
                result.put("codecError", failure.get())
                check(MediaLifetime.avcEnds.get() == before + 1 && failure.get() == 0)
            }
        }
    }
}
