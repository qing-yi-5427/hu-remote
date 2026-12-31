package top.qyvega.hu

/**
 * Every accepted pasteboard read owns one FIFO position until the core
 * reports its terminal result. ARD has no request ID on wire replies. A
 * lost reply can leave the following reply in an expired position. Such
 * data must be discarded, even if a newer read is waiting.
 *
 * A repeat is permitted only after an actual ambiguous delivery. It shares
 * the original deadline and owner, and never repeats a Copy shortcut.
 * The first result closes all copies, but each still consumes its own slot.
 * All callbacks run on the Activity thread.
 */
internal class ClipboardReads(
    private val now: () -> Long,
    private val authorize: (Read) -> Boolean,
    private val focusVersion: () -> Long?,
    private val send: () -> Boolean,
    private val schedule: (() -> Unit) -> Unit,
) {
    enum class Purpose { AUTO, MANUAL, COPY, FINDER }

    class Read(val purpose: Purpose, val serial: Long, val deadline: Long, internal val focus: Long?) {
        internal var complete = false
        internal var repeated = false
    }

    private val slots = ArrayDeque<Read>()

    private fun live(read: Read) = !read.complete && now() < read.deadline && authorize(read)

    private fun append(read: Read): Boolean {
        if (slots.size >= 48 || now() >= read.deadline || !send()) return false
        slots.addLast(read)
        return true
    }

    fun request(purpose: Purpose, serial: Long, deadline: Long) =
        append(Read(purpose, serial, deadline, focusVersion()))

    fun pending(serial: Long, purpose: Purpose? = null): Boolean {
        val at = now()
        return slots.any { !it.complete && it.serial == serial && at < it.deadline &&
            (purpose == null || it.purpose == purpose) }
    }

    fun ambiguous() {
        val focus = focusVersion() ?: return
        val owner = slots.lastOrNull { it.focus == focus && live(it) } ?: return
        if (owner.repeated) return
        owner.repeated = true
        schedule {
            if (focusVersion() == focus && live(owner)) append(owner)
        }
    }

    fun take(delivered: Boolean): Read? {
        val owner = slots.removeFirstOrNull() ?: return null
        val allowed = live(owner)
        owner.complete = true
        if (allowed) return owner
        // An abandoned Android read can also outlive its local window
        // without a core timeout. A cancellation alone is never a trigger.
        if (delivered) ambiguous()
        return null
    }

    fun clear() {
        slots.forEach { it.complete = true }
        slots.clear()
    }
}
