package top.qyvega.hu.input

import android.view.KeyEvent.*
import org.junit.Assert.*
import org.junit.Test

class LocalKeysTest {
    private val keys = LocalKeys()
    private val delete = HardwareKey(KEYCODE_DEL,true,device=7)
    private val esc = HardwareKey(KEYCODE_ESCAPE,true,device=7)

    @Test fun aDeleteThatStartsInCompositionCannotRepeatIntoRemoteText() {
        var composing = 2
        fun route(key: HardwareKey) = keys.edit(key,false) {
            if (composing > 0) { composing--; true } else false
        }
        assertTrue(route(delete))
        assertTrue(route(delete.copy(repeated=true)))
        assertEquals(0,composing)
        assertTrue(route(delete.copy(repeated=true)))
        assertFalse(route(delete.copy(device=8)))
        assertTrue(route(delete.copy(down=false)))
        assertFalse(route(delete))
    }

    @Test fun modifiedAndCancelledKeysDoNotModifyLocalComposition() {
        assertFalse(keys.edit(delete,true) { error("Modified chord") })
        assertFalse(keys.edit(delete.copy(cancelled=true),false) { error("Cancelled") })
        assertTrue(keys.edit(esc,false) { true })
        assertTrue(keys.edit(esc.copy(down=false),false) { error("Release") })
        assertFalse(keys.edit(esc.copy(down=false),false) { error("Orphan release") })
    }

    @Test fun holdingAnEscapeChordAfterReleasingCommandNeverExitsCapture() {
        assertFalse(keys.bareEscape(esc,true))
        assertFalse(keys.bareEscape(esc.copy(repeated=true),false))
        assertFalse(keys.bareEscape(esc.copy(down=false),false))
        assertTrue(keys.bareEscape(esc,false))
        assertTrue(keys.bareEscape(esc.copy(repeated=true),false))
        assertFalse(keys.bareEscape(esc.copy(repeated=true),true))
        assertFalse(keys.bareEscape(esc.copy(repeated=true),false))
    }

    @Test fun focusLossDropsLocalOwnershipAndOrphanEscapeRepeats() {
        assertTrue(keys.edit(delete,false) { true })
        assertTrue(keys.bareEscape(esc,false))
        keys.clear()
        assertFalse(keys.bareEscape(esc.copy(repeated=true),false))
        assertFalse(keys.edit(delete.copy(down=false),false) { error("Orphan up") })
    }
}
