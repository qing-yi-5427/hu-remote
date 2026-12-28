package top.qyvega.hu.media

import android.content.Context
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioTimestamp
import android.media.AudioTrack
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.os.Process
import android.os.SystemClock
import java.io.Closeable
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import kotlin.math.max

/** Decoder output boundary. A codec-only test can consume PCM in memory
 * without constructing an AudioTrack or requesting audio focus. */
internal interface PcmOutput : Closeable {
    fun pcm(packet: ByteArray)
    fun mute(value: Boolean)
    fun flush()
}

/** 48 kHz stereo, one ten-millisecond AAC-ELD frame per binary message. */
internal class RemoteAudio(
    context: Context,
    private val reply: (String) -> Unit,
    private val interrupted: () -> Unit,
    private val timing: OutputTiming?,
    startMs: Int = PcmClock.BASE_MS,
) : PcmOutput {
    constructor(context: Context, reply: (String) -> Unit, interrupted: () -> Unit) :
        this(context, reply, interrupted, null)

    private val timestamp = if (timing != null) AudioTimestamp() else null
    private val manager = context.getSystemService(AudioManager::class.java)
    private val closed = AtomicBoolean()
    private val queue = AtomicInteger()
    private val overflow = AtomicInteger()
    private val generation = PcmEpoch()
    private var focus: AudioFocusRequest? = null
    private var focused = false
    private var muted = false
    private var track: AudioTrack? = null
    private var accepted = 0L
    private var dropped = 0L
    private var samples = 0
    private val reserve = PcmClock.BASE_MS * 48
    private var deviceMs = 0
    private var underruns = 0
    private var previousUnderruns = 0
    private var nextReopen = 0L
    private var startFrames = 0
    private var reportedPlaying = false
    private val clock = PcmClock(startMs)
    private var primeEpoch = 0
    private val prime = Runnable { guarded { startBuffered() } }
    private val attributes = AudioAttributes.Builder()
        .setUsage(AudioAttributes.USAGE_MEDIA)
        .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
        .build()
    private val focusEvents = Handler(Looper.getMainLooper())
    private val thread = HandlerThread("Hu audio", Process.THREAD_PRIORITY_AUDIO).apply { start() }
    private val worker = Handler(thread.looper)

    private fun buildFocusRequest(id: Int) = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
        .setAudioAttributes(attributes)
        .setAcceptsDelayedFocusGain(true)
        .setOnAudioFocusChangeListener({ change -> focusChanged(id, change) }, focusEvents)
        .build()

    // Permanent loss has no matching GAIN. Mark the session muted so the
    // next tap explicitly asks for playback. Never retry on each 10 ms packet
    // or steal focus on returning to the foreground. Both calls run on main.
    private fun stopForFocus(id: Int) {
        if (closed.get() || id != generation.focusId) return
        mute(true)
        interrupted()
    }

    private fun focusChanged(id: Int, change: Int) {
        if (change == AudioManager.AUDIOFOCUS_LOSS) return stopForFocus(id)
        // A full device buffer can keep the audio worker inside drain().
        // Interrupt retries here, then serialize all AudioTrack operations
        // on the worker in the same order as PCM, mute and flush messages.
        val lost = change != AudioManager.AUDIOFOCUS_GAIN &&
            change != AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK
        if (closed.get() || !generation.acceptFocus(id, lost)) return
        run {
            if (focus == null || muted) return@run
            when (change) {
                AudioManager.AUDIOFOCUS_GAIN -> {
                    focused = true
                    track?.setVolume(1f)
                }
                AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> track?.setVolume(.2f)
                else -> {
                    focused = false
                    reset()
                }
            }
        }
    }

    init {
        MediaLifetime.audioStarts.incrementAndGet()
        run {
            openTrack()
            if (!closed.get()) reply("8")
        }
    }

    private fun openTrack(): AudioTrack {
        val format = AudioFormat.Builder()
            .setSampleRate(48000)
            .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO)
            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
            .build()
        val min = AudioTrack.getMinBufferSize(48000, AudioFormat.CHANNEL_OUT_STEREO, AudioFormat.ENCODING_PCM_16BIT)
        require(min > 0)
        val output = AudioTrack.Builder()
            .setAudioAttributes(attributes)
            .setAudioFormat(format)
            .setTransferMode(AudioTrack.MODE_STREAM)
            .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
            .setBufferSizeInBytes(max(min, reserve * 4))
            .build()
        track = output
        require(output.state == AudioTrack.STATE_INITIALIZED)
        configureReserve(output)
        return output
    }

    private fun configureReserve(output: AudioTrack) {
        val frames = output.setBufferSizeInFrames(reserve)
        startFrames = minOf(if (frames > 0) frames else output.bufferSizeInFrames, reserve).coerceAtLeast(1)
        // Keep the full device reserve. Only instrumentation requests an
        // earlier start. Read back the accepted threshold instead of assuming
        // an OEM device honored it.
        if (Build.VERSION.SDK_INT >= 31) {
            startFrames = output.setStartThresholdInFrames(minOf(startFrames, clock.baseMs * 48))
        }
    }

    private fun guarded(action: () -> Unit) {
        if (closed.get()) return
        try { action() } catch (_: RuntimeException) {
            if (!closed.compareAndSet(false, true)) return
            MediaLifetime.trackErrors.incrementAndGet()
            try { reply("5 20") } finally { release() }
        }
    }

    private fun run(action: () -> Unit) {
        if (!closed.get()) worker.post { guarded(action) }
    }

    override fun pcm(packet: ByteArray) {
        if (closed.get()) return
        val epoch = generation.current
        val focusId = generation.focusId
        val receivedAt = SystemClock.elapsedRealtime()
        if (queue.incrementAndGet() > 32) {
            queue.decrementAndGet()
            overflow.incrementAndGet()
            return
        }
        run {
            queue.decrementAndGet()
            if (cancelled(epoch) || muted) return@run
            if (focus == null) {
                // A fresh listener lets us reject delayed callbacks after mute.
                val request = buildFocusRequest(focusId)
                focus = request
                val result = manager.requestAudioFocus(request)
                focused = result == AudioManager.AUDIOFOCUS_REQUEST_GRANTED
                if (focused) track?.setVolume(1f)
                if (result == AudioManager.AUDIOFOCUS_REQUEST_FAILED) {
                    focusEvents.post { stopForFocus(focusId) }
                }
            }
            // Requesting focus can block long enough to fill a software queue.
            // Sample it after the call and finish collecting the entire burst
            // before writing the first packet into the device buffer.
            if (!focused || cancelled(epoch)) return@run
            clock.arrived(receivedAt)
            if (!clock.started) {
                val delay = clock.buffer(packet, startFrames, SystemClock.uptimeMillis())
                if (delay >= 0 && queue.get() == 0) {
                    primeEpoch = epoch
                    worker.removeCallbacks(prime)
                    if (delay > 0) worker.postDelayed(prime, delay) else startBuffered()
                }
                return@run
            }
            val pending = queue.get()
            val block = clock.adjust(packet, pending, deviceMs) ?: return@run
            playPacket(block, clock.bytes, pending, epoch)
        }
    }

    private fun startBuffered() {
        if (clock.started || queue.get() > 0 || !focused || muted) return
        while (!cancelled(primeEpoch) && clock.buffered > 0) {
            val packet = clock.take()
            playPacket(packet, PcmClock.BYTES, clock.buffered + queue.get(), primeEpoch)
        }
    }

    // BT and USB route changes can invalidate a track. Keep the clock and decoder.
    private fun reopen(output: AudioTrack): AudioTrack {
        nextReopen = SystemClock.elapsedRealtime() + 1500
        MediaLifetime.trackReopens.incrementAndGet()
        previousUnderruns = finalUnderruns(output)
        underruns = previousUnderruns
        track = null
        MediaLifetime.release { output.release() }
        timing?.reset()
        accepted = 0
        samples = 0
        deviceMs = 0
        return openTrack()
    }

    private fun cancelled(epoch: Int) = closed.get() || epoch != generation.current

    private fun playPacket(packet: ByteArray, bytes: Int, pending: Int, epoch: Int) {
        var output = track ?: return
        val firstFrame = accepted
        var priming = output.playState != AudioTrack.PLAYSTATE_PLAYING
        PcmWriter.drain(bytes, { cancelled(epoch) }, SystemClock::uptimeMillis, SystemClock::sleep,
            recover = { error ->
                if (error != AudioTrack.ERROR_DEAD_OBJECT || SystemClock.elapsedRealtime() < nextReopen) false
                else {
                    output = reopen(output)
                    priming = true
                    true
                }
            },
            accept = { frames, short ->
                accepted += frames
                // A short write means the device filled before our requested threshold.
                if (priming && (short || accepted >= startFrames)) {
                    output.play()
                    priming = false
                }
            },
        ) { offset, size ->
            output.write(packet, PcmClock.HEADER + offset, size, AudioTrack.WRITE_NON_BLOCKING)
        }
        if (cancelled(epoch)) return
        if (accepted - firstFrame == PcmClock.SAMPLES.toLong()) {
            timing?.accepted(packet, bytes, firstFrame)
        }
        val playing = output.playState == AudioTrack.PLAYSTATE_PLAYING
        val notify = ++samples % 25 == 0 || samples == 1 || playing != reportedPlaying
        if (notify || samples % 5 == 0) {
            val current = max(underruns, previousUnderruns + output.underrunCount)
            if (current > underruns) clock.underrun(SystemClock.elapsedRealtime())
            underruns = current
            val head = output.playbackHeadPosition.toLong()
            if (playing && timing?.enabled == true && timestamp != null) {
                val at = System.nanoTime()
                timing.audio(head, at, accepted, at, estimate = true)
                if (runCatching { output.getTimestamp(timestamp) }.getOrDefault(false)) {
                    val now = System.nanoTime()
                    timing.audio(timestamp.framePosition, timestamp.nanoTime, accepted, now, estimate = false)
                    timing.track.observe(head, at, timestamp.framePosition, timestamp.nanoTime, accepted, now)
                }
                if (notify) {
                    timing.track.configured(runCatching {
                        TrackTiming.Settings(output.sampleRate, output.performanceMode, output.bufferCapacityInFrames,
                            output.bufferSizeInFrames,
                            if (Build.VERSION.SDK_INT >= 31) output.startThresholdInFrames else null)
                    }.getOrNull())
                }
            }
            val deviceFrames = (accepted - head) and 0xffff_ffffL
            deviceMs = (deviceFrames.coerceAtMost(output.bufferSizeInFrames.toLong()) / 48).toInt()
            if (notify) report(playing, pending, deviceMs)
        }
    }

    // The last periodic update may predate a final underrun or a track loss.
    private fun finalUnderruns(output: AudioTrack?): Int = try {
        max(underruns, previousUnderruns + (output?.underrunCount ?: 0).coerceAtLeast(0))
    } catch (_: RuntimeException) { underruns }

    private fun report(playing: Boolean, pending: Int, deviceMs: Int) {
        reportedPlaying = playing
        dropped += overflow.getAndSet(0) * PcmClock.SAMPLES.toLong()
        val queuedMs = pending * 10 + deviceMs
        val details = if (timing == null) "" else
            " ${clock.baseMs} $startFrames ${clock.lengthened}"
        reply("9 $queuedMs ${clock.targetMs} $underruns $dropped ${if (playing) 1 else 0} ${pending * 10} " +
            "${if (clock.correcting) 1 else 0} ${clock.trimmed} ${clock.shortened}$details")
    }

    private fun reset() {
        worker.removeCallbacks(prime)
        clock.reset()
        track?.let { output ->
            if (output.playState == AudioTrack.PLAYSTATE_PLAYING) output.pause()
            output.flush()
            configureReserve(output)
        }
        timing?.reset()
        accepted = 0
        deviceMs = 0
        samples = 0
        if (reportedPlaying) report(false, 0, 0)
    }

    private fun abandon() {
        val request = focus
        focus = null
        focused = false
        if (request != null) manager.abandonAudioFocusRequest(request)
    }

    override fun mute(value: Boolean) {
        generation.invalidate(abandonFocus = value)
        run {
            if (muted == value) return@run
            muted = value
            if (muted) {
                reset()
                abandon()
            }
        }
    }

    override fun flush() {
        generation.invalidate()
        run { reset() }
    }

    override fun close() {
        if (closed.compareAndSet(false, true)) release()
    }

    private fun release() {
        worker.removeCallbacks(prime)
        worker.postAtFrontOfQueue {
            try {
                clock.reset()
                MediaLifetime.finalUnderruns.addAndGet(finalUnderruns(track))
                MediaLifetime.release { abandon() }
                MediaLifetime.release { track?.release() }
                track = null
            } finally {
                MediaLifetime.audioEnds.incrementAndGet()
                thread.quitSafely()
            }
        }
    }
}
