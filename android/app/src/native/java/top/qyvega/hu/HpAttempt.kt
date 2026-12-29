package top.qyvega.hu

/** One HP dial. Observe on the session thread so a delayed UI callback cannot
 * turn an early disconnect into 60 seconds of streaming. All decisions are
 * about the next dial. Only the core can open the framebuffer or input gate. */
internal class HpAttempt(
    private val explicitHevc: Boolean,
    private val allowStandardFallback: Boolean = true,
) {
    enum class End {
        NETWORK, STARTUP, STANDARD_ACTIVE, RETRY_STANDARD, RETRY_HP, REJECTED, HEVC, DECODER, MEDIA;
        val standard get() = this == STANDARD_ACTIVE || this == RETRY_STANDARD
        val hpConnected get() = standard || this == RETRY_HP
    }

    private var streamingAt = -1L
    var end = End.NETWORK
        private set

    fun streaming(now: Long) { streamingAt = now }

    /** Match hp_end in native/mod.rs. The flags describe a finished route.
     * Never use these flags to enable input, clipboard access or rendering. */
    fun disconnected(flags: Long, now: Long) {
        val reason = flags.toInt() and 7
        val granted = flags and 8L != 0L
        val confirmed = flags and 16L != 0L
        end = when {
            reason == STARTUP_TIMEOUT && streamingAt == -1L -> End.STARTUP
            reason == NO_VIRTUAL || reason == STARTUP_TIMEOUT -> End.REJECTED
            explicitHevc && reason == TRANSPORT && confirmed && streamingAt >= 0L -> End.NETWORK
            explicitHevc -> if (reason == DECODER) End.DECODER else End.HEVC
            reason == TRANSPORT && !granted && confirmed -> End.NETWORK
            !granted -> if (reason == DECODER) End.DECODER else End.REJECTED
            !allowStandardFallback && reason == DECODER -> End.DECODER
            !allowStandardFallback && (reason == FAILED || reason == IN_PLACE) -> End.MEDIA
            reason == IN_PLACE -> End.STANDARD_ACTIVE
            reason == FAILED || reason == DECODER -> End.RETRY_STANDARD
            reason != TRANSPORT -> End.REJECTED
            streamingAt < 0 || now - streamingAt < 60_000L ->
                if (allowStandardFallback) End.RETRY_STANDARD else End.RETRY_HP
            else -> End.NETWORK
        }
    }

    private companion object {
        const val TRANSPORT = 0
        const val STARTUP_TIMEOUT = 1
        const val IN_PLACE = 2
        const val FAILED = 3
        const val NO_VIRTUAL = 4
        const val DECODER = 5
    }
}
