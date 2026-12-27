package top.qyvega.hu.input

import android.view.KeyEvent.*
import org.junit.Assert.*
import org.junit.Test

class ShortcutProbeTest {
    private var display: String? = null
    private fun probe(options: InputOptions = InputOptions()) =
        ShortcutProbe(options,{ _,_ -> 0 }) { display = it }

    @Test fun commandTabAndControlTabKeepSeparateMappingsAndBalanceReleaseOrders() {
        for ((mod,name) in listOf(KEYCODE_META_LEFT to "⌘Tab", KEYCODE_CTRL_RIGHT to "⌃Tab")) {
            val probe = probe()
            val primary = HardwareKey(mod,true)
            val tab = HardwareKey(KEYCODE_TAB,true)
            assertTrue(probe.key(primary))
            assertTrue(probe.key(tab))
            assertEquals(name,display)
            assertEquals(2,probe.remaining)
            probe.key(tab.copy(repeated=true))
            probe.key(primary.copy(down=false))
            assertEquals(1,probe.remaining)
            probe.key(tab.copy(down=false))
            assertEquals(0,probe.remaining)
            assertEquals(2,probe.pressed)
            assertEquals(2,probe.released)
            assertEquals(name,display)
        }
    }

    @Test fun standalonePrintableEventsAndDeadKeyTextAreNeverEchoed() {
        val probe = probe(InputOptions(translateKeys=true))
        for (point in listOf('q'.code, '互'.code, 0x1f600)) {
            val key = HardwareKey(KEYCODE_Q,true,translated=point)
            assertTrue(probe.key(key))
            assertEquals("•",display)
            probe.key(key.copy(down=false))
        }
        assertFalse(probe.key(HardwareKey(KEYCODE_UNKNOWN,true)))
        assertNull(display)
        assertEquals(0,probe.remaining)
    }

    @Test fun remappedMetaOnlyAndSyntheticSystemBindingsUseRealMacKeyboardOutput() {
        val probe = probe(InputOptions(modifierLayout = ModifierLayout.MCO))
        val tab = HardwareKey(KEYCODE_TAB,true,meta=META_CTRL_ON)
        probe.key(tab)
        assertEquals("⌘Tab",display)
        probe.key(tab.copy(down=false))
        probe.key(HardwareKey(KEYCODE_COPY,true))
        assertEquals("⌘C",display)
        assertEquals(4,probe.pressed)
        assertEquals(4,probe.released)
        assertEquals(0,probe.remaining)
    }

    @Test fun modifiedEscapeStaysInTheTestEvenIfModifiersAreReleasedFirst() {
        for ((layout, result) in listOf(ModifierLayout.DEFAULT to "⌥⌘Esc", ModifierLayout.MCO to "⌃⌥Esc")) {
            val probe = probe(InputOptions(modifierLayout = layout))
            val meta = HardwareKey(KEYCODE_META_RIGHT, true)
            val alt = HardwareKey(KEYCODE_ALT_LEFT, true)
            val esc = HardwareKey(KEYCODE_ESCAPE, true)
            fun send(key: HardwareKey) {
                assertFalse(probe.closesDialog(key))
                assertTrue(probe.key(key))
            }
            send(meta)
            send(alt)
            send(esc)
            assertEquals(result, display)
            send(meta.copy(down = false))
            send(alt.copy(down = false))
            send(esc.copy(repeated = true))
            send(esc.copy(down = false))
            assertEquals(0, probe.remaining)
            assertEquals(3, probe.pressed)
            assertEquals(3, probe.released)
            assertTrue(probe.closesDialog(esc))
        }
    }

    @Test fun metaOnlyEscapeUsesTheMappedMacTargetAndCancelledEscapeCannotDismiss() {
        val probe = probe(InputOptions(modifierLayout = ModifierLayout.COM))
        val esc = HardwareKey(KEYCODE_ESCAPE, true, meta = META_META_RIGHT_ON)
        assertFalse(probe.closesDialog(esc))
        assertTrue(probe.key(esc))
        assertEquals("⌥Esc", display)
        val up = esc.copy(down = false, meta = 0)
        assertFalse(probe.closesDialog(up))
        assertTrue(probe.key(up))
        assertEquals(0, probe.remaining)
        assertFalse(probe.closesDialog(esc.copy(meta = 0, cancelled = true)))
        assertTrue(probe.closesDialog(esc.copy(meta = 0)))
        probe.clear()
        assertFalse(probe.closesDialog(esc.copy(meta = 0, repeated = true)))
    }

    @Test fun menuAliasesAlwaysDescribeMacTargetsEvenWhenPhysicalMetaIsControl() {
        val probe = probe(InputOptions(modifierLayout = ModifierLayout.MCO))
        val tab = HardwareKey(KEYCODE_TAB, true, meta = META_META_ON)
        probe.key(tab)
        probe.key(tab.copy(down = false))
        assertEquals("⌃Tab", display)
        assertEquals(0, probe.remaining)
        for (label in listOf("Meta+Tab", " mEtA + Tab ", "Cmd+Tab", "Command+Tab", "⌘+Tab")) {
            assertEquals(listOf(MacKeys.COMMAND, MacKeys.TAB), MacKeys.parse(label))
            assertEquals("⌘Tab", MacKeys.shortcutTitle(label))
        }
        assertEquals("⌘⇧←", MacKeys.shortcutTitle("meta + Shift + Left"))
        assertEquals("⌃⌥↑", MacKeys.shortcutTitle("Ctrl+Alt+Up"))
        assertEquals("⌘⇧4", MacKeys.shortcutTitle("Cmd+Shift+4"))
        assertEquals("Meta++", MacKeys.shortcutTitle("Meta++"))
    }

    @Test fun clearingOnFocusLossDropsAllHeldKeysAndCounts() {
        val probe = probe()
        probe.key(HardwareKey(KEYCODE_META_RIGHT,true))
        assertEquals(1,probe.remaining)
        probe.clear()
        assertEquals(0,probe.remaining)
        assertEquals(0,probe.pressed)
        assertEquals(0,probe.released)
        probe.key(HardwareKey(KEYCODE_TAB,true))
        assertEquals("Tab",display)
    }
}
