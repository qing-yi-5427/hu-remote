package top.qyvega.hu.media

import java.util.concurrent.atomic.AtomicInteger

/** Placement can proceed as soon as a picture is submitted to MediaCodec.
 * The presenter thread revokes that submission before posting a UI hide,
 * so the UI cannot borrow an earlier frame when the same stream resumes.
 */
internal class LayerAuthority {
    private val submitted = AtomicInteger()
    val commit get() = submitted.get()

    fun submit(serial: Int): Boolean = submitted.getAndSet(serial) == 0
    fun withdraw() { submitted.set(0) }

    enum class Target { FREEZE_CURRENT, RESTORE_RETAINED, CURRENT_AND_RETAINED, RETAINED, NONE }

    companion object {
        // The new decoder may still be warming up. A hold through its id
        // also covers the older picture retained during the transition.
        fun target(
            through: Long, current: Long?, retained: Long?, keep: Long? = null,
            currentVisible: Boolean = false, retainedVisible: Boolean = false,
        ): Target = when {
            current != null && current <= through -> when {
                current == keep && currentVisible -> Target.FREEZE_CURRENT
                keep != null && retained == keep && retainedVisible && !currentVisible -> Target.RESTORE_RETAINED
                else -> Target.CURRENT_AND_RETAINED
            }
            retained != null && retained <= through && (keep != retained || !retainedVisible) -> Target.RETAINED
            else -> Target.NONE
        }
    }
}
