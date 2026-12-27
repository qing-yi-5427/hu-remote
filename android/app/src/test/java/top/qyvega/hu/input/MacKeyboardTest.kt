package top.qyvega.hu.input

import android.view.KeyEvent.*
import org.junit.Assert.*
import org.junit.Test

class MacKeyboardTest {
    private val events = mutableListOf<Int>()
    private val keyboard = MacKeyboard({ events.addAll(it) }) { accent, letter ->
        if (accent == '´'.code && letter == 'e'.code) 'é'.code else 0
    }
    private var options = InputOptions()
    private fun down(code: Int, meta: Int = 0, point: Int = 0, device: Int = 1) =
        keyboard.key(HardwareKey(code, true, device, meta = meta, translated = point), options)
    private fun up(code: Int, device: Int = 1) = keyboard.key(HardwareKey(code, false, device), options)

    @Test fun nativeControlOptionCommandAndShiftStayIndependent() {
        down(KEYCODE_CTRL_LEFT)
        down(KEYCODE_ALT_RIGHT)
        down(KEYCODE_META_LEFT)
        down(KEYCODE_SHIFT_LEFT)
        down(KEYCODE_4)
        keyboard.release()
        assertEquals(listOf(0xffe3,0xffea,0xffeb,0xffe1,52,-52,-0xffe1,-0xffeb,-0xffea,-0xffe3), events)
        assertFalse(up(KEYCODE_4))
    }

    @Test fun androidShiftReleaseOrderDoesNotChangeLetterKeyUp() {
        down(KEYCODE_SHIFT_RIGHT)
        down(KEYCODE_Q)
        up(KEYCODE_SHIFT_RIGHT)
        up(KEYCODE_Q)
        assertEquals(listOf(0xffe2,81,-0xffe2,-81), events)
    }

    @Test fun migratedLayoutsKeepCtrlCopyAndReleaseAllThreeModifiersIndependently() {
        for ((code, meta, alt) in listOf(Triple("mmo", 0xffe3, 0xffe9), Triple("mom", 0xffe9, 0xffe3))) {
            events.clear()
            options = options.copy(modifierLayout = ModifierLayout.fromPreferences(code, false, false))
            down(KEYCODE_CTRL_LEFT)
            down(KEYCODE_C, META_CTRL_ON)
            up(KEYCODE_C)
            down(KEYCODE_META_LEFT)
            down(KEYCODE_ALT_LEFT)
            up(KEYCODE_CTRL_LEFT)
            down(KEYCODE_TAB, META_META_ON or META_ALT_ON)
            up(KEYCODE_TAB)
            up(KEYCODE_META_LEFT)
            up(KEYCODE_ALT_LEFT)
            assertEquals(code, listOf(0xffeb,99,-99,meta,alt,-0xffeb,0xff09,-0xff09,-meta,-alt), events)
            assertFalse(keyboard.hasModifiers())
        }
    }

    @Test fun swappingAltAndMetaPreservesRightSideIdentity() {
        options = options.copy(modifierLayout = ModifierLayout.COM)
        down(KEYCODE_ALT_RIGHT)
        down(KEYCODE_META_RIGHT)
        keyboard.release()
        assertEquals(listOf(0xffec, 0xffea, -0xffea, -0xffec), events)
    }

    @Test fun changingLayoutNeverReinterpretsHeldKeysOrMacShortcuts() {
        options = options.copy(modifierLayout = ModifierLayout.MOC)
        down(KEYCODE_ALT_RIGHT) // Right Control
        keyboard.shortcut("Ctrl+Right")
        options = options.copy(modifierLayout = ModifierLayout.OCM)
        up(KEYCODE_ALT_RIGHT)
        keyboard.toolbar("Cmd", true)
        down(KEYCODE_ALT_LEFT) // Left Command, already latched on the shelf
        keyboard.finishPointerChord()
        keyboard.release()
        assertFalse(up(KEYCODE_ALT_LEFT))
        assertEquals(listOf(0xffe4,0xff53,-0xff53,-0xffe4,0xffeb,-0xffeb),events)
    }

    @Test fun standaloneCapsTogglesInputSourceIgnoringLocalLedAndCtrlRemapping() {
        options = options.copy(modifierLayout = ModifierLayout.MCO)
        down(KEYCODE_CAPS_LOCK)
        keyboard.key(HardwareKey(KEYCODE_CAPS_LOCK,true,1,repeated = true), options)
        up(KEYCODE_CAPS_LOCK)
        down(KEYCODE_A, META_CAPS_LOCK_ON, 'A'.code)
        up(KEYCODE_A)
        assertEquals(listOf(0xffe3,32,-32,-0xffe3,97,-97), events)
    }

    @Test fun capsChordAndCancelledLanguageKeyDoNotTriggerSourceSwitch() {
        down(KEYCODE_CAPS_LOCK)
        down(KEYCODE_A)
        up(KEYCODE_A)
        up(KEYCODE_CAPS_LOCK)
        down(KEYCODE_LANGUAGE_SWITCH)
        keyboard.key(HardwareKey(KEYCODE_LANGUAGE_SWITCH,false,1,cancelled = true), options)
        assertEquals(listOf(97,-97), events)
    }

    @Test fun rawCapsAndDedicatedLanguageSwitchAreDistinct() {
        options = options.copy(capsLockPassthrough = true)
        down(KEYCODE_CAPS_LOCK)
        up(KEYCODE_CAPS_LOCK)
        down(KEYCODE_LANGUAGE_SWITCH)
        up(KEYCODE_LANGUAGE_SWITCH)
        assertEquals(listOf(0xffe5,-0xffe5,0xffe3,32,-32,-0xffe3), events)
    }

    @Test fun charsetAndKanaSwitchOnceAndAlwaysUseControlSpaceRegardlessOfLayout() {
        options = options.copy(modifierLayout = ModifierLayout.MOC)
        for (key in listOf(KEYCODE_SWITCH_CHARSET,KEYCODE_KANA,KEYCODE_EISU,KEYCODE_LANGUAGE_SWITCH)) {
            events.clear()
            assertTrue(down(key))
            assertTrue(keyboard.key(HardwareKey(key,true,1,repeated=true),options))
            assertTrue(up(key))
            assertEquals(listOf(0xffe3,32,-32,-0xffe3),events)
        }
    }

    @Test fun typingOrShortcutDuringCapsHoldCancelsTheStandaloneSourceSwitch() {
        down(KEYCODE_CAPS_LOCK)
        keyboard.text("x")
        up(KEYCODE_CAPS_LOCK)
        down(KEYCODE_CAPS_LOCK)
        down(KEYCODE_COPY)
        up(KEYCODE_COPY)
        up(KEYCODE_CAPS_LOCK)
        assertEquals(listOf(120,-120,0xffeb,99,-99,-0xffeb),events)
    }

    @Test fun unrelatedImeCommitClearsPendingPhysicalDeadKey() {
        options = options.copy(translateKeys=true)
        down(KEYCODE_APOSTROPHE,point=Int.MIN_VALUE or '´'.code)
        up(KEYCODE_APOSTROPHE)
        keyboard.text("互")
        down(KEYCODE_E,point='e'.code)
        up(KEYCODE_E)
        assertEquals(listOf(0x1004e92,-0x1004e92,101,-101),events)
    }

    @Test fun twoPhysicalKeyboardsCannotReleaseEachOthersKeys() {
        down(KEYCODE_X, device = 8)
        down(KEYCODE_X, device = 9)
        assertTrue(up(KEYCODE_X, 8))
        assertEquals(listOf(120), events)
        assertTrue(up(KEYCODE_X, 9))
        assertEquals(listOf(120,-120), events)
    }

    @Test fun lostModifierEventsAreReconstructedFromTheChord() {
        down(KEYCODE_TAB, META_META_ON or META_SHIFT_ON)
        up(KEYCODE_TAB)
        assertEquals(listOf(0xffeb,0xffe1,0xff09,-0xffe1,-0xffeb,-0xff09), events)
    }

    @Test fun repeatedBackspaceAndNoOrphanRepeatsAfterFocusLoss() {
        val repeat = HardwareKey(KEYCODE_DEL,true,1,repeated = true)
        assertTrue(down(KEYCODE_DEL))
        assertTrue(keyboard.key(repeat, options))
        keyboard.release()
        assertFalse(keyboard.key(repeat, options))
        assertFalse(up(KEYCODE_DEL))
        assertEquals(listOf(0xff08,0xff08,-0xff08), events)
    }

    @Test fun mapsPhysicalUsOrTranslatedCharacterIncludingDeadKeys() {
        down(KEYCODE_Z, point = 'y'.code)
        up(KEYCODE_Z)
        options = options.copy(translateKeys = true)
        down(KEYCODE_Z, point = 'y'.code)
        up(KEYCODE_Z)
        down(KEYCODE_APOSTROPHE, point = Int.MIN_VALUE or '´'.code)
        up(KEYCODE_APOSTROPHE)
        down(KEYCODE_E, point = 'e'.code)
        up(KEYCODE_E)
        assertEquals(listOf(122,-122,121,-121,233,-233), events)
    }

    @Test fun textSendsUnicodeAndOneReturnPerLineWithoutPasteOrBrokenSurrogates() {
        keyboard.text("互\r\nA\t😀\ud800\u0000")
        assertEquals(listOf(0x1004e92,-0x1004e92,0xff0d,-0xff0d,65,-65,0xff09,-0xff09,0x101f600,-0x101f600), events)
    }

    @Test fun physicalCommandStaysHeldAcrossMultipleKeysIncludingImeText() {
        down(KEYCODE_META_LEFT)
        keyboard.shortcut("Tab")
        keyboard.text("v")
        up(KEYCODE_META_LEFT)
        assertEquals(listOf(0xffeb,0xff09,-0xff09,118,-118,-0xffeb), events)
    }

    @Test fun toolbarIsConsumedByFirstCommitOnlyEvenInsideOneLargeImeBatch() {
        var consumed = 0
        keyboard.onToolbarConsumed = {
            consumed++
            keyboard.toolbar("Cmd",false) // Host clears buttons after the one-shot chord.
        }
        keyboard.toolbar("⌘",true)
        keyboard.text("\u0000")
        assertEquals(0,consumed)
        keyboard.text("AqV")
        keyboard.text("x")
        assertEquals(listOf(0xffeb,97,-97,-0xffeb,113,-113,86,-86,120,-120),events)
        assertEquals(1,consumed)
    }

    @Test fun toolbarAndPhysicalCommandCanOverlapInEitherOrder() {
        for (first in listOf(true,false)) {
            events.clear()
            if (first) keyboard.toolbar("Cmd",true)
            down(KEYCODE_META_LEFT)
            if (!first) keyboard.toolbar("Cmd",true)
            keyboard.toolbar("Shift",true)
            keyboard.text("C")
            keyboard.text("v")
            up(KEYCODE_META_LEFT)
            assertEquals(listOf(0xffeb,0xffe1,99,-99,-0xffe1,118,-118,-0xffeb),events)
        }
    }

    @Test fun toolbarOnlyReleasesItsOwnSymbolAfterHardwareChordOrPointerUp() {
        keyboard.toolbar("Cmd",true)
        down(KEYCODE_META_RIGHT)
        down(KEYCODE_TAB)
        up(KEYCODE_TAB)
        keyboard.toolbar("Opt",true)
        keyboard.finishPointerChord()
        keyboard.finishPointerChord()
        assertTrue(keyboard.hasModifiers())
        up(KEYCODE_META_RIGHT)
        assertFalse(keyboard.hasModifiers())
        assertTrue(keyboard.hasModifiers(META_SHIFT_ON))
        assertEquals(listOf(0xffeb,0xffec,0xff09,-0xffeb,-0xff09,0xffe9,-0xffe9,-0xffec),events)
    }

    @Test fun toolbarAppliesToOneDeleteOrSingleShelfShortcut() {
        keyboard.toolbar("Opt",true)
        keyboard.delete(2,1)
        keyboard.toolbar("Cmd",true)
        keyboard.shortcut("Tab")
        keyboard.text("q")
        assertEquals(listOf(0xffe9,0xff08,-0xff08,-0xffe9,0xff08,-0xff08,0xffff,-0xffff,
            0xffeb,0xff09,-0xff09,-0xffeb,113,-113),events)
    }

    @Test fun pointerOnlyModifiersUseTheKeyboardProfileAndOnlySpanOneClick() {
        options = options.copy(modifierLayout = ModifierLayout.MOC)
        keyboard.beginPointerChord(META_ALT_ON or META_SHIFT_RIGHT_ON,options)
        keyboard.beginPointerChord(META_CTRL_ON,options)
        assertEquals(listOf(0xffe3,0xffe2),events)
        keyboard.finishPointerChord()
        keyboard.finishPointerChord()
        keyboard.beginPointerChord(META_CTRL_ON or META_ALT_ON,options)
        keyboard.finishPointerChord()
        keyboard.beginPointerChord(META_CAPS_LOCK_ON,options)
        keyboard.finishPointerChord()
        assertEquals(listOf(0xffe3,0xffe2,-0xffe2,-0xffe3,0xffeb,0xffe3,-0xffe3,-0xffeb),events)
    }

    @Test fun stalePointerMetaNeverOverridesHeldPhysicalKeysOrExplicitShelf() {
        down(KEYCODE_META_LEFT)
        keyboard.beginPointerChord(META_ALT_ON or META_META_ON,options)
        keyboard.finishPointerChord()
        assertEquals(listOf(0xffeb),events)
        up(KEYCODE_META_LEFT)
        keyboard.toolbar("Shift",true)
        keyboard.beginPointerChord(META_CTRL_ON,options)
        keyboard.finishPointerChord()
        down(KEYCODE_A)
        keyboard.beginPointerChord(META_META_ON,options)
        keyboard.finishPointerChord()
        up(KEYCODE_A)
        assertEquals(listOf(0xffeb,-0xffeb,0xffe1,-0xffe1,97,-97),events)
    }

    @Test fun keyboardCanTakeOverAPointerModifierAndReleaseItInEitherOrder() {
        for (first in listOf(false,true)) {
            events.clear()
            keyboard.beginPointerChord(META_META_RIGHT_ON,options)
            down(KEYCODE_META_RIGHT)
            if (first) {
                keyboard.finishPointerChord()
                assertEquals(listOf(0xffec),events)
            }
            up(KEYCODE_META_RIGHT)
            keyboard.finishPointerChord()
            assertEquals(listOf(0xffec,-0xffec),events)
        }
    }

    @Test fun inferredPointerModifiersCannotLeakIntoTypingOrAcrossFocusChanges() {
        keyboard.beginPointerChord(META_META_ON,options)
        keyboard.text("q")
        keyboard.finishPointerChord()
        keyboard.beginPointerChord(META_SHIFT_ON,options)
        down(KEYCODE_A)
        up(KEYCODE_A)
        keyboard.beginPointerChord(META_CTRL_ON,options)
        keyboard.release()
        keyboard.finishPointerChord()
        assertEquals(listOf(0xffeb,-0xffeb,113,-113,0xffe1,-0xffe1,97,-97,0xffe3,-0xffe3),events)
    }

    @Test fun shortcutsAreValidatedAndNamedMacModifiersIgnoreProfileMappings() {
        options = options.copy(modifierLayout = ModifierLayout.MOC)
        for (label in InputOptions.defaultBindings + InputOptions.defaultShortcuts +
            listOf("⌘+⇧+4", "Ctrl+Opt+Left", "Cmd+Plus", "F24", "PageUp", "Keyboard")
        ) assertTrue(label, InputOptions.validShortcut(label))
        for (label in listOf("", "F0", "F25", "F012", "Cmd++", "Ctrl+Ctrl+C", "⌘+Cmd+Tab", "☠", "Ctrl+Keyboard")) {
            assertFalse(label, InputOptions.validShortcut(label))
        }
        assertTrue(keyboard.shortcut("Ctrl+Opt+Left"))
        assertEquals(listOf(0xffe3,0xffe9,0xff51,-0xff51,-0xffe9,-0xffe3), events)
    }

    @Test fun extendedFunctionKeysNumpadAndNavigation() {
        for (code in listOf(KEYCODE_F12,326,337,KEYCODE_NUMPAD_1,KEYCODE_NUMPAD_ENTER,KEYCODE_MOVE_END)) {
            assertTrue(down(code))
            assertTrue(up(code))
        }
        assertTrue(keyboard.key(HardwareKey(KEYCODE_UNKNOWN,true,scan = 183), options))
        keyboard.release()
        assertEquals(listOf(0xffc9,0xffca,0xffd5,0xffb1,0xff8d,0xff57,0xffca), events.filter { it > 0 })
        assertEquals(events.filter { it > 0 }, events.filter { it < 0 }.map { -it })
    }

    @Test fun systemPowerAndVolumeStayLocal() {
        for (code in listOf(KEYCODE_VOLUME_UP, KEYCODE_VOLUME_DOWN, KEYCODE_POWER, KEYCODE_HOME, KEYCODE_APP_SWITCH)) {
            assertFalse(down(code))
            assertFalse(up(code))
        }
        assertTrue(events.isEmpty())
    }
}
