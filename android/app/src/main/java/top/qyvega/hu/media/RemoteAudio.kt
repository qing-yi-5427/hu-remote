package top.qyvega.hu.media

import android.content.Context
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioTrack
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.Process
import android.os.SystemClock
import java.io.Closeable
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import kotlin.math.max

/** 48 kHz stereo, one ten-millisecond AAC-ELD frame per binary message. */
internal class RemoteAudio(context: Context, private val reply: (String) -> Unit) : Closeable {
    private val thread = HandlerThread("Hu audio", Process.THREAD_PRIORITY_AUDIO).apply { start() }
    private val worker = Handler(thread.looper)
    private val manager = context.getSystemService(AudioManager::class.java)
    private val closed = AtomicBoolean()
    private val queue = AtomicInteger()
    private val overflow = AtomicInteger()
    private val generation = AtomicInteger()
    private var requested = false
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
    private val clock = PcmClock()
    private var primeEpoch = 0
    private val prime = Runnable { guarded { startBuffered() } }
    private val attributes = AudioAttributes.Builder()
        .setUsage(AudioAttributes.USAGE_MEDIA)
        .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
        .build()
    private val focus = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
        .setAudioAttributes(attributes)
        .setAcceptsDelayedFocusGain(true)
        .setOnAudioFocusChangeListener({ change ->
            if (!closed.get()) {
                runCatching {
                    when (change) {
                        AudioManager.AUDIOFOCUS_GAIN -> {
                            focused = requested && !muted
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
        }, worker).build()

    init {
        run {
            openTrack()
            reply("8")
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
        if (Build.VERSION.SDK_INT >= 31) startFrames = output.setStartThresholdInFrames(startFrames)
    }

    private fun write(output: AudioTrack, packet: ByteArray, bytes: Int): Int {
        var offset = 0
        if (output.playState != AudioTrack.PLAYSTATE_PLAYING) {
            // Prime the device after a start, seek or focus interruption.
            // A short write means its buffer filled before our requested size.
            offset = output.write(packet, PcmClock.HEADER, bytes, AudioTrack.WRITE_NON_BLOCKING)
            if (offset < 0) return offset
            if (offset < bytes || accepted + offset / 4 >= startFrames) output.play()
            if (offset == bytes) return offset
        }
        val n = output.write(packet, PcmClock.HEADER + offset, bytes - offset, AudioTrack.WRITE_BLOCKING)
        return if (n < 0) n else n + offset
    }

    private fun guarded(action: () -> Unit) {
        if (closed.get()) return
        try { action() } catch (_: RuntimeException) {
            reply("5 20")
            close()
        }
    }

    private fun run(action: () -> Unit) {
        if (!closed.get()) worker.post { guarded(action) }
    }

    fun pcm(packet: ByteArray) {
        if (closed.get()) return
        val epoch = generation.get()
        val receivedAt = SystemClock.elapsedRealtime()
        if (queue.incrementAndGet() > 32) {
            queue.decrementAndGet()
            overflow.incrementAndGet()
            return
        }
        run {
            queue.decrementAndGet()
            if (epoch != generation.get() || muted) return@run
            if (!requested) {
                requested = true
                focused = manager.requestAudioFocus(focus) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED
                if (focused) track?.setVolume(1f)
            }
            // Requesting focus can block long enough to fill a software queue.
            // Sample it after the call and finish collecting the entire burst
            // before writing the first packet into the device buffer.
            if (!focused || closed.get() || epoch != generation.get()) return@run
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
            playPacket(block, clock.bytes, pending)
        }
    }

    private fun startBuffered() {
        if (clock.started || queue.get() > 0 || !focused || muted) return
        while (!closed.get() && primeEpoch == generation.get() && clock.buffered > 0) {
            val packet = clock.take()
            playPacket(packet, PcmClock.BYTES, clock.buffered + queue.get())
        }
    }

    private fun playPacket(packet: ByteArray, bytes: Int, pending: Int) {
        var output = track ?: return
        var n = write(output, packet, bytes)
        // A BT or USB route change can invalidate the track. Keep the RTP
        // clock and decoder while replacing only the output.
        if (n == AudioTrack.ERROR_DEAD_OBJECT && SystemClock.elapsedRealtime() >= nextReopen) {
            nextReopen = SystemClock.elapsedRealtime() + 1500
            previousUnderruns = underruns
            output.release()
            track = null
            accepted = 0
            samples = 0
            output = openTrack()
            n = write(output, packet, bytes)
        }
        check(n >= 0)
        accepted += n / 4
        dropped += (bytes - n) / 4
        val playing = output.playState == AudioTrack.PLAYSTATE_PLAYING
        val notify = ++samples % 25 == 0 || samples == 1 || playing != reportedPlaying
        if (notify || samples % 5 == 0) {
            val current = previousUnderruns + output.underrunCount
            if (current > underruns) clock.underrun(SystemClock.elapsedRealtime())
            underruns = current
            val deviceFrames = (accepted - output.playbackHeadPosition.toLong()) and 0xffff_ffffL
            deviceMs = (deviceFrames.coerceAtMost(output.bufferSizeInFrames.toLong()) / 48).toInt()
            if (notify) report(playing, pending, deviceMs)
        }
    }

    private fun report(playing: Boolean, pending: Int, deviceMs: Int) {
        reportedPlaying = playing
        dropped += overflow.getAndSet(0) * PcmClock.SAMPLES.toLong()
        val queuedMs = pending * 10 + deviceMs
        reply("9 $queuedMs ${clock.targetMs} $underruns $dropped ${if (playing) 1 else 0} ${pending * 10} " +
            "${if (clock.correcting) 1 else 0} ${clock.trimmed} ${clock.shortened}")
    }

    private fun reset() {
        worker.removeCallbacks(prime)
        clock.reset()
        track?.let { output ->
            if (output.playState == AudioTrack.PLAYSTATE_PLAYING) output.pause()
            output.flush()
            configureReserve(output)
        }
        accepted = 0
        deviceMs = 0
        samples = 0
        if (reportedPlaying) report(false, 0, 0)
    }

    private fun abandon() {
        if (requested) manager.abandonAudioFocusRequest(focus)
        requested = false
        focused = false
    }

    fun mute(value: Boolean) {
        generation.incrementAndGet()
        run {
            muted = value
            if (muted) {
                reset()
                abandon()
            }
        }
    }

    fun flush() {
        generation.incrementAndGet()
        run { reset() }
    }

    override fun close() {
        if (!closed.compareAndSet(false, true)) return
        worker.removeCallbacks(prime)
        worker.post {
            clock.reset()
            runCatching { abandon() }
            runCatching { track?.release() }
            track = null
            thread.quitSafely()
        }
    }
}
