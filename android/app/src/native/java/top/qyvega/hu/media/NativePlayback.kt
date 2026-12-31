package top.qyvega.hu.media

import android.app.Activity
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.widget.FrameLayout
import org.json.JSONObject
import top.qyvega.hu.BuildConfig
import top.qyvega.hu.SessionNative
import top.qyvega.hu.input.DesktopBounds
import java.io.Closeable
import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicInteger
import kotlin.math.roundToInt

/**
 * Rust owns order, recovery and access to encoded packets. Each Generation
 * owns the platform surfaces and codec callbacks. Only setup, movement,
 * visibility and diagnostics touch the Activity thread.
 */
internal class NativePlayback(
    private val activity: Activity,
    private val parent: FrameLayout,
    private val handle: Long,
    private val epoch: Int,
    private val adapt: (Long) -> Int,
    private val onShown: (Int, Int, Boolean) -> Unit,
    private val onHidden: () -> Unit,
    private val interrupted: (failed: Boolean) -> Unit,
    private val audioOutput: (() -> PcmOutput)? = null,
    private val cadence: Boolean = false,
    private val parallel: Boolean = false,
    private val planeSlots: Boolean = false,
    private val recoverSlowAudio: Boolean = true,
    private val recoverSlowVideo: Boolean = true,
) : Closeable {
    companion object {
        @Volatile internal var testPanelVote = false
    }

    private val ui = Handler(Looper.getMainLooper())
    @Volatile private var active: Generation? = null
    private var previous: Generation? = null
    @Volatile private var closed = false
    private var muted = false
    private var visible = true
    private var bounds: DesktopBounds? = null
    private var serial = 0
    private var videoChanges = 0
    private var audioChanges = 0
    private var audioErrors = 0
    private var stage = 0
    private var decoderErrors = 0
    @Volatile private var lastInput = 0L

    fun input() { lastInput = System.nanoTime() }

    private inner class Generation(
        val id: Long,
        val width: Int,
        val height: Int,
        val stripes: Int,
        meta: IntArray,
    ) : VideoFeed {
        private val flags = meta[0]
        @Volatile var layer: VideoLayer? = null
        @Volatile var audio: AacPlayback? = null
        private var audioEpoch = 0
        // Only QA's direct single-picture decoder and real AudioTrack can
        // supply both output timestamps. No extra callbacks on release builds.
        override val outputTiming = if (BuildConfig.DEBUG && stripes == 1 && audioOutput == null) {
            OutputTiming(testPanelVote) { kind, token, ns -> reply(kind, token, (ns ushr 32).toInt(), ns.toInt()) }
        } else null
        val placement = LayerAuthority()
        private val received = AtomicInteger()
        private val ready = AtomicInteger()
        private val skipped = AtomicInteger()
        private val sent = AtomicInteger()
        private val accepted = AtomicInteger()
        private val deliveries = AtomicInteger()
        private val started = SystemClock.elapsedRealtime()
        private var sample = 0L
        private var reported = 0L
        private var receivePausesUntil = 0L
        private var viewVisible = false
        private var hidden = false
        private var disposed = false
        @Volatile private var lastSerial = 0
        private val stats = JSONObject().put("width", width).put("height", height).put("stripes", stripes)
            .put("codec", if (flags and 16 == 0) "h264" else "hevc")
            .put("encrypted", true).put("nativeSrtp", true).put("hpGeneration", epoch)
            .put("sinkGeneration", id).put("audioGeneration", id).put("reofferGeneration", id - 1)
            .put("sampleVisible", false).put("stage","waiting").put("audio",false)
            .apply {
                if (meta.size >= 5) {
                    if (meta[2] > 0) put("recoveryAttempts", meta[2]).put("lastTrigger", meta[3])
                    if (meta[4] > 0) put("autoH264Trigger", meta[4])
                }
            }

        private inline fun main(crossinline action: () -> Unit) {
            ui.post { if (!closed && active === this && !disposed) action() }
        }

        val keepImage get() = viewVisible && !hidden

        fun start() {
            require(width in 16..7680 && height in 16..4320 && width * height <= 8_388_608)
            require(stripes == 1 || stripes == 4)
            val mode = if (activity.window.isWideColorGamut) flags or 1 else flags
            // Muted connections need neither a decoder nor an AudioTrack. Preserve
            // parallel startup for audible sessions, gated until first presentation.
            if (!muted) prepareAudio()
            layer = VideoLayer(parent,width,height,stripes,mode,previous?.layer,::status,this)
                .also { it.background(!visible) }
        }

        private fun prepareAudio() {
            val run = ++audioEpoch
            try {
                audio = AacPlayback(activity, ::fetch, { audioStatus(run, it) },
                    { main { if (run == audioEpoch) interrupted(false) } },
                    audioOutput?.invoke(), outputTiming, recoverSlowAudio) { token, pcm ->
                    SessionNative.decodeEld(handle, epoch, id, token, pcm)
                }.also { it.mute(true) }
            } catch (_: RuntimeException) {
                audioFailed()
            }
        }

        private fun audioFailed() {
            // A dead AudioTrack or exhausted decoder cannot be unmuted. Retire
            // its late callbacks too. The toolbar can now start a new player.
            audioEpoch++
            audioErrors++
            audio?.close()
            audio = null
            reply(19, 1)
            stats.put("audio",false).put("audioRunning",false).put("audioUnavailable",true)
            stats.remove("audioQueueMs")
            stats.remove("audioOutput")
            interrupted(true)
        }

        private fun fetch(token: Int, buffer: ByteBuffer?, completedAudio: Int = 0): Int =
            SessionNative.fill(handle, epoch, id, token, buffer, completedAudio)
        override fun fill(token: Int, input: ByteBuffer) = fetch(token, input)
        override val activeCadence get() = cadence
        override val planeSlots get() = this@NativePlayback.planeSlots
        override fun canSpread(now: Long) = cadence && now - lastInput >= 500_000_000L
        override fun queueHevc(token: Int, size: Int) =
            SessionNative.queueHevc(handle, epoch, id, token, size, null)
        override fun engine() = NativeVideo.engine(flags and 16 != 0, width, height, stripes, parallel)

        private fun reply(kind: Int, token: Int = 0, a: Int = 0, b: Int = 0) {
            if (!closed && active === this) SessionNative.feedback(handle,epoch,id,kind,token,a,b)
        }

        override fun decoded(token: Int, width: Int, height: Int) {
            ready.incrementAndGet()
            reply(2,token,width,height)
        }

        override fun committed(serial: Int) {
            accepted.incrementAndGet()
            reply(3,serial)
        }

        override fun retired(token: Int) {
            // An omitted output is still a completed reference decode.
            ready.incrementAndGet()
            reply(13,token)
        }

        override fun skipped(first: Int, until: Int) {
            skipped.addAndGet(until - first)
            reply(20, first, until)
        }

        private fun status(message: String) {
            // Startup and telemetry from the existing shared Android layer.
            // Frame-rate acknowledgements above never parse a message.
            val parts = message.split(' ')
            fun n(index: Int) = parts.getOrNull(index)?.toIntOrNull() ?: 0
            when (n(0)) {
                1 -> {
                    main {
                        stats.put("hardware", n(1) == 1).put("lowLatency", n(2) == 1)
                            .put("decoder", if (n(8) == 1) "FFmpeg · HEVC 4:4:4" else "MediaCodec")
                            .put("planarHevc", n(8) == 1).put("parallelHevc", n(9) == 1)
                            .put("planeSlots", n(10) == 1)
                            .put("rendererConfirmed", true)
                            .put("renderer", when {
                                n(3) == 1 -> "OpenGL ES · TextureView"
                                n(5) == 1 -> "SurfaceView"
                                else -> "TextureView"
                            })
                    }
                    reply(1,n(5))
                }
                4 -> if (n(1) == lastSerial) reply(4,n(1),n(2))
                5 -> {
                    main { decoderErrors++; stats.put("decoderFailure",n(1)) }
                    reply(5,n(1))
                }
                6 -> main {
                    stats.put("updates",n(1)).put("surfaceP95Ms",n(2)/1000.0)
                        .put("surfaceHz",n(3)/10.0)
                    if (parts.size >= 6) stats.put("surfaceLong",n(4)).put("surfaceIntervals",n(5))
                    if (parts.size >= 8) stats.put("spreadCount",n(6)).put("spreadMaxUs",n(7))
                }
            }
        }

        private fun audioStatus(run: Int, message: String) = main {
            if (run != audioEpoch) return@main
            val parts = message.split(' ')
            fun n(index: Int) = parts.getOrNull(index)?.toLongOrNull() ?: 0L
            when (n(0)) {
                // 22 is a single corrupt packet. The decoder remains usable.
                5L -> if (n(1) == 22L) audioErrors++ else audioFailed()
                8L -> stats.put("audio",true).put("audioOutput","AudioTrack").put("audioUnavailable",false)
                9L -> stats.put("audioQueueMs",n(1)).put("audioTargetMs",n(2))
                    .put("audioUnderruns",n(3)).put("audioDroppedSamples",n(4))
                    .put("audioRunning",n(5)==1L).put("audioWorkerMs",n(6))
                    .put("audioCorrecting",n(7)==1L).put("audioStartupTrimMs",(n(8)+24)/48)
                    .put("audioClockAdjustedMs",(n(9)+24)/48)
                    .also {
                        if (parts.size >= 13) it.put("audioBaseMs", n(10)).put("audioStartFrames", n(11))
                            .put("audioExpandedMs", (n(12) + 24) / 48)
                    }
            }
        }

        private fun outputClocks(values: IntArray) {
            if (values.size < 36) return
            stats.put("audioSenderReports", values[32]).put("videoSenderReports", values[33])
                .put("correlatedAudio", values[34]).put("correlatedVideo", values[35])
            val timing = outputTiming ?: return
            if (!timing.enabled && values[34] > 0 && values[35] > 0 &&
                stats.optString("renderer") == "SurfaceView") {
                reply(15)
                timing.enabled = true
            }
            if (values.size < 49) return
            val intervals = timing.intervals.report()
            stats.put("pcmSamples", intervals.samples).put("pcmExcluded", intervals.excluded)
            fun distribution(prefix: String, valuesUs: IntArray) {
                for (index in 0..2) {
                    val key = prefix + when (index) { 0 -> "P50Ms"; 1 -> "P95Ms"; else -> "P99Ms" }
                    if (valuesUs.isEmpty()) stats.remove(key) else stats.put(key, valuesUs[index] / 1000.0)
                }
            }
            distribution("pcmQueue", intervals.queueUs)
            distribution("pcmDevice", intervals.deviceUs)
            distribution("pcmTotal", intervals.totalUs)
            val device = timing.track.report()
            val settings = device.settings
            stats.put("trackReads", device.reads).put("trackChanges", device.changes)
                .put("trackUnavailable", device.unavailable).put("trackRate", settings?.rate)
                .put("trackMode", settings?.mode).put("trackCapacityFrames", settings?.capacity)
                .put("trackBufferFrames", settings?.buffer).put("trackThresholdFrames", settings?.threshold)
                .put("headDeltaSamples", device.samples).put("headDeltaSkipped", device.skipped)
                .put("headDeltaRepeated", device.repeated)
            distribution("headDelta", device.deltaUs)
            stats.put("renderTimes", values[36]).put("trackTimes", values[37]).put("headTimes", values[38])
            fun series(prefix: String, at: Int) {
                val samples = values[at]
                stats.put(prefix + "Pairs", samples)
                if (samples == 0) return
                stats.put(prefix + "SignedP50Ms", values[at + 1] / 1000.0)
                    .put(prefix + "P50Ms", values[at + 2] / 1000.0)
                    .put(prefix + "P95Ms", values[at + 3] / 1000.0)
                    .put(prefix + "P99Ms", values[at + 4] / 1000.0)
            }
            series("av", 39)
            series("avHead", 44)
        }

        private fun network(fps: Int, backlog: Int, values: IntArray) {
            val at = SystemClock.elapsedRealtime()
            main {
                sample++
                reported = at
                outputClocks(values)
                // 36 counters, optional 13 clock readings, then the hint lifetime.
                receivePausesUntil = if (values.size == 37 || values.size == 50) at + values.last() else 0L
                stats.put("fps",fps / 1000.0).put("backlog",backlog)
                    .put("packets",values[0]).put("videoPackets",values[0]).put("lost",values[1])
                    .put("mediaRejected",values[2]).put("rejected",values[2]).put("drops",values[3])
                    .put("dropped",values[3]).put("submitToCommitP95Ms",values[4]/1000.0)
                    .put("packetToCommitP50Ms",values[5]/1000.0)
                    .put("packetToCommitP95Ms",values[6]/1000.0)
                    .put("packetToCommitP99Ms",values[7]/1000.0)
                    .put("referenceOnly",values[10]).put("supersededOutputs",values[12])
                    .put("audioPackets",values[14]).put("receiveRetries",values[15])
                    .put("relayErrors",values[16]).put("feedback",values[17])
                    .put("audioRejected",values[18]).put("videoRejected",values[19])
                    .put("rejectedOtherPort",values[20]).put("pictures",values[21])
                    .put("assemblyStalls",values[22]).put("assemblySkipped",values[23])
                    .put("assemblyMalformed",values[24]).put("keyPictures",values[25])
                    .put("burstReferenceOnly",values[26]).put("peakPending",values[27])
                    .put("decoderP95Ms",values[28]/1000.0).put("assemblyP95Ms",values[29]/1000.0)
                    .put("displayPriority",values[30] == 1).put("catchUps",values[31])
                    .put("lateStripes",values[11]).put("beforeKey",values[13])
                if (stage == 3 && viewVisible && !hidden && parent.isShown) {
                    stats.put("adaptiveLevel",adapt(id))
                }
            }
        }

        fun snapshot(): JSONObject {
            val now = SystemClock.elapsedRealtime()
            val foreground = parent.isShown && parent.windowVisibility == android.view.View.VISIBLE
            val outgoing = sent.get()
            val commits = accepted.get()
            val inputs = received.get()
            val decoded = ready.get()
            val skippedInputs = skipped.get()
            val playback = audio
            val running = stage == 3 && viewVisible && !hidden && !disposed
            val record = JSONObject(stats.toString())
                .put("at",now).put("streaming",running).put("sampleVisible",running && foreground)
                .put("virtual",viewVisible && !hidden).put("reoffering",stage == 1 || stage == 2).put("commits",commits)
                .put("submitted",inputs).put("decoded",decoded).put("batches",deliveries.get())
                .put("pendingCommits",maxOf(0,outgoing-commits))
                .put("skippedBeforeDecode",skippedInputs)
                .put("processingQueueSize",maxOf(0,inputs-decoded-skippedInputs))
                .put("videoChanges",videoChanges).put("audioChanges",audioChanges)
                .put("audioFrames",playback?.decoded).put("audioConcealed",playback?.silenceFrames)
                .put("audioHardware",playback?.hardware).put("audioErrors",audioErrors)
                .put("audioBackend",playback?.backend).put("audioQueueDrops",playback?.dropped)
                .put("audioRestarts",playback?.restarts).put("audioFailure",playback?.lastCodecFailure)
                .put("audioSlowFallback",playback?.slowFallback == true && playback.backend == "FFmpeg")
                .put("decoderErrors",decoderErrors).put("generationAgeMs",now-started)
                .put("activeCadence",cadence)
                .put("receivePauses",running && foreground && now < receivePausesUntil)
            outputTiming?.rates?.let { rates ->
                record.put("panelVote",rates.panelVote).put("surfaceVoteMilliHz",rates.requested)
                    .put("surfaceVoteCount",rates.voteCount).put("surfaceVoteErrors",rates.voteErrors)
                    .put("modeMilliHz",rates.mode).put("appMilliHz",rates.app)
                    .put("rateReads",rates.reads).put("rateChanges",rates.changes)
            }
            if (reported > 0) record.put("relaySample",sample).put("relayRequestedAt",reported)
                .put("relayAgeMs",now-reported)
            return record
        }

        fun command(kind: Int, first: Int, second: Int, third: Int, words: IntArray?) {
            when (kind) {
                2 -> {
                    deliveries.incrementAndGet()
                    received.incrementAndGet()
                    layer?.decode(first, second and 1 != 0, third,
                        restart = recoverSlowVideo && second and 2 != 0)
                }
                3 -> {
                    deliveries.incrementAndGet()
                    audio?.submit(first,second,third) ?: fetch(first,null)
                }
                4 -> {
                    if (placement.submit(first)) main {
                        hidden = false
                        place()
                    }
                    sent.incrementAndGet()
                    layer?.present(checkNotNull(words))
                }
                5 -> checkNotNull(words).forEach { layer?.discard(it) }
                6 -> layer?.omit(checkNotNull(words))
                7 -> network(first,third,checkNotNull(words))
                8 -> main {
                    if (hidden || viewVisible) return@main
                    viewVisible = true
                    previous?.close()
                    previous = null
                    stats.put("stage","measuring")
                    syncAudio()
                    onShown(first,second,third != 0)
                }
                10 -> main { hold() }
            }
        }

        fun place() {
            val commit = placement.commit
            if (hidden || disposed || commit == 0) return
            val vw = parent.width
            val vh = parent.height
            if (vw <= 0 || vh <= 0) return
            val r = bounds?.takeIf { viewVisible && it.viewWidth == vw && it.viewHeight == vh }
            val scale = minOf(vw.toFloat() / width, vh.toFloat() / height)
            val w = r?.width ?: width * scale
            val h = r?.height ?: height * scale
            val x = r?.left ?: (vw - w) / 2f
            val y = r?.top ?: (vh - h) / 2f
            lastSerial = ++serial
            reply(14,lastSerial,commit)
            layer?.place(lastSerial,intArrayOf(x.roundToInt(), y.roundToInt(),
                maxOf(1,(x+w).roundToInt()-x.roundToInt()), maxOf(1,(y+h).roundToInt()-y.roundToInt()),
                0,0,vw,vh))
        }

        fun syncAudio() {
            if (disposed) return
            val silent = muted || !viewVisible || hidden
            if (!silent && audio == null) prepareAudio()
            // The local fence also handles AAC packets already in flight.
            audio?.mute(silent)
            reply(19, if (silent || audio == null) 1 else 0)
        }

        fun hide() {
            hidden = true
            previous?.close()
            previous = null
            viewVisible = false
            lastSerial = ++serial
            layer?.place(lastSerial, null)
            syncAudio()
            onHidden()
        }

        fun hold() {
            if (disposed) return
            disposed = true
            audio?.close()
            audio = null
            layer?.hold()
        }

        fun close() {
            hold()
            layer?.close()
            layer = null
        }
    }

    fun command(generation: Long, kind: Int, first: Int, second: Int, third: Int, words: IntArray?) {
        if (closed) return
        if (kind == 9) {
            // Session-level Hold can precede the UI creation of this
            // generation, or even the first packet requiring a decoder.
            // Reset here in presenter order, never after a later submit.
            val keep = if (first == 4) (second.toLong() shl 32) or (third.toLong() and 0xffffffffL) else null
            active?.takeIf { it.id <= generation }?.let {
                it.placement.withdraw()
                // Stop queued decoder output before waiting for the UI.
                // The surface itself can stay only if already visible.
                if (keep != null) it.layer?.hold()
            }
            ui.post {
                if (closed) return@post
                val current = active
                val target = LayerAuthority.target(
                    generation, current?.id, previous?.id, keep,
                    current?.keepImage == true, previous?.keepImage == true,
                )
                when (target) {
                    LayerAuthority.Target.FREEZE_CURRENT -> {
                        checkNotNull(current).hold()
                        previous?.close()
                        previous = null
                    }
                    LayerAuthority.Target.RESTORE_RETAINED -> current?.close()
                    LayerAuthority.Target.CURRENT_AND_RETAINED -> checkNotNull(current).hide()
                    LayerAuthority.Target.RETAINED -> {
                        previous?.close()
                        previous = null
                        if (current?.keepImage != true) onHidden()
                    }
                    LayerAuthority.Target.NONE -> Unit
                }
            }
            return
        }
        if (kind == 1) {
            val meta = checkNotNull(words)
            ui.post {
                if (closed || (active?.id ?: -1) >= generation) return@post
                val old = active
                // A failed warm-up has no visible desktop. Preserve the
                // last authorized layer through retries until a new picture
                // is visible, or an explicit hold hides every generation.
                if (old?.keepImage == true) {
                    previous?.close()
                    previous = old
                }
                if (old != null) {
                    videoChanges++
                    audioChanges++
                    if (old === previous) old.hold() else old.close()
                }
                val next = Generation(generation, first, second, third, meta)
                active = next
                try {
                    next.start()
                } catch (_: Exception) {
                    next.close()
                    SessionNative.feedback(handle,epoch,generation,5,1,0,0)
                }
            }
            return
        }
        active?.takeIf { it.id == generation }?.command(kind,first,second,third,words)
    }

    fun state(value: Int) { stage = value }

    fun visibility(value: Boolean) {
        visible = value
        active?.layer?.background(!value)
    }

    fun mute(value: Boolean) {
        if (muted == value) return
        muted = value
        active?.syncAudio()
    }

    fun place(value: DesktopBounds) {
        bounds = value
        active?.place()
    }

    fun stats(): JSONObject = active?.snapshot() ?: JSONObject().put("stage","opening")

    override fun close() {
        if (closed) return
        closed = true
        active?.close()
        active = null
        previous?.close()
        previous = null
    }
}
