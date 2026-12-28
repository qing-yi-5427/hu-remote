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
import java.io.Closeable
import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

/** AAC-ELD, raw 48 kHz stereo access units. A new transport generation always
 * owns a fresh codec and output reserve, never the previous session's PCM. */
internal class AacPlayback(
    context: Context,
    private val fetch: (Int, ByteBuffer?) -> Int,
    private val report: (String) -> Unit,
    interrupted: () -> Unit,
) : MediaCodec.Callback(), Closeable {
    private class UnitIn(val token: Int, val size: Int, val concealed: Int, val epoch: Int)
    private class UnitOut(val concealed: Int, val epoch: Int)
    private val session = AtomicInteger()
    private val closed = AtomicBoolean()
    private val count = AtomicInteger()
    private val thread = HandlerThread("Hu AAC", Process.THREAD_PRIORITY_AUDIO).apply { start() }
    private val worker = Handler(thread.looper)
    private val input = ArrayDeque<Int>()
    private val queued = ArrayDeque<UnitIn>()
    private val waiting = ArrayDeque<UnitOut>()
    private val audio = RemoteAudio(context.applicationContext, report, interrupted)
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
    @Volatile var hardware = false
        private set

    init {
        worker.post {
            if (!closed.get()) {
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
                return
            } catch (_: Exception) {
                releaseDecoder()
            }
        }
        if (!closed.get()) {
            failed = true
            while (queued.isNotEmpty()) discard(queued.removeFirst().token)
            audio.close()
            report("5 21")
        }
    }

    private fun releaseDecoder() {
        val previous = codec
        codec = null
        input.clear()
        dropped += waiting.size
        waiting.clear()
        runCatching { previous?.release() }
    }

    /** Keep slow output or an unsupported decoder from pinning network packets. */
    fun submit(token: Int, concealed: Int, size: Int) {
        val epoch = session.get()
        if (failed || closed.get() || muted) {
            fetch(token, null)
            return
        }
        if (count.incrementAndGet() > 64 || !worker.post {
                if (closed.get() || failed || session.get() != epoch) discard(token)
                else {
                    queued.addLast(UnitIn(token, size, concealed, epoch))
                    guard { pump() }
                }
            }) discard(token)
    }

    private fun discard(token: Int) {
        count.decrementAndGet()
        fetch(token, null)
        dropped++
    }

    private inline fun guard(block: () -> Unit) {
        if (closed.get() || failed) return
        try { block() } catch (_: Exception) {
            releaseDecoder()
            audio.flush()
            start()
        }
    }

    private fun pump() {
        val current = codec ?: return
        while (input.isNotEmpty() && queued.isNotEmpty()) {
            val packet = queued.removeFirst()
            if (packet.epoch != session.get()) {
                discard(packet.token)
                continue
            }
            val index = input.removeFirst()
            count.decrementAndGet()
            val bytes = checkNotNull(current.getInputBuffer(index))
            bytes.clear()
            if (!bytes.isDirect || bytes.isReadOnly || bytes.remaining() < packet.size) {
                fetch(packet.token, null)
                error("Unusable AAC input buffer")
            }
            val copied = fetch(packet.token, bytes)
            if (copied == 0) return close()
            check(copied == packet.size)
            check(waiting.size < 64)
            waiting.addLast(UnitOut(packet.concealed, packet.epoch))
            ticks += packet.concealed / PcmClock.SAMPLES
            current.queueInputBuffer(index,0,packet.size,ticks++ * 10_000L,0)
        }
    }

    override fun onInputBufferAvailable(codec: MediaCodec, index: Int) {
        if (codec !== this.codec) return
        guard {
            input.addLast(index)
            pump()
        }
    }

    override fun onOutputFormatChanged(codec: MediaCodec, format: MediaFormat) {
        if (codec !== this.codec) return
        guard {
            check(format.getInteger(MediaFormat.KEY_SAMPLE_RATE) == 48_000)
            check(format.getInteger(MediaFormat.KEY_CHANNEL_COUNT) == 2)
            check(format.getInteger(MediaFormat.KEY_PCM_ENCODING, AudioFormat.ENCODING_PCM_16BIT) ==
                AudioFormat.ENCODING_PCM_16BIT)
        }
    }

    override fun onOutputBufferAvailable(codec: MediaCodec, index: Int, info: MediaCodec.BufferInfo) {
        if (codec !== this.codec) return
        guard {
            try {
                if (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0 || info.size <= 0) return@guard
                val bytes = checkNotNull(codec.getOutputBuffer(index))
                bytes.position(info.offset)
                bytes.limit(info.offset + info.size)
                require(info.size % PcmClock.BYTES == 0)
                while (bytes.hasRemaining()) {
                    val source = waiting.removeFirst()
                    if (source.epoch == session.get() && !muted) {
                        repeat(source.concealed / PcmClock.SAMPLES) {
                            audio.pcm(silence)
                            silenceFrames++
                        }
                        val pcm = ByteArray(PcmClock.HEADER + PcmClock.BYTES)
                        bytes.get(pcm, PcmClock.HEADER, PcmClock.BYTES)
                        decoded++
                        audio.pcm(pcm)
                    } else bytes.position(bytes.position()+PcmClock.BYTES)
                }
            } finally {
                codec.releaseOutputBuffer(index, false)
            }
        }
    }

    override fun onError(codec: MediaCodec, error: MediaCodec.CodecException) {
        if (codec === this.codec) guard { throw error }
    }

    fun mute(value: Boolean) {
        if (muted == value || closed.get()) return
        muted = value
        session.incrementAndGet()
        audio.mute(value)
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
        private const val MIME = MediaFormat.MIMETYPE_AUDIO_AAC
    }
}
