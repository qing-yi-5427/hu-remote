package top.qyvega.hu.media

/** WebMessages and focus notifications run on the main thread. The audio
 * worker only reads current, including between two non-blocking writes. */
internal class PcmEpoch {
    @Volatile var current = 0
        private set
    var focusId = 0
        private set

    fun invalidate(abandonFocus: Boolean = false) {
        if (abandonFocus) focusId++
        current++
    }

    fun acceptFocus(id: Int, lost: Boolean): Boolean {
        if (id != focusId) return false
        // A later gain must not revive a packet interrupted by this loss.
        if (lost) invalidate()
        return true
    }
}

/** Drain one interleaved PCM16 block on the audio worker. The clock can reuse
 * the block as soon as this returns, so retries must not escape to another task. */
internal object PcmWriter {
    inline fun drain(
        bytes: Int,
        cancelled: () -> Boolean,
        now: () -> Long,
        waitMs: (Long) -> Unit,
        recover: (error: Int) -> Boolean,
        accept: (frames: Int, short: Boolean) -> Unit,
        write: (offset: Int, size: Int) -> Int,
    ) {
        require(bytes > 0 && bytes % 4 == 0)
        var sent = 0
        var stalledAt = -1L
        var recovered = false
        while (sent < bytes && !cancelled()) {
            val remaining = bytes - sent
            val n = write(sent, remaining)
            if (cancelled()) return
            if (n < 0) {
                // An old track can die after accepting a prefix. Never replay it.
                check(!recovered && recover(n)) { "AudioTrack write failed ($n)" }
                recovered = true
                continue
            }
            check(n <= remaining && n % 4 == 0)
            accept(n / 4, n < remaining)
            if (n > 0) {
                sent += n
                stalledAt = -1L
            } else if (!cancelled()) {
                val time = now()
                if (stalledAt < 0) stalledAt = time
                check(time - stalledAt < 1500) { "AudioTrack made no progress" }
                // 48 stereo frames per ms. Keep the tail and cancellation wait short.
                waitMs((remaining / 192L).coerceIn(1L, 5L))
            }
        }
    }
}
