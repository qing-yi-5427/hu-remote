package top.qyvega.hu

/**
 * Keep the last full-size virtual mode during Android's PiP transition.
 * A restore can arrive before Android reports its final bounds. Consume
 * that debounced layout locally, then resume following manual resizes.
 */
internal class WindowFollow {
    var visible = true
    private var mini = false
    private var restoring = false
    private var restored = 0L

    val held get() = !visible || mini
    val canAdapt get() = !held && !restoring

    fun miniature(active: Boolean) {
        if (active == mini) return
        mini = active
        restoring = !active
        restored = 0
    }

    /** An explicit resume should use the current window, even after a PiP restore. */
    fun resumeFollowing() {
        if (!held) {
            restoring = false
            restored = 0
        }
    }

    /** read(previous) returns previous again for a sub-threshold change. */
    fun next(requested: Long, read: (Long) -> Long): Long {
        if (held) return 0
        if (restoring) {
            val settled = read(0)
            if (settled > 0) {
                restored = settled
                restoring = false
            }
            return 0
        }
        if (restored > 0) {
            val changed = read(restored)
            if (changed == restored || changed <= 0) return 0
            restored = 0
        }
        val next = read(requested)
        return if (next > 0 && next != requested) next else 0
    }
}
