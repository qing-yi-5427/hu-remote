package top.qyvega.hu

/** Event 18 is a redial decision from ard-core. It never grants access. */
internal enum class HpEnd(private val code: Long) {
    STARTUP(1), RETRY_HP(2), RETRY_STANDARD(3), TIMED_OUT(4), REJECTED(5), HEVC(6), MEDIA(7), DECODER(8);

    val hpConnected get() = this == RETRY_HP || this == RETRY_STANDARD

    companion object {
        fun fromWire(value: Long) = entries.firstOrNull { it.code == value } ?: REJECTED
    }
}
