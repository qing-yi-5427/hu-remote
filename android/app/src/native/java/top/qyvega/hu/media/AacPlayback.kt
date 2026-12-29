package top.qyvega.hu.media

import android.content.Context
import android.media.AudioFormat
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Handler
import android.os.HandlerThread
import android.os.Process
import top.qyvega.hu.BuildConfig
import java.io.Closeable
import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

/** AAC-ELD, raw 48 kHz stereo access units. A new transport generation always
 * owns a fresh codec and output reserve, never the previous session's PCM. */
internal class AacPlayback(
    context: Context,
    private val fetch: (Int, ByteBuffer?, Int) -> Int,
    private val report: (String) -> Unit,
    interrupted: () -> Unit,
    audio: PcmOutput? = null,
    private val timing: OutputTiming? = null,
    private val recoverSlowAudio: Boolean = true,
    private val software: ((Int, ByteArray) -> Int)? = null,
) : MediaCodec.Callback(), Closeable {
    private class UnitIn(val token: Int, val size: Int, val concealed: Int, val epoch: Int)
    private val session = AtomicInteger()
    private val closed = AtomicBoolean()
    private val count = AtomicInteger()
    private val thread = HandlerThread("Hu AAC", Process.THREAD_PRIORITY_AUDIO).apply { start() }
    private val worker = Handler(thread.looper)
    private val input = ArrayDeque<Int>()
    private val queued = ArrayDeque<UnitIn>()
    private val waiting = ArrayDeque<UnitIn>()
    private val retried = HashSet<String>()
    private var completed = 0
    private val audio = audio ?: RemoteAudio(
        context.applicationContext, report, interrupted, timing,
        if (BuildConfig.DEBUG && timing != null) testStartMs else PcmClock.BASE_MS,
    )
    private val silence = ByteArray(PcmClock.HEADER + PcmClock.BYTES)
    private var codec: MediaCodec? = null
    private var ticks = 0L
    private var candidates = ArrayDeque<String>()
    @Volatile private var muted = false
    @Volatile private var failed = false
    @Volatile var decoded = 0L
        private set
    @Volatile var silenceFrames = 0L
        private set
    @Volatile var dropped = 0L
        private set
    @Volatile var backend = "starting"
        private set
    @Volatile var restarts = 0
        private set
    @Volatile var lastCodecFailure = 0
        private set
    @Volatile var hardware = false
        private set
    @Volatile var slowFallback = false
        private set

    // MediaCodec can stop returning PCM without ever raising onError. Arm
    // only when a real queue has formed, never poll during normal playback.
    private var watchedEpoch: Int? = null
    private val delayedSwitch = Runnable {
        val epoch = watchedEpoch
        watchedEpoch = null
        if (epoch == session.get() && backlogged()) {
            slowFallback = true
            restarts++
            candidates.clear()
            releaseDecoder(retry = true)
            start()
        }
    }

    private fun backlogged() = codec != null && software != null && recoverSlowAudio &&
        !closed.get() && !failed && !muted && queued.size + waiting.size >= 12

    private fun watchBacklog() {
        val epoch = if (backlogged()) session.get() else null
        if (watchedEpoch == epoch) return
        if (watchedEpoch != null) worker.removeCallbacks(delayedSwitch)
        watchedEpoch = epoch
        // 120 ms of unconfirmed input must persist for another 180 ms.
        // Even a completely stalled codec then has room in the 64-unit queue.
        if (epoch != null) worker.postDelayed(delayedSwitch, 180)
    }

    init {
        worker.post {
            if (!closed.get()) {
                if (BuildConfig.DEBUG && forceSoftware) {
                    start()
                    return@post
                }
                candidates = runCatching {
                    val choices = MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos.filter {
                        !it.isEncoder && !it.isAlias && it.supportedTypes.any { type -> type.equals(MIME, true) }
                    }.sortedByDescending { info ->
                        val declared = runCatching {
                            info.getCapabilitiesForType(MIME).profileLevels.any {
                                it.profile == MediaCodecInfo.CodecProfileLevel.AACObjectELD
                            }
                        }.getOrDefault(false)
                        (if (declared) 2 else 0) + if (info.isHardwareAccelerated) 1 else 0
                    }
                    ArrayDeque(choices.map { it.name })
                }.getOrDefault(ArrayDeque())
                start()
            }
        }
    }

    private fun start() {
        while (candidates.isNotEmpty() && !closed.get()) {
            val name = candidates.removeFirst()
            try {
                val next = MediaCodec.createByCodecName(name)
                codec = next
                hardware = next.codecInfo.isHardwareAccelerated
                val format = MediaFormat.createAudioFormat(MIME, 48_000, 2).apply {
                    setInteger(MediaFormat.KEY_AAC_PROFILE, MediaCodecInfo.CodecProfileLevel.AACObjectELD)
                    setInteger(MediaFormat.KEY_PCM_ENCODING, AudioFormat.ENCODING_PCM_16BIT)
                    setInteger(MediaFormat.KEY_PRIORITY, 0)
                    setInteger(MediaFormat.KEY_IS_ADTS, 0)
                    // ISO 14496-3 audioObjectType=39, 480 samples, stereo.
                    setByteBuffer("csd-0", ByteBuffer.wrap(byteArrayOf(0xf8.toByte(),0xe6.toByte(),0x50,0)))
                }
                next.setCallback(this, worker)
                next.configure(format, null, null, 0)
                next.start()
                backend = "MediaCodec"
                return
            } catch (_: Exception) {
                releaseDecoder()
            }
        }
        if (closed.get()) return
        if (software == null) return fail()
        hardware = false
        backend = "FFmpeg"
        pumpSoftware(software)
    }

    private fun fail() {
        failed = true
        while (queued.isNotEmpty()) discard(queued.removeFirst().token)
        audio.close()
        report("5 21")
    }

    private fun play(token: Int, epoch: Int, concealed: Int, pcm: ByteArray) {
        if (closed.get() || epoch != session.get() || muted) return
        repeat(concealed / PcmClock.SAMPLES) {
            audio.pcm(silence)
            silenceFrames++
        }
        decoded++
        timing?.tag(pcm, token)
        audio.pcm(pcm)
    }

    /** Raw units stay in the same generation-bound Rust registry. Decoding
     * runs on the AAC thread and never waits for the video or UI threads. */
    private fun pumpSoftware(decode: (Int, ByteArray) -> Int) {
        while (queued.isNotEmpty() && !closed.get()) {
            val packet = queued.removeFirst()
            if (packet.epoch != session.get()) {
                discard(packet.token)
                continue
            }
            count.decrementAndGet()
            val pcm = ByteArray(PcmClock.HEADER + PcmClock.BYTES)
            when (runCatching { decode(packet.token, pcm) }.getOrDefault(-2)) {
                PcmClock.SAMPLES -> play(packet.token, packet.epoch, packet.concealed, pcm)
                0 -> return close() // retired token or generation
                -1 -> {
                    dropped++
                    report("5 22")
                }
                else -> return fail()
            }
        }
    }

    private fun releaseDecoder(retry: Boolean = false) {
        val previous = codec
        codec = null
        watchBacklog()
        input.clear()
        // Keep each original token until the decoder returns its PCM. If
        // an OEM codec disappears mid-session the replacement must receive
        // unconfirmed packets first, in their original order, exactly once.
        if (retry) {
            while (waiting.isNotEmpty()) queued.addFirst(waiting.removeLast())
        } else {
            while (waiting.isNotEmpty()) discard(waiting.removeFirst().token)
        }
        runCatching { previous?.release() }
    }

    /** Keep slow output or an unsupported decoder from pinning network packets. */
    fun submit(token: Int, concealed: Int, size: Int) {
        val epoch = session.get()
        if (failed || closed.get() || muted) {
            fetch(token, null, 0)
            return
        }
        if (count.incrementAndGet() > 64 || !worker.post {
                if (closed.get() || failed || session.get() != epoch) discard(token)
                else {
                    queued.addLast(UnitIn(token, size, concealed, epoch))
                    guard(1) { pump() }
                    watchBacklog()
                }
            }) discard(token)
    }

    private fun discard(token: Int) {
        count.decrementAndGet()
        fetch(token, null, 0)
        dropped++
    }

    private inline fun guard(stage: Int, block: () -> Unit) {
        if (closed.get() || failed) return
        try { block() } catch (_: Exception) {
            lastCodecFailure = stage
            val name = runCatching { codec?.name }.getOrNull()
            if (stage in 1..2 && name != null && retried.add(name)) {
                candidates.addFirst(name)
            }
            restarts++
            releaseDecoder(retry = true)
            start()
        }
    }

    private fun pump() {
        val current = codec
        if (current == null) {
            if (software != null) pumpSoftware(software)
            return
        }
        while (input.isNotEmpty() && queued.isNotEmpty()) {
            val packet = queued.first()
            if (packet.epoch != session.get()) {
                discard(queued.removeFirst().token)
                continue
            }
            val index = input.removeFirst()
            val bytes = checkNotNull(current.getInputBuffer(index)).apply { clear() }
            check(bytes.isDirect && !bytes.isReadOnly && bytes.remaining() >= packet.size)
            // Acknowledge prior output with the next direct input fill. No
            // extra JNI call and no second copy of the compressed payload.
            val copied = fetch(packet.token, bytes, completed)
            if (copied == 0) return close()
            check(copied == packet.size && waiting.size < 64)
            // Decoder timestamps describe the contiguous compressed input.
            // PCM output owns the loss interval. A second gap here can
            // trigger the platform's own concealment and unpair access units.
            current.queueInputBuffer(index,0,packet.size,ticks++ * 10_000L,0)
            waiting.addLast(queued.removeFirst())
        }
    }

    override fun onInputBufferAvailable(codec: MediaCodec, index: Int) {
        if (codec !== this.codec) return
        guard(2) {
            input.addLast(index)
            pump()
        }
    }

    override fun onOutputFormatChanged(codec: MediaCodec, format: MediaFormat) {
        if (codec !== this.codec) return
        guard(3) {
            check(format.getInteger(MediaFormat.KEY_SAMPLE_RATE) == 48_000)
            check(format.getInteger(MediaFormat.KEY_CHANNEL_COUNT) == 2)
            check(format.getInteger(MediaFormat.KEY_PCM_ENCODING, AudioFormat.ENCODING_PCM_16BIT) ==
                AudioFormat.ENCODING_PCM_16BIT)
        }
    }

    override fun onOutputBufferAvailable(codec: MediaCodec, index: Int, info: MediaCodec.BufferInfo) {
        if (codec !== this.codec) return
        guard(4) {
            try {
                if (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0 || info.size <= 0) return@guard
                val bytes = checkNotNull(codec.getOutputBuffer(index))
                bytes.position(info.offset)
                bytes.limit(info.offset + info.size)
                require(info.size % PcmClock.BYTES == 0)
                while (bytes.hasRemaining()) {
                    val source = waiting.removeFirst()
                    completed = source.token
                    count.decrementAndGet()
                    if (source.epoch == session.get() && !muted) {
                        val pcm = ByteArray(PcmClock.HEADER + PcmClock.BYTES)
                        bytes.get(pcm, PcmClock.HEADER, PcmClock.BYTES)
                        play(source.token, source.epoch, source.concealed, pcm)
                    } else bytes.position(bytes.position()+PcmClock.BYTES)
                }
            } finally {
                codec.releaseOutputBuffer(index, false)
                watchBacklog()
            }
        }
    }

    override fun onError(codec: MediaCodec, error: MediaCodec.CodecException) {
        if (codec === this.codec) guard(5) { throw error }
    }

    fun mute(value: Boolean) {
        if (muted == value || closed.get()) return
        muted = value
        session.incrementAndGet()
        audio.mute(value)
        worker.post { watchBacklog() }
    }

    override fun close() {
        if (!closed.compareAndSet(false, true)) return
        session.incrementAndGet()
        audio.close()
        worker.postAtFrontOfQueue {
            releaseDecoder()
            while (queued.isNotEmpty()) discard(queued.removeFirst().token)
            thread.quitSafely()
        }
    }

    companion object {
        @Volatile internal var forceSoftware = false
        @Volatile internal var testStartMs = PcmClock.BASE_MS
        private const val MIME = MediaFormat.MIMETYPE_AUDIO_AAC
    }
}
