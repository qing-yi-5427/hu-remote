package top.qyvega.hu

/** Mirror reconnect-delay.js and the launcher's retry budget. A failed TCP
 * redial can spend an existing budget but cannot create one. */
internal class ReconnectPolicy(private val virtual: Boolean) {
    private var attempts = 0
    private var disconnected = 0L

    fun next(
        now: Long, readyAt: Long, dialFailed: Boolean, startupTimeout: Boolean, hpConnected: Boolean = false,
    ): Long? {
        if (dialFailed && attempts == 0) return null
        if (startupTimeout && (attempts > 0 || readyAt > 0L)) return null
        if (!dialFailed && readyAt == 0L && !startupTimeout && !hpConnected) return null
        if (!dialFailed && attempts > 0 && now - disconnected < 2000L) return null
        disconnected = now
        attempts = if (readyAt > 0 && now - readyAt >= 60_000L) 1 else attempts + 1
        if (attempts > 10) return null
        val wait = when (attempts) {
            1 -> 500L
            2 -> 1000L
            3 -> 2000L
            4 -> 5000L
            else -> 10_000L
        }
        return if (virtual) maxOf(6000L,wait) else wait
    }
}
