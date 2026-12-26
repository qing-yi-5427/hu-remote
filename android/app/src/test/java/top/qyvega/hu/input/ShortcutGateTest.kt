package top.qyvega.hu.input

import android.view.KeyEvent.*
import org.junit.Assert.*
import org.junit.Test

class ShortcutGateTest {
    private val gate = ShortcutGate()
    private fun route(code: Int, down: Boolean, meta: Int = 0, handled: Boolean = true) =
        gate.route(HardwareKey(code,down,meta=meta)) { handled }

    @Test fun unmodifiedTypingAndShiftStayInTheNormalActivity() {
        assertFalse(route(KEYCODE_A, true))
        assertFalse(route(KEYCODE_SHIFT_LEFT, true))
        assertFalse(route(KEYCODE_B, true, META_SHIFT_ON))
        assertFalse(route(KEYCODE_B, false))
        assertFalse(route(KEYCODE_SHIFT_LEFT, false))
    }

    @Test fun commandTabUsesMatchingEdgesEvenWhenMetaIsReleasedFirst() {
        assertTrue(route(KEYCODE_META_LEFT, true))
        assertTrue(route(KEYCODE_TAB, true))
        assertTrue(route(KEYCODE_META_LEFT, false))
        assertTrue(route(KEYCODE_TAB, false))
        assertFalse(route(KEYCODE_TAB, false))
        assertFalse(route(KEYCODE_TAB, true))
    }

    @Test fun uncapturedDownDoesNotStealAReleaseOrOrphanRepeat() {
        assertFalse(route(KEYCODE_1, true, META_CTRL_ON, handled=false))
        assertFalse(route(KEYCODE_1, false, META_CTRL_ON))
        assertFalse(gate.route(HardwareKey(KEYCODE_1,true,meta=META_CTRL_ON,repeated=true)) { true })
    }

    @Test fun standaloneInputSourceKeysUseTheSameBalancedRouteAsRemoteChords() {
        for (code in listOf(KEYCODE_CAPS_LOCK,KEYCODE_SWITCH_CHARSET,KEYCODE_LANGUAGE_SWITCH)) {
            assertTrue(route(code,true))
            assertFalse(route(KEYCODE_A,true))
            assertTrue(route(code,false))
            assertFalse(route(code,false))
        }
    }

    @Test fun navigationVolumeAndPowerAreNeverCaptured() {
        assertTrue(route(KEYCODE_ALT_RIGHT, true))
        for (code in listOf(KEYCODE_BACK, KEYCODE_HOME, KEYCODE_MENU, KEYCODE_APP_SWITCH, KEYCODE_POWER,
            KEYCODE_VOLUME_DOWN, KEYCODE_VOLUME_UP, KEYCODE_VOLUME_MUTE)) {
            assertFalse(route(code, true))
            assertFalse(route(code, false))
        }
    }

    @Test fun deactivationDiscardsAllRememberedOwnership() {
        assertTrue(route(KEYCODE_CTRL_RIGHT, true))
        assertTrue(route(KEYCODE_SPACE, true))
        gate.clear()
        assertFalse(route(KEYCODE_SPACE, false))
        assertFalse(route(KEYCODE_CTRL_RIGHT, false))
        assertFalse(route(KEYCODE_V, true))
    }
}
