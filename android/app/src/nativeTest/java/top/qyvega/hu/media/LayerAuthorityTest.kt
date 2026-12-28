package top.qyvega.hu.media

import org.junit.Assert.*
import org.junit.Test
import top.qyvega.hu.media.LayerAuthority.Target

class LayerAuthorityTest {
    @Test fun holdBeforeTheNewLayerExistsStillHidesTheOldDesktop() {
        assertEquals(Target.CURRENT_AND_RETAINED, LayerAuthority.target(9, 8, 7))
        assertEquals(Target.CURRENT_AND_RETAINED, LayerAuthority.target(9, 9, 8))
        assertEquals(Target.RETAINED, LayerAuthority.target(9, null, 9))
        assertEquals(Target.NONE, LayerAuthority.target(9, null, null))
    }

    @Test fun aQueuedHideCannotTakeDownANewerLayer() {
        assertEquals(Target.RETAINED, LayerAuthority.target(8, 9, 8))
        assertEquals(Target.NONE, LayerAuthority.target(8, 9, null))
        assertEquals(Target.NONE, LayerAuthority.target(8, 10, 9))
    }

    @Test fun freezingRequiresAConfirmedAndAlreadyVisibleFrame() {
        assertEquals(Target.FREEZE_CURRENT, LayerAuthority.target(8, 8, null, 8, true))
        assertEquals(Target.CURRENT_AND_RETAINED, LayerAuthority.target(8, 8, null, 8, false))
        assertEquals(Target.RESTORE_RETAINED, LayerAuthority.target(9, 9, 8, 8, false, true))
        assertEquals(Target.CURRENT_AND_RETAINED, LayerAuthority.target(9, 9, 8, 8, true, true))
        assertEquals(Target.NONE, LayerAuthority.target(8, 9, 8, 8, false, true))
        assertEquals(Target.RETAINED, LayerAuthority.target(8, 9, 8, null, false, true))
        assertEquals(Target.CURRENT_AND_RETAINED, LayerAuthority.target(9, 9, 8, null, true, true))
    }

    @Test fun resumeNeedsAnotherSubmissionAndUsesItsOwnSerial() {
        val layer = LayerAuthority()
        assertEquals(0, layer.commit)
        assertTrue(layer.submit(41))
        assertFalse(layer.submit(42))
        assertEquals(42, layer.commit)
        layer.withdraw()
        assertEquals(0, layer.commit)
        assertTrue(layer.submit(43))
        assertEquals(43, layer.commit)
        assertFalse(layer.submit(44))
    }
}
