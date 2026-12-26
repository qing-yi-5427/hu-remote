package top.qyvega.hu.input

import android.view.KeyEvent

/** Own an intercepted hardware key until its matching up. If the last composing
 * character disappears, a held Delete must never spill over into the Mac field. */
internal class LocalKeys {
    private val composing = mutableSetOf<Long>()
    private var bareEscape: Long? = null

    fun edit(key: HardwareKey, modified: Boolean, apply: (Int) -> Boolean): Boolean {
        if (key.id in composing) {
            if (!key.down || key.cancelled) composing.remove(key.id)
            else if (key.repeated && !modified) apply(key.key)
            return true
        }
        if (!key.down || key.repeated || key.cancelled || modified) return false
        if (!apply(key.key)) return false
        composing.add(key.id)
        return true
    }

    /** A chord remains a chord even if Option/Command is released before Esc repeats. */
    fun bareEscape(key: HardwareKey, modified: Boolean): Boolean {
        if (key.key != KeyEvent.KEYCODE_ESCAPE) return false
        if (!key.down || key.cancelled) {
            if (bareEscape == key.id) bareEscape = null
            return false
        }
        if (modified) bareEscape = null
        else if (!key.repeated) bareEscape = key.id
        return bareEscape == key.id
    }

    fun clear() {
        composing.clear()
        bareEscape = null
    }
}
