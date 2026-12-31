package top.qyvega.hu

import java.nio.charset.CharacterCodingException

/** One UI confirmation authorizes one direct send. It must never wait in
 * the ordinary input queue behind a deferred paste, or inherit modifiers.
 * Native code binds the serial to the same session and displayed desktop. */
internal class ConfirmedTyping(
    private val serial: Long,
    private val visible: () -> Boolean,
    private val submit: (Long, ByteArray) -> Boolean,
) : (String) -> Boolean {
    private var consumed = false

    // Invoked on the main thread after local authentication and focus return.
    override fun invoke(text: String): Boolean {
        if (consumed) return false
        consumed = true
        if (serial <= 0 || !visible() || text.length !in 1..63 || '\u0000' in text) return false
        val bytes = try {
            text.encodeToByteArray(throwOnInvalidSequence = true)
        } catch (_: CharacterCodingException) {
            return false
        }
        return try {
            bytes.size <= 63 && submit(serial, bytes)
        } finally {
            bytes.fill(0)
        }
    }
}
