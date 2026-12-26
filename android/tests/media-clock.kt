@file:JvmName("PcmClockChecks")

package top.qyvega.hu.media

import kotlin.math.PI
import kotlin.math.abs
import kotlin.math.roundToInt
import kotlin.math.sin

private const val S = PcmClock.SAMPLES
private const val HEADER = PcmClock.HEADER

private fun packet(sample: (Int, Int) -> Int = { _, _ -> 0 }): ByteArray {
    val data = ByteArray(HEADER + PcmClock.BYTES)
    for (i in 0 until S) for (ch in 0..1) {
        val x = sample(i, ch)
        val p = HEADER + 4 * i + 2 * ch
        data[p] = x.toByte()
        data[p + 1] = (x shr 8).toByte()
    }
    return data
}

private fun read(data: ByteArray, frame: Int, channel: Int): Int {
    val p = HEADER + 4 * frame + 2 * channel
    return (data[p].toInt() and 255) or (data[p + 1].toInt() shl 8)
}

private fun startup() {
    val clock = PcmClock()
    val burst = List(17) { packet() }
    burst.forEachIndexed { i, data ->
        check(clock.buffer(data, 10 * S, 0) == if (i < 9) -1L else 7L)
    }
    check(!clock.started && clock.buffered == 10 && clock.trimmed == 7L * S)
    repeat(10) { check(clock.take() === burst[7 + it]) }
    check(clock.started && clock.buffered == 0)
    clock.reset()
    repeat(8) { i ->
        check(clock.buffer(burst[i], 8 * S, i * 10L) == if (i < 7) -1L else 0L)
    }
    check(clock.trimmed == 7L * S)
    repeat(8) { check(clock.take() === burst[it]) }
    clock.reset()
    clock.buffer(burst[1], 6 * S, 0L)
    clock.reset()
    check(!clock.started && clock.buffered == 0)
    println("Startup burst 170 ms -> 100 ms, regular startup untouched")
}

private fun identity() {
    val clock = PcmClock()
    val input = packet { i, ch -> if (ch == 0) i else -i }
    repeat(10000) { i ->
        val pending = if (i % 150 < 124) 11 else i % 2
        check(clock.adjust(input, pending, 100) === input)
        check(clock.bytes == PcmClock.BYTES && !clock.correcting)
    }
    repeat(400) {
        if (clock.adjust(input, 11, 100) == null) {
            clock.reset()
            check(clock.adjust(input, 0, 100) === input && !clock.correcting)
            check(clock.shortened == 0L)
            return
        }
    }
    error("Persistent queue never entered catch-up")
}

private fun steady() {
    val clock = PcmClock()
    val data = packet()
    var extra = 0L
    var written = 0L
    val recovery = mutableListOf<Int>()
    var delayed = -1
    repeat(17000) { n ->
        if (n == 100 || n == 9000) {
            extra += 11L * S
            delayed = n
        }
        val pending = ((extra - clock.shortened + S - 1) / S).toInt().coerceAtLeast(0)
        if (clock.adjust(data, pending, 100) != null) written += clock.bytes / 4
        if (pending <= 1 && delayed >= 0) {
            recovery.add((n - delayed) * 10)
            delayed = -1
        }
    }
    check(recovery.size == 2 && recovery.all { it in 3500..5500 })
    check(extra - clock.shortened in 0L..S.toLong())
    check(!clock.correcting && written + clock.shortened == 17000L * S)
    println("170 s, two +110 ms stalls recovered after ${recovery} ms; remaining ${(extra-clock.shortened)/48.0} ms")
}

// Model a blocking AudioTrack at 48 frames/ms. Each injected delivery pause
// holds a group of 10 ms packets, then delivers the whole group in order.
// No missing packets are synthesized. A sample is always consumed at the
// nominal rate even when writes are briefly blocked by a full device.
private fun wireless(initialBurst: Boolean, outage: Boolean = false) {
    val clock = PcmClock()
    val data = packet()
    val waiting = java.util.ArrayDeque<Long>()
    val capacity = 48 * PcmClock.BASE_MS
    var filled = capacity
    var inflight = 0
    var deviceMs = PcmClock.BASE_MS
    var underruns = 0
    var reportedUnderruns = 0
    var writes = 0
    var held = 0
    val levels = mutableListOf<Int>()
    var targetPeak = 0
    for (ms in 1..170000) {
        if (filled in 1..47 || filled == 0 && inflight == 0 && waiting.isEmpty()) {
            if (filled >= 0) underruns++
            filled = -1
        } else if (filled >= 48) filled -= 48
        if (initialBurst && ms == 1250) repeat(7) { waiting.addLast(ms.toLong()) }
        if (ms % 10 == 0) {
            val gap = when (ms / 5000) {
                0 -> 0
                1 -> 7
                2 -> 8
                3 -> 9
                4, 5, 6 -> 10
                7, 8, 9, 10 -> 11
                11 -> if (outage) 14 else 0
                else -> 0
            }
            held++
            if (ms % 5000 >= gap * 10) {
                repeat(held) { waiting.addLast(ms.toLong()) }
                held = 0
            }
        }
        while (inflight > 0 || waiting.isNotEmpty()) {
            if (inflight == 0) {
                clock.arrived(waiting.removeFirst())
                targetPeak = maxOf(targetPeak, clock.targetMs)
                if (clock.adjust(data, waiting.size, deviceMs) == null) continue
                inflight = clock.bytes / 4
            }
            filled = maxOf(filled, 0)
            val write = minOf(inflight, capacity - filled)
            inflight -= write
            filled += write
            if (inflight != 0) break
            if (++writes % 5 == 0) {
                deviceMs = filled / 48
                if (reportedUnderruns != underruns) {
                    clock.underrun(ms.toLong())
                    targetPeak = maxOf(targetPeak, clock.targetMs)
                }
                reportedUnderruns = underruns
            }
        }
        if (ms > 10000) levels.add((filled + inflight) / 48 + waiting.size * 10)
    }
    levels.sort()
    val p50 = levels[levels.size / 2]
    val p95 = levels[levels.size * 95 / 100]
    println("Wireless 170 s, initial burst=$initialBurst, outage=$outage, underruns=$underruns, target peak=$targetPeak, queue p50/p95=$p50/$p95 ms")
    check(clock.targetMs == 100)
    if (outage) {
        check(underruns == 1 && targetPeak == 130 && p95 <= 155)
    } else {
        check(underruns == 0 && targetPeak == 120)
        check(p50 in 95..125 && p95 <= 135)
    }
    if (initialBurst) check(clock.shortened > 0) else check(clock.lengthened > 0)
}

private fun refill() {
    val clock = PcmClock()
    val input = packet()
    clock.underrun(0)
    check(clock.targetMs == 120)
    clock.underrun(1)
    check(clock.targetMs == 130)
    repeat(500) { i ->
        val total = 70 + (clock.lengthened - clock.shortened).toInt() / 48
        clock.arrived(10L * i + 10)
        clock.adjust(input, maxOf(0, (total - 100) / 10), minOf(100, total))
    }
    check(clock.shortened == 0L && clock.lengthened / 48 in 55L..70L)
    check(!clock.correcting)
    repeat(5600) { i -> clock.arrived(5010L + 10 * i) }
    check(clock.targetMs == 120)
    clock.reset()
    check(clock.targetMs == 100)
    check(clock.adjust(input, 0, 100) === input)
    println("Refilled 70 ms device depth by ${clock.lengthened / 48} ms after underruns")
}

private fun waveform(hz: Double, extend: Boolean) {
    val clock = PcmClock()
    val prev = IntArray(2)
    val peakDelta = IntArray(2)
    val crossing = IntArray(2)
    var written = 0
    val rates = doubleArrayOf(hz, hz * 1.5)
    fun tone(frame: Int, ch: Int) =
        (24000 * sin(2 * PI * rates[ch] * frame / 48000 + ch * .3)).roundToInt()
    repeat(1000) { n ->
        val pcm = packet { i, ch -> tone(n * S + i, ch) }
        val out = clock.adjust(pcm, if (extend || n == 999) 0 else 11, if (extend && n < 999) 70 else 100) ?: return@repeat
        for (i in 0 until clock.bytes / 4) {
            for (ch in 0..1) {
                val x = read(out, i, ch)
                if (hz == 375.0) check(abs(x - tone(written, ch)) <= 1)
                if (written > 0) {
                    peakDelta[ch] = maxOf(peakDelta[ch], abs(x - prev[ch]))
                    if (prev[ch] <= 0 && x > 0) crossing[ch]++
                }
                prev[ch] = x
            }
            written++
        }
    }
    check(written + clock.shortened - clock.lengthened == 1000L * S)
    if (extend) check(clock.lengthened in 9000..10300 && clock.shortened == 0L)
    else check(clock.shortened in 11500..13000 && clock.lengthened == 0L)
    val measured = crossing.map { it * 48000.0 / written }
    for (ch in 0..1) {
        check(abs(measured[ch] - rates[ch]) < .3)
        check(peakDelta[ch] < 1.03 * 24000 * 2 * PI * rates[ch] / 48000)
    }
    println("Extend=$extend stereo ${rates.toList()} Hz -> $measured Hz, peak step ${peakDelta.toList()}")
}

private fun transients(extend: Boolean) {
    val q = if (extend) 0 else 11
    val ms = if (extend) 70 else 100
    val empty = packet()
    val probe = PcmClock()
    val beforePair = (0..200).first { probe.adjust(empty, q, ms) == null }
    repeat(2 * S) { offset ->
        val clock = PcmClock()
        repeat(beforePair) { check(clock.adjust(empty, q, ms) === empty) }
        val pulse = packet { i, ch ->
            if (i != offset % S) 0 else if (ch == 0) -32768 else 32767
        }
        check(clock.adjust(if (offset < S) pulse else empty, q, ms) == null)
        val out = clock.adjust(if (offset >= S) pulse else empty, q, ms)!!
        check(clock.shortened + clock.lengthened == 240L)
        var found = 0
        for (i in 0 until clock.bytes / 4) {
            val left = read(out, i, 0)
            val right = read(out, i, 1)
            if (left != 0 || right != 0) {
                check(left == -32768 && right == 32767)
                found++
            }
        }
        check(found == 1)
    }
    println("Stereo full-scale impulse retained at all 960 positions")
}

private fun performance() {
    val clock = PcmClock()
    val noise = java.util.Random(7)
    val source = List(16) { packet { _, _ -> noise.nextInt(65536) - 32768 } }
    val ns = LongArray(1500)
    var blocks = 0
    var packets = 0
    while (blocks < ns.size + 500) {
        val input = source[packets++ % source.size]
        val time = System.nanoTime()
        val out = clock.adjust(input, 11, 100) ?: continue
        if (out === input) continue
        if (blocks >= 500) ns[blocks - 500] = System.nanoTime() - time
        blocks++
    }
    ns.sort()
    fun us(percent: Int) = ns[ns.size * percent / 100] / 1000.0
    val percent = ns.average() * blocks / (packets * 1e7) * 100.0
    println("Overlap-add desktop JVM p50/p95/p99 ${us(50)}/${us(95)}/${us(99)} us, estimated single-core load $percent%")
    check(us(95) < 10000)
}

fun main() {
    startup()
    identity()
    steady()
    wireless(false)
    wireless(true)
    wireless(false, outage = true)
    refill()
    for (extend in listOf(false, true)) {
        waveform(375.0, extend)
        waveform(443.0, extend)
        transients(extend)
    }
    performance()
}
