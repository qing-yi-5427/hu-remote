package top.qyvega.hu.input

enum class TrackpadZoom {
    APP, SHORTCUT, LOCAL, OFF;

    fun forServer(magnify: Boolean): TrackpadZoom =
        if (this == APP && !magnify) SHORTCUT else this

    companion object {
        fun fromPreferences(saved: String, localOnly: Boolean) =
            entries.firstOrNull { it.name == saved } ?: if (localOnly) LOCAL else APP
    }
}

internal enum class MagnifyPhase(val code: Int) {
    BEGIN(1), CHANGE(2), END(4), CANCEL(8)
}

/** Physical modifiers keep Mac positions by default. Screen shortcuts always use Mac names. */
data class InputOptions(
    val trackpad: Boolean = true,
    val modifierLayout: ModifierLayout = ModifierLayout.DEFAULT,
    val capsLockPassthrough: Boolean = false,
    val translateKeys: Boolean = false,
    val reverseScroll: Boolean = false,
    val autoKeyboard: Boolean = true,
    val keyboardPointer: Boolean = false,
    val systemShortcuts: Boolean = false,
    val speed: Float = 1f,
    /** Three-finger up, down, left, right, tap. */
    val bindings: List<String> = defaultBindings,
    /** Auto-capture only on tablets with a physical trackpad, while the session has focus. */
    val captureTrackpad: Boolean = false,
    val trackpadZoom: TrackpadZoom = TrackpadZoom.APP,
    val threeFingerDrag: Boolean = false,
    val trackpadBindings: List<String> = defaultTrackpadBindings,
) {
    companion object {
        val defaultBindings = listOf("Ctrl+Up", "Ctrl+Down", "Ctrl+Left", "Ctrl+Right", "Keyboard")
        // Natural direction: a left swipe brings the next Space in from the right.
        val defaultTrackpadBindings = listOf("Ctrl+Up", "Ctrl+Down", "Ctrl+Right", "Ctrl+Left", "Keyboard")
        val defaultShortcuts = listOf(
            "Cmd+Tab", "Cmd+Space", "Ctrl+Space", "Cmd+C", "Cmd+V", "Cmd+Z",
            "Cmd+Shift+4", "Ctrl+Up", "Ctrl+Down", "Ctrl+Left", "Ctrl+Right",
        )
        fun validShortcut(label: String): Boolean =
            label.trim().equals("Keyboard", true) || MacKeys.parse(label) != null
    }
}

/** X11 keysyms on the ARD wire. No local layout, LED state or clipboard is involved. */
internal object MacKeys {
    const val SHIFT = 0xffe1
    const val CONTROL = 0xffe3
    const val CAPS = 0xffe5
    const val OPTION = 0xffe9
    const val COMMAND = 0xffeb
    const val BACKSPACE = 0xff08
    const val TAB = 0xff09
    const val RETURN = 0xff0d
    const val ESCAPE = 0xff1b
    const val DELETE = 0xffff
    const val LEFT = 0xff51
    const val UP = 0xff52
    const val RIGHT = 0xff53
    const val DOWN = 0xff54
    const val HOME = 0xff50
    const val END = 0xff57
    const val PAGE_UP = 0xff55
    const val PAGE_DOWN = 0xff56
    const val F1 = 0xffbe

    private val named = mapOf(
        "space" to 32, "tab" to TAB, "enter" to RETURN, "return" to RETURN,
        "esc" to ESCAPE, "escape" to ESCAPE, "backspace" to BACKSPACE, "delete" to DELETE,
        "del" to DELETE, "home" to HOME, "end" to END, "up" to UP, "down" to DOWN,
        "left" to LEFT, "right" to RIGHT, "pageup" to PAGE_UP, "pagedown" to PAGE_DOWN,
        "pgup" to PAGE_UP, "pgdn" to PAGE_DOWN, "capslock" to CAPS, "insert" to 0xff63,
        "plus" to '+'.code, "minus" to '-'.code, "↑" to UP, "↓" to DOWN, "←" to LEFT, "→" to RIGHT,
        "↩" to RETURN, "⎋" to ESCAPE, "⇥" to TAB, "⌫" to BACKSPACE, "⌦" to DELETE,
    )

    fun modifier(label: String): Int? = when (label.trim().lowercase()) {
        "cmd", "command", "⌘", "meta" -> COMMAND
        "shift", "⇧" -> SHIFT
        "opt", "option", "alt", "⌥" -> OPTION
        "ctrl", "control", "⌃" -> CONTROL
        else -> null
    }

    fun parse(label: String): List<Int>? {
        if (label.length !in 1..96) return null
        val parts = label.trim().lowercase().split('+').map { it.trim() }
        if (parts.size > 5) return null
        val mods = parts.dropLast(1).map { modifier(it) ?: return null }
        if (mods.size != mods.distinct().size) return null
        val key = parts.last()
        val sym = named[key] ?: when {
            key.length == 1 && key[0].code in 33..126 -> key[0].code
            key.startsWith("f") -> {
                val n = key.drop(1).toIntOrNull() ?: return null
                if (n !in 1..24 || key != "f$n") return null
                F1 + n - 1
            }
            else -> return null
        }
        return mods + sym
    }

    /** Menu and gesture bindings name Mac keys, including the historical Meta alias. */
    fun shortcutTitle(label: String): String {
        val keys = parse(label) ?: return label
        val modifiers = keys.dropLast(1).joinToString("") {
            when (it) {
                COMMAND -> "⌘"
                OPTION -> "⌥"
                CONTROL -> "⌃"
                SHIFT -> "⇧"
                else -> error("Unknown Mac modifier")
            }
        }
        return modifiers + when (keys.last()) {
            UP -> "↑"
            DOWN -> "↓"
            LEFT -> "←"
            RIGHT -> "→"
            else -> label.substringAfterLast('+').trim()
        }
    }

    fun unicode(point: Int): Int = when (point) {
        9 -> TAB
        10, 13 -> RETURN
        in 32..126, in 160..255 -> point
        in 0x100..0xd7ff, in 0xe000..0x10ffff -> 0x01000000 or point
        else -> 0
    }
}
