package top.qyvega.hu

import org.junit.Assert.*
import org.junit.Test

class WindowFollowTest {
    @Test fun pipHoldAndRestoreNeverRequestTinyBounds() {
        val view = WindowFollow()
        assertEquals(1200L, view.next(1080) { 1200 })
        view.miniature(true)
        assertFalse(view.canAdapt)
        assertEquals(0L, view.next(1200) { error("read PiP bounds") })
        view.miniature(false)
        view.miniature(false)
        assertFalse(view.canAdapt)
        assertEquals(0L, view.next(1200) { 0 })
        assertEquals(0L, view.next(1200) { 1180 })
        assertTrue(view.canAdapt)
        assertEquals(0L, view.next(1200) { assertEquals(1180L, it); it })
        assertEquals(1250L, view.next(1200) { 1250 })
        assertEquals(0L, view.next(1250) { it })
    }

    @Test fun explicitResumeUsesTheRestoredBoundsButNeverThePipWindow() {
        val view = WindowFollow()
        view.miniature(true)
        view.resumeFollowing()
        assertEquals(0L, view.next(1200) { error("read PiP bounds") })
        view.miniature(false)
        assertEquals(0L, view.next(1200) { 1080 })
        view.resumeFollowing()
        assertEquals(1080L, view.next(1200) { assertEquals(1200L, it); 1080 })
        assertTrue(view.canAdapt)
    }

    @Test fun hiddenAndReenteredWindowKeepsItsLastRequestedMode() {
        val view = WindowFollow()
        view.visible = false
        assertEquals(0L, view.next(1200) { error("read hidden bounds") })
        view.miniature(true)
        view.miniature(false)
        view.miniature(true)
        view.visible = true
        assertTrue(view.held)
        view.miniature(false)
        assertEquals(0L, view.next(1200) { 1060 })
        assertEquals(0L, view.next(1200) { 1200 })
        assertEquals(1400L, view.next(1200) { 1400 })
    }
}
