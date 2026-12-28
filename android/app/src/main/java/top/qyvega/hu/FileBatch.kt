package top.qyvega.hu

import java.text.Normalizer

internal const val MAX_PICKED_FILES = 32
internal const val MAX_RECEIVED_FILES = 16

/**
 * One picker or Finder operation. A queued provider callback must never
 * borrow its successor's names or publish a file after cancellation.
 * Only the serial content worker advances the list. The Activity thread
 * owns cancellation and never waits for a provider.
 */
internal class FileBatch(paths: List<String> = emptyList()) {
    private val expected = ArrayDeque(paths.map { it.substringAfterLast('/') })

    @Volatile var active = true
        private set

    fun accept(name: String): Boolean {
        if (!active) return false
        val requested = expected.removeFirstOrNull() ?: return false
        return Normalizer.normalize(requested, Normalizer.Form.NFC) ==
            Normalizer.normalize(name, Normalizer.Form.NFC)
    }

    fun cancel() {
        active = false
    }
}
