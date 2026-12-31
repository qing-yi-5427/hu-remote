package top.qyvega.hu

/** The Activity owns elapsedRealtime and the pending action. Rust chooses
 * the next delay only after Viewer has classified an eligible disconnect. */
internal class ReconnectPolicy(private val virtual: Boolean) {
    private var attempts = 0
    private var disconnected = 0L

    fun next(
        now: Long, readyAt: Long, dialFailed: Boolean, startupTimeout: Boolean, hpConnected: Boolean,
    ): Long? {
        // A lost authenticated desktop may still be waiting for its first
        // picture. A failed initial dial must never use this allowance.
        val first = startupTimeout || (!dialFailed && readyAt == 0L && !hpConnected)
        val plan = SessionNative.reconnectPlan(virtual, dialFailed, first, attempts,
            if (attempts == 0) -1 else now - disconnected,
            if (readyAt == 0L) -1 else now - readyAt) ?: return null
        attempts = plan[0]
        disconnected = now
        return plan[1].toLong()
    }
}
