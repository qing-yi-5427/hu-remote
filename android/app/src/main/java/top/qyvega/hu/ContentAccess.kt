package top.qyvega.hu

/**
 * A grant belongs to one content authority, independently of clipboard
 * direction, focus or the lifetime of a dialog. The native check can run
 * on the UI or the content worker and may be revoked before the next UI
 * event. The legacy bridge starts with its own existing UI checks.
 */
internal class ContentAccess {
    class Grant(val allowed: () -> Boolean)

    @Volatile private var current: Grant? = Grant { true }

    fun snapshot(): Grant? = current?.takeIf(::valid)

    fun valid(grant: Grant): Boolean =
        current === grant && grant.allowed() && current === grant

    fun replace(allowed: (() -> Boolean)?) { current = allowed?.let(::Grant) }

    fun rotate() { replace(current?.allowed) }
}
