package top.qyvega.hu.input

import android.view.KeyEvent.*

/** A hardware key and its Android translation, without retaining KeyEvent or InputDevice. */
internal data class HardwareKey(
    val key: Int,
    val down: Boolean,
    val device: Int = 0,
    val scan: Int = 0,
    val meta: Int = 0,
    val translated: Int = 0,
    val repeated: Boolean = false,
    val cancelled: Boolean = false,
) {
    val id: Long get() = (device.toLong() shl 32) or ((scan and 0xffff).toLong() shl 16) or key.toLong()
}

/**
 * Send one ordered batch per event. Positive keysyms mean down, negative mean up.
 * Keep the symbol chosen at key-down until key-up, including across Shift and layout changes.
 */
internal class MacKeyboard(
    private val emit: (List<Int>) -> Unit,
    private val combine: (Int, Int) -> Int,
) {
    private val held = linkedMapOf<Long, Int>()
    private val toolbar = linkedSetOf<Int>()
    // MotionEvent-only modifiers belong to this button press, never to the keyboard.
    private val pointer = linkedSetOf<Int>()
    private var sourceSwitch: Long? = null
    private var accent = 0
    var onToolbarConsumed: () -> Unit = {}

    private fun active(sym: Int) = toolbar.contains(sym) || held.containsValue(sym)
    private fun modifierDown(mod: Int) = active(mod) || active(mod + 1)
    private fun modified() = modifierDown(MacKeys.COMMAND) || modifierDown(MacKeys.CONTROL) ||
        modifierDown(MacKeys.OPTION)

    /** Some OEMs report only the modifier edges, others only the chord's meta bits. */
    fun hasModifiers(meta: Int = 0) = meta and MODS != 0 || modified() || modifierDown(MacKeys.SHIFT)

    fun key(e: HardwareKey, options: InputOptions): Boolean {
        if (pointer.isNotEmpty()) {
            // Transfer ownership if an OEM delivers the real modifier late. Any
            // other keyboard input gets its own state, even during a long drag.
            val real = modifier(e.key, options)
            if (real != null && e.down && !e.repeated && !e.cancelled && pointer.remove(real)) {
                held[e.id] = real
                releasePointerModifiers()
                return true
            }
            releasePointerModifiers()
        }
        when (e.key) {
            KEYCODE_COPY, KEYCODE_CUT, KEYCODE_PASTE -> {
                if (e.down && !e.repeated && !e.cancelled) shortcut(when (e.key) {
                    KEYCODE_COPY -> "Cmd+C"
                    KEYCODE_CUT -> "Cmd+X"
                    else -> "Cmd+V"
                })
                return true
            }
        }
        val prior = held[e.id]
        if (!e.down || e.cancelled) {
            if (prior == null) return false
            held.remove(e.id)
            if (sourceSwitch == e.id) {
                sourceSwitch = null
                if (!e.cancelled && held.isEmpty() && toolbar.isEmpty()) shortcut("Ctrl+Space")
            } else if (prior != 0 && !active(prior)) {
                emit(listOf(-prior))
            }
            return true
        }
        if (prior != null) {
            if (e.repeated && prior != 0 && !isModifier(e.key) && e.key != KEYCODE_CAPS_LOCK) {
                emit(withMissingModifiers(e.meta, options, prior))
            }
            return true
        }
        // Discard orphan repeats after a focus change or USB/Bluetooth reconnection.
        if (e.repeated) return false
        sourceSwitch = null
        if (isInputSource(e.key) || (e.key == KEYCODE_CAPS_LOCK && !options.capsLockPassthrough)) {
            if (held.isEmpty() && toolbar.isEmpty() && e.meta and MODS == 0) sourceSwitch = e.id
            held[e.id] = 0
            accent = 0
            return true
        }
        val mod = modifier(e.key, options)
        if (mod != null) {
            if (!active(mod)) emit(listOf(mod))
            held[e.id] = mod
            return true
        }

        val withShortcut = modified() || e.meta and SHORTCUT_MODS != 0
        val shifted = modifierDown(MacKeys.SHIFT) || e.meta and META_SHIFT_MASK != 0
        val special = specialKey(e.key, e.scan)
        val mapped = printableUs(e.key, shifted && !withShortcut)
        val character = if (options.translateKeys && !withShortcut && e.translated != 0) {
            e.translated
        } else {
            mapped ?: e.translated
        }
        if (special == null && character == 0) return false

        if (special == null && character < 0 && !withShortcut) {
            // KeyCharacterMap marks a dead accent with COMBINING_ACCENT (high bit).
            if (accent != 0) text(String(Character.toChars(accent)))
            accent = character and Int.MAX_VALUE
            held[e.id] = 0
            return true
        }
        var point = character
        if (accent != 0) {
            val pending = accent
            accent = 0
            if (special == MacKeys.BACKSPACE || special == MacKeys.ESCAPE) {
                held[e.id] = 0
                return true
            }
            if (!withShortcut && special == null) {
                val composed = combine(pending, point)
                if (composed != 0) point = composed
                else text(String(Character.toChars(pending)))
            }
        }
        val sym = special ?: MacKeys.unicode(point)
        if (sym == 0) return false
        val keys = if (active(sym)) emptyList() else withMissingModifiers(e.meta, options, sym)
        held[e.id] = sym
        val edges = if (toolbar.isEmpty()) keys else keys + consumeToolbar()
        if (edges.isNotEmpty()) emit(edges)
        return true
    }

    /** Some Android keyboards deliver the combo as a single event with only metaState set. */
    private fun withMissingModifiers(meta: Int, options: InputOptions, sym: Int): List<Int> {
        if (meta and MODS == 0) return listOf(sym)
        val missing = missingModifiers(meta, options)
        return if (missing.isEmpty()) listOf(sym)
        else missing + sym + missing.asReversed().map { -it }
    }

    private fun missingModifiers(meta: Int, options: InputOptions): List<Int> {
        val missing = mutableSetOf<Int>()
        fun add(mask: Int, right: Int, key: Int) {
            val mod = modifier(key, options) ?: return
            if (meta and mask != 0 && !modifierDown(mod)) missing.add(if (meta and right != 0) mod + 1 else mod)
        }
        add(META_META_MASK, META_META_RIGHT_ON, KEYCODE_META_LEFT)
        add(META_CTRL_MASK, META_CTRL_RIGHT_ON, KEYCODE_CTRL_LEFT)
        add(META_ALT_MASK, META_ALT_RIGHT_ON, KEYCODE_ALT_LEFT)
        add(META_SHIFT_MASK, META_SHIFT_RIGHT_ON, KEYCODE_SHIFT_LEFT)
        return missing.toList()
    }

    fun toolbar(label: String, down: Boolean) {
        val sym = MacKeys.modifier(label) ?: return
        if (down) {
            releasePointerModifiers()
            sourceSwitch = null
        }
        if (down && !active(sym)) emit(listOf(sym))
        if (down) toolbar.add(sym)
        else if (toolbar.remove(sym) && !active(sym)) emit(listOf(-sym))
    }

    /** Shelf taps latch for one chord. Never send an up for a key still physically held. */
    private fun consumeToolbar(): List<Int> {
        if (toolbar.isEmpty()) return emptyList()
        val ups = toolbar.toList().asReversed().filterNot(held::containsValue).map { -it }
        toolbar.clear()
        onToolbarConsumed()
        return ups
    }

    fun beginPointerChord(meta: Int, options: InputOptions) {
        // The hardware keyboard and explicitly latched shelf take precedence over
        // possibly stale meta bits. Ignore LED state and preserve Ctrl/Alt mappings.
        if (meta and MODS == 0 || held.isNotEmpty() || toolbar.isNotEmpty() || pointer.isNotEmpty()) return
        pointer.addAll(missingModifiers(meta, options))
        if (pointer.isNotEmpty()) emit(pointer.toList())
    }

    private fun releasePointerModifiers() {
        if (pointer.isEmpty()) return
        val ups = pointer.toList().asReversed().filterNot(::active).map { -it }
        pointer.clear()
        if (ups.isNotEmpty()) emit(ups)
    }

    fun finishPointerChord() {
        releasePointerModifiers()
        val ups = consumeToolbar()
        if (ups.isNotEmpty()) emit(ups)
    }

    fun shortcut(label: String): Boolean {
        val keys = MacKeys.parse(label) ?: return false
        releasePointerModifiers()
        sourceSwitch = null
        accent = 0
        val mods = keys.dropLast(1).filterNot(::modifierDown)
        val sym = keys.last()
        emit(mods + listOf(sym) + (if (active(sym)) emptyList() else listOf(-sym)) +
            mods.asReversed().map { -it } + consumeToolbar())
        return true
    }

    private fun appendTap(batch: MutableList<Int>, sym: Int) {
        batch.add(sym)
        if (!active(sym)) batch.add(-sym)
        if (toolbar.isNotEmpty()) batch.addAll(consumeToolbar())
    }

    fun delete(before: Int, after: Int) {
        if (before == 0 && after == 0) return
        releasePointerModifiers()
        sourceSwitch = null
        accent = 0
        val keys = buildList {
            repeat(before) { appendTap(this, MacKeys.BACKSPACE) }
            repeat(after) { appendTap(this, MacKeys.DELETE) }
        }
        keys.chunked(128).forEach(emit)
    }

    /**
     * IME commits are Unicode key pairs. Never paste, even if Android has stale clipboard content.
     * Preserve IME modifiers from the explicit toolbar, not Android's synthetic modifier events.
     */
    fun text(text: CharSequence) {
        if (text.isEmpty()) return
        releasePointerModifiers()
        sourceSwitch = null
        accent = 0
        var index = 0
        val batch = ArrayList<Int>(128)
        while (index < text.length) {
            val code = Character.codePointAt(text, index)
            index += Character.charCount(code)
            if (code == 13 && index < text.length && text[index] == '\n') index++
            // An auto-capitalising IME may commit "C" for the first letter. Keep the
            // same shortcut keysym as a physical Cmd+C and any explicit Shift edge.
            val sym = if (code in 65..90 && modified()) code + 32 else MacKeys.unicode(code)
            if (sym == 0) continue
            appendTap(batch, sym)
            if (batch.size >= 128) {
                emit(batch.toList())
                batch.clear()
            }
        }
        if (batch.isNotEmpty()) emit(batch)
    }

    fun release() {
        val keys = (held.values + toolbar + pointer).filter { it != 0 }.distinct().asReversed()
        held.clear()
        toolbar.clear()
        pointer.clear()
        sourceSwitch = null
        accent = 0
        if (keys.isNotEmpty()) emit(keys.map { -it })
    }

    companion object {
        const val SHORTCUT_MODS = META_META_MASK or META_CTRL_MASK or META_ALT_MASK
        private const val MODS = SHORTCUT_MODS or META_SHIFT_MASK

        fun isInputSource(key: Int) = when (key) {
            KEYCODE_LANGUAGE_SWITCH, KEYCODE_SWITCH_CHARSET, KEYCODE_KANA, KEYCODE_EISU, KEYCODE_KATAKANA_HIRAGANA,
            KEYCODE_HENKAN, KEYCODE_MUHENKAN, KEYCODE_ZENKAKU_HANKAKU -> true
            else -> false
        }

        fun isModifier(key: Int) = when (key) {
            KEYCODE_SHIFT_LEFT, KEYCODE_SHIFT_RIGHT, KEYCODE_CTRL_LEFT, KEYCODE_CTRL_RIGHT,
            KEYCODE_ALT_LEFT, KEYCODE_ALT_RIGHT, KEYCODE_META_LEFT, KEYCODE_META_RIGHT -> true
            else -> false
        }

        private fun modifier(key: Int, options: InputOptions): Int? {
            val left = when (key) {
                KEYCODE_SHIFT_LEFT, KEYCODE_SHIFT_RIGHT -> MacKeys.SHIFT
                KEYCODE_CTRL_LEFT, KEYCODE_CTRL_RIGHT -> if (options.ctrlCommand) MacKeys.COMMAND else MacKeys.CONTROL
                KEYCODE_ALT_LEFT, KEYCODE_ALT_RIGHT -> if (options.swapAltMeta) MacKeys.COMMAND else MacKeys.OPTION
                KEYCODE_META_LEFT, KEYCODE_META_RIGHT -> if (options.swapAltMeta) MacKeys.OPTION else MacKeys.COMMAND
                else -> return null
            }
            return when (key) {
                KEYCODE_SHIFT_RIGHT, KEYCODE_CTRL_RIGHT, KEYCODE_ALT_RIGHT, KEYCODE_META_RIGHT -> left + 1
                else -> left
            }
        }

        private fun specialKey(key: Int, scan: Int): Int? = when (key) {
            KEYCODE_CAPS_LOCK -> MacKeys.CAPS
            KEYCODE_TAB -> MacKeys.TAB
            KEYCODE_ENTER, KEYCODE_DPAD_CENTER -> MacKeys.RETURN
            KEYCODE_ESCAPE -> MacKeys.ESCAPE
            KEYCODE_DEL -> MacKeys.BACKSPACE
            KEYCODE_FORWARD_DEL -> MacKeys.DELETE
            KEYCODE_MOVE_HOME -> MacKeys.HOME
            KEYCODE_MOVE_END -> MacKeys.END
            KEYCODE_PAGE_UP -> MacKeys.PAGE_UP
            KEYCODE_PAGE_DOWN -> MacKeys.PAGE_DOWN
            KEYCODE_DPAD_LEFT -> MacKeys.LEFT
            KEYCODE_DPAD_UP -> MacKeys.UP
            KEYCODE_DPAD_RIGHT -> MacKeys.RIGHT
            KEYCODE_DPAD_DOWN -> MacKeys.DOWN
            KEYCODE_INSERT -> 0xff63
            KEYCODE_SYSRQ -> 0xff61
            KEYCODE_BREAK -> 0xff13
            KEYCODE_SCROLL_LOCK -> 0xff14
            KEYCODE_NUM_LOCK -> 0xff7f
            KEYCODE_NUMPAD_ENTER -> 0xff8d
            KEYCODE_NUMPAD_DIVIDE -> 0xffaf
            KEYCODE_NUMPAD_MULTIPLY -> 0xffaa
            KEYCODE_NUMPAD_ADD -> 0xffab
            KEYCODE_NUMPAD_COMMA -> 0xffac
            KEYCODE_NUMPAD_SUBTRACT -> 0xffad
            KEYCODE_NUMPAD_DOT -> 0xffae
            KEYCODE_NUMPAD_EQUALS -> 0xffbd
            in KEYCODE_NUMPAD_0..KEYCODE_NUMPAD_9 -> 0xffb0 + key - KEYCODE_NUMPAD_0
            in KEYCODE_F1..KEYCODE_F12 -> MacKeys.F1 + key - KEYCODE_F1
            // Public KeyEvent.KEYCODE_F13..KEYCODE_F24, available from SDK 36.
            in 326..337 -> MacKeys.F1 + 12 + key - 326
            // Linux input-event-codes.h KEY_F13..KEY_F24 for older Android versions.
            KEYCODE_UNKNOWN -> if (scan in 183..194) MacKeys.F1 + 12 + scan - 183 else null
            else -> null
        }

        private fun printableUs(key: Int, shift: Boolean): Int? {
            fun pair(plain: Char, upper: Char): Int = if (shift) upper.code else plain.code
            return when (key) {
                in KEYCODE_A..KEYCODE_Z -> pair('a', 'A') + key - KEYCODE_A
                in KEYCODE_0..KEYCODE_9 -> (if (shift) ")!@#$%^&*(" else "0123456789")[key - KEYCODE_0].code
                KEYCODE_SPACE -> 32
                KEYCODE_GRAVE -> pair('`', '~')
                KEYCODE_MINUS -> pair('-', '_')
                KEYCODE_EQUALS -> pair('=', '+')
                KEYCODE_LEFT_BRACKET -> pair('[', '{')
                KEYCODE_RIGHT_BRACKET -> pair(']', '}')
                KEYCODE_BACKSLASH -> pair('\\', '|')
                KEYCODE_SEMICOLON -> pair(';', ':')
                KEYCODE_APOSTROPHE -> pair('\'', '"')
                KEYCODE_COMMA -> pair(',', '<')
                KEYCODE_PERIOD -> pair('.', '>')
                KEYCODE_SLASH -> pair('/', '?')
                KEYCODE_AT -> '@'.code
                KEYCODE_POUND -> '#'.code
                KEYCODE_STAR -> '*'.code
                KEYCODE_PLUS -> '+'.code
                KEYCODE_YEN -> '¥'.code
                KEYCODE_RO -> '\\'.code
                KEYCODE_NUMPAD_LEFT_PAREN -> '('.code
                KEYCODE_NUMPAD_RIGHT_PAREN -> ')'.code
                else -> null
            }
        }
    }
}
