package top.qyvega.hu.media

/** Optional direct-layer QA timing. The audio side is owned by the
 * AudioTrack worker, the video callback by the main looper. A sample is
 * never inferred from decoder completion or from a queued audio write. */
internal class OutputTiming(panelVote: Boolean = false, private val deliver: (Int, Int, Long) -> Unit) {
    val rates = DirectRates(panelVote)
    @Volatile var enabled = false
    private val starts = LongArray(64)
    private val tokens = IntArray(starts.size)
    private val decodedUs = LongArray(starts.size)
    private val acceptedUs = LongArray(starts.size)
    val intervals = AudioIntervals()
    val track = TrackTiming()
    private var next = 0
    private var lastTimestamp = 0
    private var lastHead = 0
    private var lastVideoNs = 0L

    // This private header is never passed to AudioTrack. Silence and
    // time-stretched output have no originating access unit.
    fun tag(pcm: ByteArray, token: Int, nowNs: Long = System.nanoTime()) {
        if (!enabled || token >= 0) return
        // The low word of monotonic microseconds crosses the existing
        // message boundary in bytes 4..7, never in PCM. A queued packet
        // lives far less than one 71 minute wrap.
        val micros = (nowNs / 1000).toInt()
        for (i in 0..3) {
            pcm[i] = (token ushr (i * 8)).toByte()
            pcm[i + 4] = (micros ushr (i * 8)).toByte()
        }
    }

    fun accepted(pcm: ByteArray, bytes: Int, start: Long, nowNs: Long = System.nanoTime()) {
        if (!enabled || bytes != PcmClock.BYTES || start < 0) return
        var token = 0
        for (i in 0..3) token = token or ((pcm[i].toInt() and 255) shl (i * 8))
        if (token >= 0) return
        val at = nowNs / 1000
        var low = 0
        for (i in 0..3) low = low or ((pcm[i + 4].toInt() and 255) shl (i * 8))
        val elapsed = at.toInt() - low
        acceptedUs[next] = at
        decodedUs[next] = if (elapsed in 0..1_000_000) at - elapsed else -1
        starts[next] = start
        tokens[next] = token
        next = (next + 1) % starts.size
    }

    /** Back-project at most one original 10 ms packet. The playback head
     * is a separate estimate and never counts as an AudioTimestamp. */
    fun audio(rawHead: Long, atNs: Long, accepted: Long, nowNs: Long, estimate: Boolean) {
        if (!enabled || atNs <= 0 || nowNs - atNs !in 0..500_000_000L) return
        val buffered = (accepted - rawHead) and 0xffff_ffffL
        val head = accepted - buffered
        if (head <= 0 || buffered > 48_000L) return
        for (offset in tokens.indices) {
            val index = (next + tokens.size - 1 - offset) % tokens.size
            val token = tokens[index]
            if (token == 0) break
            val frames = head - starts[index]
            if (frames !in 1L..PcmClock.SAMPLES.toLong()) continue
            // Progress is strictly descending for audio tokens.
            if (token >= (if (estimate) lastHead else lastTimestamp)) return
            val firstNs = atNs - (frames * 1_000_000_000L + 24_000L) / 48_000L
            if (firstNs <= 0L) return
            if (estimate) lastHead = token else {
                lastTimestamp = token
                intervals.observe(decodedUs[index], acceptedUs[index], firstNs / 1000)
            }
            deliver(if (estimate) 17 else 16, token, firstNs)
            return
        }
    }

    fun reset() {
        if (!enabled) return
        intervals.reset()
        track.reset()
        tokens.fill(0)
        next = 0
        lastTimestamp = 0
        lastHead = 0
        deliver(18, 0, 0)
    }

    fun video(ptsUs: Long, atNs: Long, nowNs: Long) {
        if (!enabled || ptsUs <= 0 || ptsUs % 1000L != 0L) return
        val token = ptsUs / 1000L
        if (token > Int.MAX_VALUE || atNs == ptsUs * 1000L) return
        if (atNs <= 0L || nowNs - atNs !in 0..500_000_000L ||
            atNs - lastVideoNs < 40_000_000L) return
        lastVideoNs = atNs
        deliver(16, token.toInt(), atNs)
    }
}

/**
 * Debug-only time from a decoded PCM block to the completed AudioTrack
 * write, then to the first frame's timestamp. Partial writes may straddle
 * playback. Count those as unmeasurable instead of clamping them to zero.
 * The producer never sorts, allocates, or calls UI code while holding the lock.
 */
internal class AudioIntervals {
    private val queue = IntArray(600)
    private val device = IntArray(queue.size)
    private var next = 0
    private var count = 0
    private var excluded = 0

    @Synchronized
    fun observe(decodedUs: Long, acceptedUs: Long, firstUs: Long) {
        if (decodedUs < 0 || acceptedUs - decodedUs !in 0L..1_000_000L ||
            firstUs - acceptedUs !in 0L..1_000_000L) {
            excluded++
            return
        }
        queue[next] = (acceptedUs - decodedUs).toInt()
        device[next] = (firstUs - acceptedUs).toInt()
        next = (next + 1) % queue.size
        count++
    }

    @Synchronized
    fun reset() {
        next = 0
        count = 0
        excluded = 0
    }

    data class Report(
        val samples: Int, val excluded: Int, val queueUs: IntArray, val deviceUs: IntArray, val totalUs: IntArray,
    )

    fun report(): Report {
        val stats: Report
        synchronized(this) {
            val size = minOf(queue.size, count)
            stats = Report(count, excluded, queue.copyOf(size), device.copyOf(size), IntArray(size))
        }
        for (i in stats.totalUs.indices) stats.totalUs[i] = stats.queueUs[i] + stats.deviceUs[i]
        return stats.copy(queueUs = percentiles(stats.queueUs), deviceUs = percentiles(stats.deviceUs),
            totalUs = percentiles(stats.totalUs))
    }
}

private fun percentiles(values: IntArray): IntArray {
    if (values.isEmpty()) return values
    values.sort()
    return intArrayOf(50, 95, 99).also { result ->
        for (i in result.indices) result[i] = values[(values.size * result[i] - 1) / 100]
    }
}

/**
 * Debug direct-layer diagnostics only. Project AudioTimestamp to the
 * position just returned by playbackHeadPosition on the same worker.
 * Positive means the timestamp places that frame later than the head did.
 * This is a signed estimate of the disagreement between two Android APIs.
 * It never substitutes for a timestamp or changes playback.
 */
internal class TrackTiming {
    data class Settings(val rate: Int, val mode: Int, val capacity: Int, val buffer: Int, val threshold: Int?)
    data class Report(
        val settings: Settings?, val reads: Int, val changes: Int, val unavailable: Int,
        val samples: Int, val skipped: Int, val repeated: Int, val deltaUs: IntArray,
    )

    private val offsets = IntArray(600)
    private var next = 0
    private var samples = 0
    private var skipped = 0
    private var repeated = 0
    private var lastFrame = 0L
    private var lastNs = 0L
    private var settings: Settings? = null
    private var reads = 0
    private var changes = 0
    private var unavailable = 0

    @Synchronized
    fun configured(current: Settings?) {
        if (current == null) {
            unavailable++
            return
        }
        if (settings != null && settings != current) changes++
        settings = current
        reads++
    }

    @Synchronized
    fun observe(head: Long, headNs: Long, timestamp: Long, timestampNs: Long, accepted: Long, nowNs: Long) {
        val headQueue = (accepted - head) and 0xffff_ffffL
        val timestampQueue = (accepted - timestamp) and 0xffff_ffffL
        val frame = accepted - timestampQueue
        if (headNs <= 0 || timestampNs <= 0 || accepted <= 0 ||
            nowNs - headNs !in 0L..500_000_000L || nowNs - timestampNs !in 0L..500_000_000L ||
            headQueue > 48_000 || timestampQueue > 48_000 || accepted <= headQueue ||
            frame <= 0 || frame < lastFrame || timestampNs < lastNs) {
            skipped++
            return
        }
        if (frame == lastFrame || timestampNs == lastNs) {
            repeated++
            return
        }
        lastFrame = frame
        lastNs = timestampNs
        val elapsed = (timestampQueue - headQueue) * 1_000_000_000L / 48_000L
        offsets[next] = ((timestampNs - headNs + elapsed) / 1000).toInt()
        next = (next + 1) % offsets.size
        samples++
    }

    @Synchronized
    fun reset() {
        settings = null
        reads = 0
        changes = 0
        unavailable = 0
        lastFrame = 0
        lastNs = 0
        samples = 0
        next = 0
        skipped = 0
        repeated = 0
    }

    fun report(): Report {
        val snapshot = synchronized(this) {
            Report(settings, reads, changes, unavailable, samples, skipped, repeated,
                offsets.copyOf(minOf(samples, offsets.size)))
        }
        return snapshot.copy(deltaUs = percentiles(snapshot.deltaUs))
    }
}
