package top.qyvega.hu.media

import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.os.Process
import android.view.Surface
import java.io.Closeable
import java.util.ArrayDeque
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

/**
 * A single ordered H.264 decoder per ARD stream, including striped streams.
 * No UI thread waits for MediaCodec, for a GL fence, or for audio playback.
 */
internal class AvcDecoder(
    private val width: Int,
    private val height: Int,
    private val stripes: Int,
    private val flags: Int,
    private val reply: (String) -> Unit,
    private val rendered: ((Long) -> Unit)?,
) : Closeable, MediaCodec.Callback() {
    private val thread = HandlerThread("Hu AVC", Process.THREAD_PRIORITY_DISPLAY).apply { start() }
    private val worker = Handler(thread.looper)
    private val closed = AtomicBoolean()
    private val queued = AtomicInteger()
    private val count = AtomicInteger()
    private val inputs = ArrayDeque<Int>()
    private val units = ArrayDeque<AccessUnit>()
    private val direct = HashMap<Int, Int>()
    private val ready = ArrayDeque<Output>()
    private val deferred = ArrayDeque<Commit>()
    private val awaiting = HashSet<Int>()
    private val omit = HashSet<Int>()
    // Optional timestamps are collected only by the offline timing page.
    private val timings = if (flags and 4 != 0) HashMap<Int, Timing>() else null
    private var inFlight: Output? = null
    private var discardInFlight = false
    private var latest: Int? = null
    private var screen: Surface? = null
    private var compositor: StripeCompositor? = null
    private var codec: MediaCodec? = null
    private var rasterWidth = width
    private var rasterHeight = if (stripes == 1) height else ((height + 63) / 64) * 16
    private var paused = false
    private var lastToken = 0

    private class AccessUnit(val token: Int, val key: Boolean, val bytes: ByteArray)
    private class Output(val token: Int, val index: Int, val width: Int, val height: Int)
    private class Commit(val words: IntArray, val arrived: Long)
    private class Timing(val arrived: Long, var queued: Long = 0, var decoded: Long = 0)

    private fun fail(code: Int) {
        if (closed.get()) return
        reply("5 $code")
        close()
    }

    private inline fun guarded(code: Int, block: () -> Unit) {
        if (closed.get()) return
        try { block() } catch (_: Exception) { fail(code) }
    }

    fun start(surface: Surface) {
        val posted = worker.post {
            if (closed.get() || screen != null) {
                if (rendered == null) surface.release()
                return@post
            }
            screen = surface
            guarded(3) {
                val p3 = flags and 2 != 0
                val wide = flags and 1 != 0
                // Full pictures keep the decoder's color-tagged Surface
                // buffers, including Display P3, through the Android
                // compositor. Only split pictures need an extra GL pass.
                if (stripes > 1) {
                    val renderer = StripeCompositor(width, height, stripes)
                    compositor = renderer
                    renderer.open(surface, p3, wide, worker) { guarded(4) { capture() } }
                }
                val mime = MediaFormat.MIMETYPE_VIDEO_AVC
                val decoder = MediaCodec.createDecoderByType(mime)
                codec = decoder
                val info = decoder.codecInfo
                val caps = info.getCapabilitiesForType(mime)
                val low = caps.isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_LowLatency)
                val format = MediaFormat.createVideoFormat(mime, width, rasterHeight).apply {
                    setInteger(MediaFormat.KEY_PRIORITY, 0)
                    setInteger(MediaFormat.KEY_OPERATING_RATE, 60 * stripes)
                    setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, (width * rasterHeight).coerceIn(1024 * 1024, 4 * 1024 * 1024))
                    if (low) setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                    // Every decoded stripe is a different part of the desktop.
                    // Never allow the external-texture consumer to coalesce them.
                    if (compositor != null) setInteger("allow-frame-drop", 0)
                }
                decoder.setCallback(this, worker)
                decoder.configure(format, compositor?.input ?: surface, null, 0)
                if (rendered != null) {
                    decoder.setOnFrameRenderedListener({ _, _, _ ->
                        // Some codecs echo the stream timestamp instead of
                        // the monotonic clock. Measure the callbacks locally.
                        if (!closed.get()) rendered(System.nanoTime())
                    }, Handler(Looper.getMainLooper()))
                }
                decoder.start()
                val mode = listOf(info.isHardwareAccelerated, low, compositor != null, compositor?.wideOutput == true, rendered != null)
                reply("1 " + mode.joinToString(" ") { if (it) "1" else "0" })
            }
        }
        if (!posted && rendered == null) surface.release()
    }

    fun decode(token: Int, key: Boolean, data: ByteArray) {
        if (closed.get()) return
        val arrived = if (timings != null) System.nanoTime() else 0
        if (count.incrementAndGet() > 192 || queued.addAndGet(data.size) > 16 * 1024 * 1024) {
            fail(5)
            return
        }
        worker.post {
            guarded(6) {
                require(token > lastToken)
                lastToken = token
                require(awaiting.size < 192)
                awaiting.add(token)
                timings?.put(token, Timing(arrived))
                units.addLast(AccessUnit(token, key, data))
                feed()
            }
        }
    }

    private fun feed() {
        val decoder = codec ?: return
        while (inputs.isNotEmpty() && units.isNotEmpty()) {
            val index = inputs.removeFirst()
            val unit = units.removeFirst()
            val size = unit.bytes.size - 16
            val input = checkNotNull(decoder.getInputBuffer(index))
            input.clear()
            require(input.remaining() >= size)
            input.put(unit.bytes, 16, size)
            queued.addAndGet(-unit.bytes.size)
            count.decrementAndGet()
            val flags = if (unit.key) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
            timings?.get(unit.token)?.queued = System.nanoTime()
            decoder.queueInputBuffer(index, 0, size, unit.token.toLong() * 1000, flags)
        }
    }

    override fun onInputBufferAvailable(codec: MediaCodec, index: Int) {
        guarded(7) {
            inputs.addLast(index)
            feed()
        }
    }

    override fun onOutputFormatChanged(codec: MediaCodec, format: MediaFormat) {
        guarded(8) {
            val w = format.getInteger(MediaFormat.KEY_WIDTH)
            val h = format.getInteger(MediaFormat.KEY_HEIGHT)
            rasterWidth = format.getInteger("crop-right", w - 1) + 1 - format.getInteger("crop-left", 0)
            rasterHeight = format.getInteger("crop-bottom", h - 1) + 1 - format.getInteger("crop-top", 0)
            require(rasterWidth in width..(width + 64) && rasterHeight in 1..(height / stripes + 64))
            if (compositor == null) require(rasterWidth == width && rasterHeight == height)
        }
    }

    override fun onOutputBufferAvailable(codec: MediaCodec, index: Int, info: MediaCodec.BufferInfo) {
        guarded(9) {
            if (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0) {
                codec.releaseOutputBuffer(index, false)
                return@guarded
            }
            val token = (info.presentationTimeUs / 1000L).toInt()
            require(awaiting.remove(token))
            timings?.get(token)?.decoded = System.nanoTime()
            if (omit.remove(token)) {
                codec.releaseOutputBuffer(index, false)
                timings?.remove(token)
                reply("13 $token")
                return@guarded
            }
            if (compositor == null) {
                require(direct.put(token, index) == null)
                reportReady(token, rasterWidth, rasterHeight)
            } else {
                ready.addLast(Output(token, index, rasterWidth, rasterHeight))
                renderNext()
            }
        }
    }

    override fun onError(codec: MediaCodec, error: MediaCodec.CodecException) =
        fail(if (error.isRecoverable || error.isTransient) 15 else 10)

    private fun renderNext() {
        if (inFlight != null || ready.isEmpty() || compositor?.canStage != true) return
        val output = ready.removeFirst()
        inFlight = output
        codec!!.releaseOutputBuffer(output.index, true)
        // Only this one advertised token may still be waiting for a GL
        // slot. Let WebView order the capture while the GPU acquires it.
        reportReady(output.token, output.width, output.height)
    }

    private fun capture() {
        val output = checkNotNull(inFlight)
        val discard = discardInFlight
        discardInFlight = false
        compositor!!.stage(output.token, output.width, output.height) {
            // The previous SurfaceTexture image is now latched. Pipeline
            // the next codec release with GL work on this acquired image.
            inFlight = null
            renderNext()
        }
        if (discard) {
            compositor!!.discard(output.token)
            renderNext()
        }
        // The listener and commit handlers share one worker. Commands
        // received before this callback can only refer to this output and
        // older, already staged slots. Nothing is shown until stage succeeds.
        while (deferred.isNotEmpty() && !closed.get()) {
            val commit = deferred.removeFirst()
            presentReady(commit.words, commit.arrived)
        }
    }

    private fun reportReady(token: Int, w: Int, h: Int) {
        val detail = timings?.remove(token)?.let {
            val announced = System.nanoTime()
            " ${(it.queued - it.arrived) / 1000} ${(it.decoded - it.queued) / 1000} ${(announced - it.decoded) / 1000}"
        } ?: ""
        reply("2 $token $w $h$detail")
    }

    fun present(words: IntArray) {
        val arrived = if (timings != null) System.nanoTime() else 0
        worker.post {
            guarded(11) {
                val acquiring = inFlight
                if (deferred.isNotEmpty() ||
                    acquiring != null && (3 until words.size step 2).any { words[it] == acquiring.token }) {
                    // WebView also limits outstanding commits to three.
                    require(deferred.size < 3)
                    deferred.addLast(Commit(words, arrived))
                } else presentReady(words, arrived)
            }
        }
    }

    private fun presentReady(words: IntArray, arrived: Long) {
        val begin = if (timings != null) System.nanoTime() else 0
        val renderer = compositor
        if (renderer != null) {
            renderer.present(words, !paused)
            renderNext()
        } else {
            require(words.size == 4 && words[2] == 0)
            val index = checkNotNull(direct.remove(words[3]))
            if (paused) {
                latest?.let { codec!!.releaseOutputBuffer(it, false) }
                latest = index
            } else releaseToScreen(index)
        }
        val detail = if (timings != null) " ${(begin - arrived) / 1000} ${(System.nanoTime() - begin) / 1000}" else ""
        reply("3 ${words[0]}$detail")
    }

    private fun releaseToScreen(index: Int) {
        // Presentation time belongs to the system clock. The access-unit
        // PTS is a private correlation token, never a wall-clock deadline.
        if (rendered != null) codec!!.releaseOutputBuffer(index, System.nanoTime())
        else codec!!.releaseOutputBuffer(index, true)
    }

    fun discard(token: Int) {
        worker.post {
            guarded(12) {
                if (compositor != null) {
                    if (token == inFlight?.token) discardInFlight = true
                    else compositor!!.discard(token)
                    renderNext()
                } else direct.remove(token)?.let { codec!!.releaseOutputBuffer(it, false) }
            }
        }
    }

    fun omit(tokens: IntArray) {
        worker.post {
            guarded(14) {
                for (token in tokens) {
                    if (token in awaiting) omit.add(token)
                }
                // Some decoded stripes may be waiting to enter the GL queue.
                // These still belong to the codec and can be released now.
                val iterator = ready.iterator()
                while (iterator.hasNext()) {
                    val output = iterator.next()
                    if (output.token !in tokens) continue
                    codec!!.releaseOutputBuffer(output.index, false)
                    iterator.remove()
                    timings?.remove(output.token)
                    reply("13 ${output.token}")
                }
            }
        }
    }

    fun pause(value: Boolean) {
        worker.post {
            guarded(13) {
                if (value == paused) return@guarded
                paused = value
                if (!paused) {
                    latest?.let { releaseToScreen(it) }
                    latest = null
                    compositor?.draw()
                }
            }
        }
    }

    override fun close() {
        if (!closed.compareAndSet(false, true)) return
        worker.post {
            units.clear()
            ready.clear()
            deferred.clear()
            direct.clear()
            timings?.clear()
            runCatching { codec?.release() }
            codec = null
            runCatching { compositor?.close() }
            compositor = null
            if (rendered == null) screen?.release()
            screen = null
            thread.quitSafely()
        }
    }
}
