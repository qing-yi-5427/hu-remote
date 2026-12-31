package top.qyvega.hu.media

import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.os.Process
import android.view.Choreographer
import android.view.Surface
import java.io.Closeable
import java.nio.ByteBuffer
import java.util.ArrayDeque
import java.util.concurrent.CompletableFuture
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

// Each band is one input picture at the decoder.
internal fun videoOperatingRate(stripes: Int) = 60 * stripes

// Four independently decoded stripes use the height of an aligned band.
internal fun codedVideoHeight(height: Int, stripes: Int) =
    if (stripes == 1) height else ((height + 63) / 64) * 16

/** Compressed input goes straight from Rust to the codec's direct buffer.
 * Keep the high-rate callbacks typed and off the Activity thread. */
internal interface VideoFeed {
    val outputTiming: OutputTiming? get() = null
    val activeCadence: Boolean get() = false
    val planeSlots: Boolean get() = false
    fun canSpread(now: Long): Boolean = false
    fun engine(): VideoEngine = VideoEngine()
    // Sessions move the compressed Vec within Rust. Only the offline
    // diagnostic feed needs the fallback direct-buffer path.
    fun queueHevc(token: Int, size: Int): Boolean? = null
    fun fill(token: Int, input: ByteBuffer): Int
    fun decoded(token: Int, width: Int, height: Int)
    fun committed(serial: Int)
    fun retired(token: Int)
    fun skipped(first: Int, until: Int) {}
}

internal interface PlanarDecoder : Closeable {
    /** True if the decoder can overlap CPU work with the owning GL thread. */
    fun start(signal: Runnable): Boolean
    fun submit(feed: VideoFeed, token: Int, size: Int): Boolean
    /** -1 means no available output, 0 means a buffered packet. */
    fun poll(image: IntArray): Int
    /** Consume a positive poll result. Use null to retire an omitted stripe. */
    fun resolve(image: IntArray?)
    /** Returns the decoded token, zero for a buffered packet or -1 for a stale generation. */
    fun decode(feed: VideoFeed, token: Int, size: Int, image: IntArray): Int
}

internal class VideoEngine(val name: String? = null, val planar: PlanarDecoder? = null)

/**
 * A single ordered AVC or HEVC decoder per ARD stream, including striped streams.
 * No UI thread waits for MediaCodec, for a GL fence, or for audio playback.
 */
internal class VideoDecoder(
    private val width: Int,
    private val height: Int,
    private val stripes: Int,
    private val flags: Int,
    private val reply: (String) -> Unit,
    private val rendered: ((Long) -> Unit)?,
    private val replacementSurface: Boolean,
    private val feed: VideoFeed?,
) : Closeable, MediaCodec.Callback() {
    private val thread = HandlerThread("Hu Video", Process.THREAD_PRIORITY_DISPLAY).apply { start() }
    private val worker = Handler(thread.looper)
    private val closed = AtomicBoolean()
    private val released = CompletableFuture<Unit>()
    private val queued = AtomicInteger()
    private val count = AtomicInteger()
    private val inputs = ArrayDeque<Int>()
    private val units = ArrayDeque<AccessUnit>()
    private val direct = HashMap<Int, SurfacePacer.Slot>()
    private val pace = if (rendered != null && stripes == 1) SurfacePacer() else null
    val spreadCount get() = pace?.spreadCount ?: 0
    val spreadMaxUs get() = pace?.spreadMaxUs ?: 0
    private var pulses: Choreographer? = null
    private val wake = Runnable { guarded(11) { drainSurface() } }
    private val pulse = Choreographer.FrameCallback { frameTime ->
        guarded(11) { refreshSurface(frameTime) }
    }
    private val ready = ArrayDeque<Output>()
    private val deferred = ArrayDeque<Commit>()
    private val awaiting = HashMap<Int, Long>()
    private val omit = HashSet<Int>()
    // Optional timestamps are collected only by the offline timing page.
    private val timings = if (feed == null && flags and 4 != 0) HashMap<Int, Timing>() else null
    private var inFlight: Output? = null
    private var discardInFlight = false
    private var latest: Int? = null
    private val screen = DecoderSurface<Surface>(if (rendered == null) Surface::release else null)
    private var compositor: StripeCompositor? = null
    private var codec: MediaCodec? = null
    private var planar: PlanarDecoder? = null
    private var pipelined = false
    private val planarPending = ArrayDeque<Int>(2)
    private val planarSignal = AtomicBoolean()
    private var rasterWidth = width
    private var rasterHeight = codedVideoHeight(height, stripes)
    private var paused = false
    private var lastToken = 0

    init { MediaLifetime.avcStarts.incrementAndGet() }

    private class AccessUnit(val token: Int, val key: Boolean, val size: Int, val bytes: ByteArray?)
    private class Output(val token: Int, val index: Int, val width: Int, val height: Int)
    private class Commit(val words: IntArray, val arrived: Long)
    private class Timing(val arrived: Long, var queued: Long = 0, var decoded: Long = 0)

    private fun fail(code: Int) {
        if (!closed.compareAndSet(false, true)) return
        MediaLifetime.lastCodecError.set(code)
        MediaLifetime.codecErrors.incrementAndGet()
        try { reply("5 $code") } finally { release() }
    }

    private inline fun guarded(code: Int, block: () -> Unit) {
        if (closed.get()) return
        try { block() } catch (_: Exception) { fail(code) }
    }

    fun start(surface: Surface) {
        val posted = worker.post {
            if (!screen.take(surface, closed.get())) return@post
            guarded(3) {
                val engine = feed?.engine()
                planar = engine?.planar
                val keepPlanes = planar != null && feed?.planeSlots == true
                val p3 = flags and 2 != 0 || planar != null
                val wide = flags and 1 != 0
                // Full pictures keep the decoder's color-tagged Surface
                // buffers, including Display P3, through the Android
                // compositor. Only split pictures need an extra GL pass.
                if (stripes > 1) {
                    val renderer = StripeCompositor(width, height, stripes)
                    compositor = renderer
                    renderer.open(surface, p3, wide, worker, planar != null, keepPlanes) { guarded(4) { capture() } }
                }
                if (planar != null) {
                    check(stripes == 4 && rendered == null && flags and 16 != 0)
                    val output = if (compositor?.wideOutput == true) 1 else 0
                    pipelined = checkNotNull(planar).start(Runnable {
                        if (!closed.get() && planarSignal.compareAndSet(false, true)) {
                            worker.post {
                                planarSignal.set(false)
                                guarded(6) { drainPlanar() }
                            }
                        }
                    })
                    val pipeline = if (pipelined) 1 else 0
                    reply("1 0 0 1 $output 0 1 0 1 $pipeline " + if (keepPlanes) "1" else "0")
                    feed()
                    return@guarded
                }
                val mime = if (flags and 16 != 0) MediaFormat.MIMETYPE_VIDEO_HEVC
                    else MediaFormat.MIMETYPE_VIDEO_AVC
                val decoder = engine?.name?.let(MediaCodec::createByCodecName)
                    ?: MediaCodec.createDecoderByType(mime)
                codec = decoder
                val info = decoder.codecInfo
                val caps = info.getCapabilitiesForType(mime)
                val low = caps.isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_LowLatency)
                val format = MediaFormat.createVideoFormat(mime, width, rasterHeight).apply {
                    setInteger(MediaFormat.KEY_PRIORITY, 0)
                    setInteger(MediaFormat.KEY_OPERATING_RATE, videoOperatingRate(stripes))
                    setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, (width * rasterHeight).coerceIn(1024 * 1024, 4 * 1024 * 1024))
                    if (low) setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                    // Every decoded stripe is a different part of the desktop.
                    // Never allow the external-texture consumer to coalesce them.
                    if (compositor != null) setInteger("allow-frame-drop", 0)
                }
                decoder.setCallback(this, worker)
                decoder.configure(format, compositor?.input ?: surface, null, 0)
                if (rendered != null) {
                    decoder.setOnFrameRenderedListener({ _, ptsUs, atNs ->
                        // Some codecs echo the stream timestamp instead of
                        // the monotonic clock. Keep local cadence separate.
                        if (!closed.get()) {
                            val now = System.nanoTime()
                            rendered(now)
                            feed?.outputTiming?.video(ptsUs, atNs, now)
                        }
                    }, Handler(Looper.getMainLooper()))
                }
                decoder.start()
                // Bit 5 confirms native reclamation of omitted outputs. Bit 6
                // identifies a direct replacement above a previously shown layer.
                val mode = listOf(info.isHardwareAccelerated, low, compositor != null,
                    compositor?.wideOutput == true, rendered != null, true, replacementSurface)
                reply("1 " + mode.joinToString(" ") { if (it) "1" else "0" })
            }
        }
        if (!posted) screen.reject(surface)
    }

    fun decode(token: Int, key: Boolean, size: Int, data: ByteArray? = null, restart: Boolean = false) {
        if (closed.get()) return
        val arrived = if (timings != null || pace != null) System.nanoTime() else 0
        if (size <= 0 || count.incrementAndGet() > 192 || queued.addAndGet(size) > 16 * 1024 * 1024) {
            fail(5)
            return
        }
        worker.post {
            guarded(6) {
                require(token > lastToken)
                lastToken = token
                if (restart && key) catchUpTo(token, arrived)
                require(awaiting.size < 192)
                awaiting[token] = arrived
                if (!paused) pace?.submitted(arrived)
                timings?.put(token, Timing(arrived))
                units.addLast(AccessUnit(token, key, size, data))
                feed()
            }
        }
    }

    private fun catchUpTo(token: Int, arrived: Long) {
        if (paused || pace == null || feed == null || units.size < 12) return
        val first = units.first.token
        if (arrived - checkNotNull(awaiting[first]) < 120_000_000L) return
        // Only the worker owns this FIFO. Leave all in-flight inputs and
        // output slots alone, even if they were marked reference-only.
        val waiting = units.size
        check(token - first == waiting)
        var bytes = 0
        while (units.isNotEmpty()) {
            val unit = units.removeFirst()
            awaiting.remove(unit.token)
            omit.remove(unit.token)
            bytes += unit.size
        }
        queued.addAndGet(-bytes)
        count.addAndGet(-waiting)
        feed.skipped(first, token)
    }

    private fun feedPlanar(decoder: PlanarDecoder) {
        val renderer = checkNotNull(compositor)
        val source = checkNotNull(feed)
        if (pipelined) {
            // Reserve a staging slot for each CPU credit. A reference-only
            // acknowledgement can return one without any GLES work.
            while (units.isNotEmpty() && planarPending.size < 2 &&
                planarPending.size < renderer.available && !closed.get()) {
                val unit = units.removeFirst()
                if (!decoder.submit(source, unit.token, unit.size)) return close()
                planarPending.addLast(unit.size)
            }
            return
        }
        while (units.isNotEmpty() && renderer.canStage && !closed.get()) {
            val unit = units.removeFirst()
            val image = renderer.planes
            val token = decoder.decode(source, unit.token, unit.size, image)
            if (token < 0) return close()
            queued.addAndGet(-unit.size)
            count.decrementAndGet()
            if (token == 0) continue
            checkNotNull(awaiting.remove(token))
            if (omit.remove(token)) {
                source.retired(token)
                continue
            }
            renderer.stagePlanar(token)
            source.decoded(token, image[4], image[5])
        }
    }

    private fun drainPlanar() {
        val renderer = checkNotNull(compositor)
        val decoder = checkNotNull(planar)
        val source = checkNotNull(feed)
        while (planarPending.isNotEmpty() && !closed.get()) {
            val image = renderer.planes
            val token = decoder.poll(image)
            if (token < 0) return
            queued.addAndGet(-planarPending.removeFirst())
            count.decrementAndGet()
            if (token > 0) {
                checkNotNull(awaiting.remove(token))
                if (omit.remove(token)) {
                    decoder.resolve(null)
                    source.retired(token)
                } else {
                    decoder.resolve(image)
                    renderer.stagePlanar(token)
                    source.decoded(token, image[4], image[5])
                }
            }
            feedPlanar(decoder)
        }
    }

    private fun feed() {
        planar?.let { return feedPlanar(it) }
        val decoder = codec ?: return
        while (inputs.isNotEmpty() && units.isNotEmpty()) {
            val index = inputs.removeFirst()
            val unit = units.removeFirst()
            val size = unit.size
            val input = checkNotNull(decoder.getInputBuffer(index))
            input.clear()
            require(input.remaining() >= size)
            if (unit.bytes != null) input.put(unit.bytes, 16, size)
            else {
                check(input.isDirect && !input.isReadOnly)
                val copied = checkNotNull(feed).fill(unit.token, input)
                // Closing or replacing a generation invalidates outstanding
                // native input slots. Never report it as a decoder fault.
                if (copied == 0) return close()
                check(copied == size)
            }
            queued.addAndGet(-size)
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
            val submitted = checkNotNull(awaiting.remove(token))
            timings?.get(token)?.decoded = System.nanoTime()
            if (omit.remove(token)) {
                codec.releaseOutputBuffer(index, false)
                timings?.remove(token)
                feed?.retired(token) ?: reply("13 $token")
                return@guarded
            }
            if (compositor == null) {
                require(direct.put(token, SurfacePacer.Slot(index, submitted)) == null)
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
        // slot. Let the scheduler order the capture while the GPU acquires it.
        reportReady(output.token, output.width, output.height)
    }

    private fun capture() {
        val output = checkNotNull(inFlight)
        val discard = discardInFlight
        discardInFlight = false
        compositor!!.stage(output.token, output.width, output.height, discard) {
            // The previous SurfaceTexture image is now latched. Pipeline
            // the next codec release with GL work on this acquired image.
            inFlight = null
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
        if (feed != null) return feed.decoded(token, w, h)
        val detail = timings?.remove(token)?.let {
            val announced = System.nanoTime()
            " ${(it.queued - it.arrived) / 1000} ${(it.decoded - it.queued) / 1000} ${(announced - it.decoded) / 1000}"
        } ?: ""
        reply("2 $token $w $h$detail")
    }

    fun present(words: IntArray) {
        val arrived = if (timings != null || pace != null) System.nanoTime() else 0
        worker.post {
            guarded(11) {
                val acquiring = inFlight
                if (deferred.isNotEmpty() ||
                    acquiring != null && (3 until words.size step 2).any { words[it] == acquiring.token }) {
                    // Both presenters limit outstanding commits to three.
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
            // The commit takes sole ownership now, before a later omit or
            // discard can arrive. The GL staging queue is independent.
            val slot = checkNotNull(direct.remove(words[3]))
            if (pace != null && pulses != null && !paused) {
                pace.enqueue(slot, words[0], arrived)
                drainSurface()
                return
            }
            presentSlot(slot.index)
        }
        acknowledge(words[0], arrived, begin)
        planar?.let(::feedPlanar)
    }

    private fun acknowledge(serial: Int, arrived: Long, begin: Long) {
        if (feed != null) return feed.committed(serial)
        val detail = if (timings != null) " ${(begin - arrived) / 1000} ${(System.nanoTime() - begin) / 1000}" else ""
        reply("3 $serial$detail")
    }

    // No pulse scheduling during first reveal, handoff or offscreen decode.
    fun visible(refreshHz: Float) {
        if (pace == null) return
        worker.post {
            guarded(11) {
                if (pulses == null) pulses = runCatching { Choreographer.getInstance() }.getOrNull()
                if (pace.displayRate(refreshHz)) {
                    // Do not leave an old-mode timer in charge of the first
                    // visible frame after a display change.
                    pulses?.removeFrameCallback(pulse)
                    drainSurface()
                }
            }
        }
    }

    private fun refreshSurface(frameTime: Long) {
        val queue = pace ?: return
        if (!queue.awaitingRefresh || paused) return
        if (queue.refresh(frameTime)) drainSurface() else pulses?.postFrameCallback(pulse)
    }

    private fun requestPulse(queue: SurfacePacer) {
        if (!queue.awaitingRefresh) {
            pulses?.postFrameCallback(pulse)
            queue.requested()
        }
    }

    private fun drainSurface() {
        val queue = pace ?: return
        worker.removeCallbacks(wake)
        while (queue.hasPending && !closed.get()) {
            val now = System.nanoTime()
            val delay = if (paused) 0L else queue.waitNs(now)
            if (delay > 0L) {
                requestPulse(queue)
                worker.postDelayed(wake, (delay + 500_000L) / 1_000_000L)
                return
            }
            val slot = queue.take()
            val spread = !paused && feed?.canSpread(now) == true
            val released = presentSlot(slot.index, queue.presentationHint(slot, now, spread))
            if (!paused && !closed.get()) {
                requestPulse(queue)
                queue.released(released)
            }
            acknowledge(slot.serial, slot.committedNs, now)
        }
    }

    private fun cancelPulse() {
        if (pace == null) return
        worker.removeCallbacks(wake)
        if (pace.awaitingRefresh) pulses?.removeFrameCallback(pulse)
        pace.reset()
    }

    private fun presentSlot(index: Int, hintNs: Long = 0L): Long {
        if (!paused) return releaseToScreen(index, hintNs)
        latest?.let { codec!!.releaseOutputBuffer(it, false) }
        latest = index
        return 0L
    }

    private fun releaseToScreen(index: Int, hintNs: Long = 0L): Long {
        // Presentation time belongs to the system clock. The access-unit
        // PTS is a private correlation token, never a wall-clock deadline.
        if (rendered == null) {
            codec!!.releaseOutputBuffer(index, true)
            return 0L
        }
        // Use this exact timestamp for stale-pulse rejection too. The
        // decoder thread can be preempted after the earlier queue check.
        val stamp = maxOf(System.nanoTime(), hintNs)
        codec!!.releaseOutputBuffer(index, stamp)
        return stamp
    }

    private fun discardOutput(token: Int) {
        val renderer = compositor
        if (renderer != null) {
            if (token == inFlight?.token) discardInFlight = true
            else renderer.discard(token)
        } else direct.remove(token)?.let { codec!!.releaseOutputBuffer(it.index, false) }
    }

    fun discard(token: Int) {
        worker.post {
            guarded(12) {
                discardOutput(token)
                renderNext()
                planar?.let(::feedPlanar)
            }
        }
    }

    fun omit(tokens: IntArray) {
        worker.post {
            guarded(14) {
                for (token in tokens) {
                    if (token in awaiting) omit.add(token)
                    // Only unacknowledged outputs can be omitted. If the
                    // ready notice is crossing the bridge, release the slot
                    // now. That original notice remains the sole completion.
                    else discardOutput(token)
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
                    feed?.retired(output.token) ?: reply("13 ${output.token}")
                }
                renderNext()
                planar?.let(::feedPlanar)
            }
        }
    }

    fun pause(value: Boolean) {
        worker.post {
            guarded(13) {
                if (value == paused) return@guarded
                paused = value
                if (paused) {
                    cancelPulse()
                    // Acknowledge in order and hold only the newest buffer.
                    drainSurface()
                } else {
                    latest?.let { releaseToScreen(it) }
                    latest = null
                    compositor?.draw()
                }
            }
        }
    }

    override fun close() {
        if (closed.compareAndSet(false, true)) release()
    }

    // close() may already have been requested by the presenter or a codec
    // callback. Observe actual producer retirement, including that case.
    fun afterRelease(ui: Handler, detach: Runnable) {
        if (released.isDone) return detach.run()
        // Don't pin a hidden view if a vendor codec hangs during release.
        ui.postDelayed(detach, 1000)
        released.thenRun {
            ui.post {
                ui.removeCallbacks(detach)
                detach.run()
            }
        }
    }

    private fun release() {
        // Do not purge the queue. quitSafely lets pending start() calls run
        // their rejection path and release any owned Surface wrappers.
        worker.postAtFrontOfQueue {
            try {
                units.clear()
                planarPending.clear()
                ready.clear()
                deferred.clear()
                MediaLifetime.release { cancelPulse() }
                pulses = null
                pace?.clear()
                direct.clear()
                inputs.clear()
                awaiting.clear()
                omit.clear()
                timings?.clear()
                latest = null
                inFlight = null
                MediaLifetime.release { planar?.close() }
                planar = null
                MediaLifetime.release { codec?.release() }
                codec = null
                MediaLifetime.release { compositor?.close() }
                compositor = null
                screen.close()
            } finally {
                MediaLifetime.avcEnds.incrementAndGet()
                released.complete(Unit)
                thread.quitSafely()
            }
        }
    }
}
