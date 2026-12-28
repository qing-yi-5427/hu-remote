package top.qyvega.hu.media

/** Optional direct-layer QA timing. The audio side is owned by the
 * AudioTrack worker, the video callback by the main looper. A sample is
 * never inferred from decoder completion or from a queued audio write. */
internal class OutputTiming(private val deliver: (Int, Int, Long) -> Unit) {
    @Volatile var enabled = false
    private val starts = LongArray(64)
    private val tokens = IntArray(starts.size)
    private var next = 0
    private var lastTimestamp = 0
    private var lastHead = 0
    private var lastVideoNs = 0L

    // This private header is never passed to AudioTrack. Silence and
    // time-stretched output have no originating access unit.
    fun tag(pcm: ByteArray, token: Int) {
        if (!enabled || token >= 0) return
        for (i in 0..3) pcm[i] = (token ushr (i * 8)).toByte()
    }

    fun accepted(pcm: ByteArray, bytes: Int, start: Long) {
        if (!enabled || bytes != PcmClock.BYTES || start < 0) return
        var token = 0
        for (i in 0..3) token = token or ((pcm[i].toInt() and 255) shl (i * 8))
        if (token >= 0) return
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
            if (estimate) lastHead = token else lastTimestamp = token
            deliver(if (estimate) 17 else 16, token, firstNs)
            return
        }
    }

    fun reset() {
        if (!enabled) return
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
