package top.qyvega.hu.media

import java.util.ArrayDeque
import kotlin.math.abs

/**
 * 48 kHz interleaved stereo PCM16, 480 sample frames per input packet.
 * All state belongs to the audio thread. The common path returns the exact
 * original array. No device playback-rate or floating point support is needed.
 */
internal class PcmClock(val baseMs: Int = BASE_MS) {
    init { require(baseMs in 40..BASE_MS && baseMs % 20 == 0) }
    private val warm = ArrayDeque<ByteArray>()
    private var firstAt = 0L
    var started = false
        private set
    var trimmed = 0L
        private set
    var shortened = 0L
        private set
    var lengthened = 0L
        private set
    var targetMs = baseMs
        private set
    val correcting get() = direction != 0
    var bytes = BYTES
        private set
    val buffered get() = warm.size
    private var late = 0
    private var low = 0
    private var debt = 0
    private var direction = 0
    private val step get() = if (direction < 0) 10 else 14
    private var lastArrival = -1L
    private var protectedUntil = 0L
    private var prior: ByteArray? = null
    private val stitch by lazy(LazyThreadSafetyMode.NONE) { Stitch() }

    // The first focus request and WebView initialization can queue many
    // packets before the audio thread runs. Keep only a device-sized window
    // until play starts. A brief quiet interval closes an initial burst.
    fun buffer(packet: ByteArray, startFrames: Int, now: Long): Long {
        if (warm.isEmpty()) firstAt = now
        val count = ((startFrames + SAMPLES - 1) / SAMPLES).coerceIn(1, 10)
        warm.addLast(packet)
        // An earlier test start may lower the threshold, never the amount
        // retained across an initial focus request or a burst of decoder output.
        val keep = if (baseMs == BASE_MS) count else BASE_MS / 10
        while (warm.size > keep) {
            warm.removeFirst()
            trimmed += SAMPLES
        }
        if (warm.size < count) return -1L
        return (firstAt + (count - 1) * 10L - now).coerceIn(0L, 7L)
    }

    fun take(): ByteArray {
        started = true
        return warm.removeFirst()
    }

    // Timestamp at the WebMessage boundary. Timestamps taken after the
    // blocking write would hide both incoming bursts and gaps.
    fun arrived(now: Long) {
        val gap = if (lastArrival < 0) 0 else now - lastArrival
        lastArrival = now
        if (gap > 70) {
            // Allow the next similar gap plus 30 ms for mixing and dispatch.
            val guard = ((gap.coerceAtMost(GAP_LIMIT_MS - 30L) + 39) / 10).toInt() * 10
            if (guard >= targetMs) {
                targetMs = guard
                protectedUntil = maxOf(protectedUntil, now + 20000)
            }
        }
        if (targetMs > baseMs && now >= protectedUntil) {
            targetMs -= 10
            protectedUntil = now + 10000
        }
    }

    fun underrun(now: Long) {
        targetMs = (targetMs + 20).coerceAtMost(MAX_MS)
        protectedUntil = now + 60000
        resetCorrection()
    }

    // Always leave a jitter reserve. Shorten only a persistent surplus,
    // and refill persistent deficits at ~2% without changing device speed.
    // Brief variations in flight or in the reported playback head pass through.
    fun adjust(packet: ByteArray, pending: Int, deviceMs: Int): ByteArray? {
        bytes = BYTES
        val previous = prior
        if (previous != null) {
            prior = null
            val cut = stitch.join(previous, packet, direction < 0)
            debt += step - abs(cut)
            if (cut > 0) shortened += cut else lengthened -= cut
            bytes = (2 * SAMPLES - cut) * 4
            return stitch.output
        }
        val excess = deviceMs + pending * 10 - targetMs
        if (direction > 0 && (excess <= 10 || pending <= 1)) resetCorrection()
        if (direction < 0 && excess >= -5) resetCorrection()
        if (!correcting) {
            late = if (pending >= 2 && excess >= 20) late + 1 else 0
            low = if (excess <= -15) low + 1 else 0
            direction = when {
                late >= 125 -> 1
                low >= 30 -> -1
                else -> return packet
            }
        }
        // Holding one block to form a pair needs at least one packet of
        // headroom. Don't increase the risk of an underrun near empty.
        if (pending == 0 && deviceMs < 35) return packet
        debt += step
        if (debt < 240) return packet
        prior = packet
        return null
    }

    private fun resetCorrection() {
        late = 0
        low = 0
        debt = 0
        direction = 0
    }

    fun reset() {
        warm.clear()
        started = false
        prior = null
        targetMs = baseMs
        lastArrival = -1L
        protectedUntil = 0L
        resetCorrection()
    }

    // Waveform-similarity overlap-add on a 20 ms block. Choose one lag for
    // both channels by minimizing normalized difference across the 5 ms
    // overlap. A small distance penalty favors a 5 ms cut on ties.
    private class Stitch {
        private val pcm = ShortArray(4 * SAMPLES)
        val output = ByteArray(HEADER + 3 * BYTES)
        private val overlap = SAMPLES / 2

        private fun unpack(packet: ByteArray, start: Int) {
            for (i in 0 until 2 * SAMPLES) {
                val p = HEADER + 2 * i
                pcm[start + i] = ((packet[p].toInt() and 255) or (packet[p + 1].toInt() shl 8)).toShort()
            }
        }

        // The energy of each window is a range sum. Reuse it for all
        // candidate lags so the inner loop only computes a dot product.
        private val energy = LongArray(2 * SAMPLES + 1)

        private fun bestLag(): Int {
            for (i in 0 until 2 * SAMPLES) {
                val left = pcm[2 * i].toLong()
                val right = pcm[2 * i + 1].toLong()
                energy[i + 1] = energy[i] + left * left + right * right
            }
            var best = Long.MAX_VALUE
            var cut = overlap
            for (lag in 96..SAMPLES) {
                val start = (2 * SAMPLES - overlap - lag) / 2
                val end = start + overlap
                val power = energy[end] - energy[start] + energy[end + lag] - energy[start + lag]
                var correlation = 0L
                for (i in (2 * start) until (2 * end)) {
                    correlation += pcm[i].toLong() * pcm[i + 2 * lag]
                }
                val difference = power - 2 * correlation
                val score = difference * 65536 / (power + 1) + abs(lag - overlap)
                if (score < best) {
                    best = score
                    cut = lag
                }
            }
            return cut
        }

        // Remove actual silence before considering a crossfade. A brief
        // notification click surrounded by zeros must not fall between the
        // two matching windows. Both channels must be silent together.
        private fun silentGap(): Int {
            var run = 0
            for (i in 0 until 2 * SAMPLES) {
                run = if (pcm[2 * i].toInt() == 0 && pcm[2 * i + 1].toInt() == 0) run + 1 else 0
                if (run == overlap) return i + 1 - run
            }
            return -1
        }

        fun join(first: ByteArray, second: ByteArray, extend: Boolean): Int {
            unpack(first, 0)
            unpack(second, 2 * SAMPLES)
            val gap = silentGap()
            // Reversing the same two matching windows adds time. During
            // silence repeat only zero samples, never an adjacent transient.
            val lag = if (gap >= 0) overlap else bestLag()
            val cut = if (extend) -lag else lag
            val boundary = if (extend) gap + overlap else gap
            val start = (2 * SAMPLES - overlap - cut) / 2
            for (i in 0 until 2 * SAMPLES - cut) {
                val mix = when {
                    gap < 0 -> (i - start).coerceIn(0, overlap)
                    i < boundary -> 0
                    else -> overlap
                }
                for (ch in 0..1) {
                    val sample = when (mix) {
                        0 -> pcm[2 * i + ch].toInt()
                        overlap -> pcm[2 * (i + cut) + ch].toInt()
                        else -> {
                            val x = pcm[2 * i + ch].toInt()
                            val y = pcm[2 * (i + cut) + ch].toInt()
                            (x * (overlap - mix) + y * mix) / overlap
                        }
                    }
                    val p = HEADER + 4 * i + 2 * ch
                    output[p] = sample.toByte()
                    output[p + 1] = (sample shr 8).toByte()
                }
            }
            return cut
        }
    }

    companion object {
        const val BASE_MS = 100
        private const val GAP_LIMIT_MS = 120
        private const val MAX_MS = 130
        const val HEADER = 8
        const val SAMPLES = 480
        const val BYTES = SAMPLES * 4
    }
}
