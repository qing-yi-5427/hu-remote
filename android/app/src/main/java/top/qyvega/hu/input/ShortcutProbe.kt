package top.qyvega.hu.input

/** Local sink for MacKeyboard. Retains only held symbols and aggregate edge counts. */
internal class ShortcutProbe(
    private val options: InputOptions,
    combine: (Int, Int) -> Int,
    private val display: (String?) -> Unit,
) {
    private val held = linkedSetOf<Int>()
    private val keyboard = MacKeyboard(::edges, combine)
    private val localKeys = LocalKeys()
    var pressed = 0
        private set
    var released = 0
        private set
    val remaining get() = held.size

    fun closesDialog(key: HardwareKey) = localKeys.bareEscape(key, keyboard.hasModifiers(key.meta))

    fun key(key: HardwareKey): Boolean {
        val mapped = keyboard.key(key, options)
        if (!mapped && key.down && !key.repeated && !key.cancelled) display(null)
        return mapped
    }

    private fun edges(symbols: List<Int>) {
        for (sym in symbols) {
            if (sym < 0) {
                if (held.remove(-sym)) released++
                continue
            }
            if (!held.add(sym)) continue
            pressed++
            val prefix = buildString {
                if (down(MacKeys.CONTROL)) append("⌃")
                if (down(MacKeys.OPTION)) append("⌥")
                if (down(MacKeys.SHIFT)) append("⇧")
                if (down(MacKeys.COMMAND)) append("⌘")
            }
            val name = when (sym) {
                in MacKeys.SHIFT..MacKeys.CONTROL + 1, in MacKeys.OPTION..MacKeys.COMMAND + 1 -> ""
                MacKeys.CAPS -> "⇪"
                MacKeys.BACKSPACE -> "⌫"
                MacKeys.TAB -> "Tab"
                MacKeys.RETURN, 0xff8d -> "↩"
                MacKeys.ESCAPE -> "Esc"
                MacKeys.DELETE -> "⌦"
                MacKeys.LEFT -> "←"
                MacKeys.UP -> "↑"
                MacKeys.RIGHT -> "→"
                MacKeys.DOWN -> "↓"
                MacKeys.HOME -> "↖"
                MacKeys.END -> "↘"
                MacKeys.PAGE_UP -> "⇞"
                MacKeys.PAGE_DOWN -> "⇟"
                in MacKeys.F1 until MacKeys.F1 + 24 -> "F${sym - MacKeys.F1 + 1}"
                in 0xffb0..0xffb9 -> if (prefix.isEmpty()) "•" else "Num ${sym - 0xffb0}"
                32 -> "Space"
                // Never echo plain typing, dead-key compositions or IME text in a diagnostic.
                in 33..126 -> if (prefix.isEmpty()) "•" else sym.toChar().uppercaseChar().toString()
                else -> "•"
            }
            display(prefix + name)
        }
    }

    private fun down(left: Int) = left in held || left + 1 in held

    fun clear() {
        localKeys.clear()
        keyboard.release()
        held.clear()
        pressed = 0
        released = 0
    }
}
