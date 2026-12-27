package top.qyvega.hu.input

import android.view.KeyEvent.*
import org.junit.Assert.*
import org.junit.Test

class ModifierLayoutTest {
    private val glyphs = mapOf(
        "cmo" to "⌃⌘⌥", "com" to "⌃⌥⌘", "mco" to "⌘⌃⌥", "moc" to "⌘⌥⌃",
        "ocm" to "⌥⌃⌘", "omc" to "⌥⌘⌃",
    )
    private val leftSymbols = mapOf('⌃' to 0xffe3, '⌘' to 0xffeb, '⌥' to 0xffe9)
    private val left = listOf(KEYCODE_CTRL_LEFT, KEYCODE_META_LEFT, KEYCODE_ALT_LEFT)
    private val right = listOf(KEYCODE_CTRL_RIGHT, KEYCODE_META_RIGHT, KEYCODE_ALT_RIGHT)
    private val genericMeta = listOf(META_CTRL_ON, META_META_ON, META_ALT_ON)
    private val rightMeta = listOf(META_CTRL_RIGHT_ON, META_META_RIGHT_ON, META_ALT_RIGHT_ON)

    @Test fun allSixPresetsUseEachModifierOnceAndIdentifyThePhysicalCommandKey() {
        assertEquals(ModifierLayout.DEFAULT, InputOptions().modifierLayout)
        assertEquals(glyphs.keys.toList(), ModifierLayout.entries.map { it.code })
        assertEquals(listOf("Meta","Alt","Ctrl","Ctrl","Alt","Meta"), ModifierLayout.entries.map { it.commandKey })
        for (layout in ModifierLayout.entries) {
            val expected = glyphs.getValue(layout.code)
            assertEquals("Ctrl → ${expected[0]}    Meta → ${expected[1]}    Alt → ${expected[2]}", layout.summary)
            assertEquals(leftSymbols.values.toSet(), setOf(layout.ctrl, layout.meta, layout.alt))
        }
    }

    @Test fun storedLayoutsTakePriorityAndOverlappingCodesAlwaysMigrateToDistinctKeys() {
        val oldFlags = listOf(Triple(false, false, "cmo"), Triple(false, true, "com"),
            Triple(true, false, "mco"), Triple(true, true, "moc"))
        for ((ctrl, swap, fallback) in oldFlags) {
            assertEquals("mco", ModifierLayout.fromPreferences("mmo", ctrl, swap).code)
            assertEquals("moc", ModifierLayout.fromPreferences("mom", ctrl, swap).code)
            for (code in listOf("", "unknown", "mmm", "cco", "mcm")) {
                assertEquals(fallback, ModifierLayout.fromPreferences(code, ctrl, swap).code)
            }
            for (layout in ModifierLayout.entries) {
                assertEquals(layout, ModifierLayout.fromPreferences(layout.code, ctrl, swap))
            }
        }
    }

    @Test fun hardwareMetaAndPointerChordsMapBothSidesAndReleaseExactlyOnce() {
        val events = mutableListOf<Int>()
        val keyboard = MacKeyboard({ events.addAll(it) }) { _, _ -> 0 }
        val tab = HardwareKey(KEYCODE_TAB, true)
        for (layout in ModifierLayout.entries) for (side in 0..1) for (i in left.indices) {
            val options = InputOptions(modifierLayout = layout)
            val key = HardwareKey(if (side == 0) left[i] else right[i], true)
            val mask = if (side == 0) genericMeta[i] else rightMeta[i]
            val mod = leftSymbols.getValue(glyphs.getValue(layout.code)[i]) + side
            val name = "${layout.code} key ${key.key}"
            events.clear()
            keyboard.key(key, options)
            keyboard.key(tab.copy(meta = mask), options)
            keyboard.key(tab.copy(down = false), options)
            keyboard.key(key.copy(down = false), options)
            assertEquals(name, listOf(mod, MacKeys.TAB, -MacKeys.TAB, -mod), events)

            events.clear()
            keyboard.key(tab.copy(meta = mask), options)
            keyboard.key(tab.copy(down = false), options)
            assertEquals(name, listOf(mod, MacKeys.TAB, -mod, -MacKeys.TAB), events)

            events.clear()
            keyboard.beginPointerChord(mask, options)
            keyboard.key(key, options) // A late physical edge takes over the click.
            keyboard.finishPointerChord()
            assertEquals(name, listOf(mod), events)
            keyboard.key(key.copy(down = false), options)
            assertEquals(name, listOf(mod, -mod), events)
        }
    }

    @Test fun shortcutProbeShowsAllThreeMacModifiersAndBalancesCombinedChords() {
        for (layout in ModifierLayout.entries) {
            var shown: String? = null
            val probe = ShortcutProbe(InputOptions(modifierLayout = layout), { _, _ -> 0 }) { shown = it }
            val targets = glyphs.getValue(layout.code)
            for (i in right.indices) {
                val tab = HardwareKey(KEYCODE_TAB, true, meta = rightMeta[i])
                probe.key(tab)
                assertEquals(layout.code, "${targets[i]}Tab", shown)
                probe.key(tab.copy(down = false))
            }
            left.forEach { probe.key(HardwareKey(it, true)) }
            probe.key(HardwareKey(KEYCODE_TAB, true))
            assertEquals(layout.code, "⌃⌥⌘Tab", shown)
            assertEquals(4, probe.remaining)
            left.forEach { probe.key(HardwareKey(it, false)) }
            probe.key(HardwareKey(KEYCODE_TAB, false))
            assertEquals(0, probe.remaining)
            assertEquals(probe.pressed, probe.released)
        }
    }
}
