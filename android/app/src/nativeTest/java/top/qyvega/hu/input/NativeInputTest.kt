package top.qyvega.hu.input

import org.junit.Assert.*
import org.junit.Test

class NativeInputTest {
    private class Recorder : InputTarget {
        val edges = mutableListOf<Int>()
        val clicks = mutableListOf<Int>()
        val copies = mutableListOf<Long>()
        val gestures = mutableListOf<Triple<Int, Int, Int>>()
        var resume: ((Boolean) -> Unit)? = null
        var failOn: Int? = null
        var keyboardChecks = 0
        var pendingKeyboard = false
        var scrolls = 0
        override fun keys(edges: IntArray): Boolean {
            if (edges.any { it == failOn }) return false
            this.edges.addAll(edges.toList())
            return true
        }
        override fun pointer(x: Int, y: Int, buttons: Int) { clicks.add(buttons) }
        override fun scroll(x: Int, y: Int, dx: Float, dy: Float) { scrolls++ }
        override fun magnify(x: Int, y: Int, phase: Int, ratio: Double) { gestures.add(Triple(x,y,phase)) }
        override fun copy(id: Long, accepted: Boolean) { copies.add(if (accepted) id else -id) }
        override fun beforePaste(resume: (Boolean) -> Unit) { this.resume = resume }
        override fun checkKeyboard() { keyboardChecks++; pendingKeyboard = true }
        override fun cancelKeyboardCheck() { pendingKeyboard = false }
        override fun cursorMoved() = Unit
    }

    private val command = 0xffeb
    private val sink = Recorder()
    private val pipe = InputPipe({ false }).apply {
        geometry.viewport(2160,1440,1.5f)
        geometry.raster(3840,2160)
        target = sink
        onCopy = { 33L }
        begin()
    }

    @Test fun confirmedTextNeverOvertakesPasteOrInheritsShortcutState() {
        assertTrue(pipe.canTypeConfirmed)
        pipe.keys(listOf(command))
        assertFalse(pipe.canTypeConfirmed)
        pipe.keys(listOf(118, -118, -command))
        assertFalse(pipe.canTypeConfirmed)
        checkNotNull(sink.resume)(true)
        assertTrue(pipe.canTypeConfirmed)
        assertEquals(listOf(command, 118, -118, -command), sink.edges)
        pipe.resizing(true)
        assertFalse(pipe.canTypeConfirmed)
        pipe.resizing(false)
        assertTrue(pipe.canTypeConfirmed)
        pipe.button(1)
        assertFalse(pipe.canTypeConfirmed)
        pipe.button(0)
        assertTrue(pipe.canTypeConfirmed)
        pipe.release(deactivate = true)
        assertFalse(pipe.canTypeConfirmed)
    }

    @Test fun deferredImagePasteOrdersSubsequentEdges() {
        val chord = listOf(command,118,-118,99,-99,-command)
        pipe.keys(chord)
        pipe.button(1)
        pipe.button(0)
        assertEquals(listOf(command),sink.edges)
        assertTrue(sink.clicks.isEmpty())
        checkNotNull(sink.resume)(true)
        assertEquals(chord,sink.edges)
        assertEquals(listOf(33L),sink.copies)
        assertEquals(listOf(1,0),sink.clicks)
    }

    @Test fun aSecondPressCancelsTheImeProbeUntilAnotherClickCompletes() {
        pipe.button(1)
        pipe.button(0)
        assertTrue(sink.pendingKeyboard)
        pipe.button(1)
        assertFalse(sink.pendingKeyboard)
        pipe.move(.1f, 0f, true)
        pipe.button(0)
        assertFalse(sink.pendingKeyboard)
        pipe.button(1)
        pipe.button(0)
        assertTrue(sink.pendingKeyboard)
        assertEquals(2, sink.keyboardChecks)
        assertEquals(listOf(1, 0, 1, 1, 0, 1, 0), sink.clicks)
    }

    @Test fun pasteQueueDoesNotExtendOrReviveAStaleImeProbe() {
        pipe.button(1)
        pipe.button(0)
        pipe.keys(listOf(command, 118, -118, -command))
        pipe.button(1)
        assertFalse(sink.pendingKeyboard)
        pipe.button(0)
        pipe.button(4)
        pipe.button(0)
        checkNotNull(sink.resume)(true)
        assertFalse(sink.pendingKeyboard)
        assertEquals(listOf(1, 0, 1, 0, 4, 0), sink.clicks)
    }

    @Test fun resizeKeepsKeyboardAndSkipsClicksUntilTheHeldButtonIsReleased() {
        pipe.keys(listOf(command))
        pipe.resizing(true)
        pipe.move(.1f, .1f, true)
        pipe.button(1)
        assertTrue(pipe.dragging)
        pipe.wheel(0f, 4f)
        pipe.magnify(MagnifyPhase.BEGIN, 1.1f)
        pipe.keys(listOf(99, -99, -command))
        pipe.geometry.raster(1920, 1080)
        pipe.resizing(false)
        pipe.move(.1f, .1f, true)
        pipe.button(3)
        pipe.button(0)
        assertFalse(pipe.dragging)
        assertEquals(listOf(command, 99, -99, -command), sink.edges)
        assertEquals(listOf(33L), sink.copies)
        assertTrue(sink.clicks.isEmpty())
        assertTrue(sink.gestures.isEmpty())
        assertEquals(0, sink.keyboardChecks)
        assertEquals(0, sink.scrolls)
        pipe.button(1)
        pipe.button(0)
        pipe.wheel(0f, 4f)
        assertEquals(listOf(1, 0), sink.clicks)
        assertEquals(1, sink.scrolls)
    }

    @Test fun resizeBetweenPasteAndAckDropsOnlyStalePointerActions() {
        val chord = listOf(command, 118, -118, 99, -99, -command)
        pipe.keys(chord)
        pipe.button(1)
        assertTrue(pipe.dragging)
        pipe.move(.01f, .1f, true)
        pipe.wheel(1f, 4f)
        pipe.resizing(true)
        pipe.resizing(false)
        pipe.button(0)
        pipe.button(4)
        pipe.button(0)
        checkNotNull(sink.resume)(true)
        assertEquals(chord, sink.edges)
        assertEquals(listOf(33L), sink.copies)
        assertEquals(0, sink.scrolls)
        assertEquals(listOf(4, 0), sink.clicks)
    }

    @Test fun resizeReleasesARacingDownWithoutClickOrRepeatedCancel() {
        pipe.button(1)
        pipe.resizing(true)
        pipe.resizing(true)
        pipe.button(0)
        pipe.resizing(false)
        assertEquals(listOf(1, 0), sink.clicks)
        assertEquals(0, sink.keyboardChecks)
        pipe.magnify(MagnifyPhase.BEGIN, 1.01f)
        pipe.resizing(true)
        pipe.resizing(true)
        pipe.resizing(false)
        pipe.magnify(MagnifyPhase.END, 1f)
        assertEquals(listOf(1, 8), sink.gestures.map { it.third })
    }

    @Test fun keyboardScopeStillEndsWhenFocusIsLostDuringResize() {
        pipe.keys(listOf(command))
        pipe.resizing(true)
        pipe.release(deactivate = true)
        pipe.keys(listOf(99, -99))
        pipe.resizing(false)
        pipe.keys(listOf(99, -99))
        pipe.begin()
        pipe.keys(listOf(98, -98))
        assertTrue(sink.copies.isEmpty())
        assertEquals(listOf(command, -command, 98, -98), sink.edges)
    }

    @Test fun focusLossCancelsOldPastesAndReleasesKeys() {
        pipe.keys(listOf(command,118,-118,99,-99,-command))
        pipe.release(deactivate = true)
        pipe.keys(listOf(44,-44))
        pipe.begin()
        checkNotNull(sink.resume)(true)
        assertEquals(listOf(command,-command),sink.edges)
        assertEquals(listOf(-33L),sink.copies)
    }

    @Test fun failedPastePrefixCancelsEveryUndispatchedCopy() {
        sink.failOn = command
        pipe.keys(listOf(command, 118, -118, 99, -99, -command))
        assertNull(sink.resume)
        assertEquals(listOf(-33L), sink.copies)
        assertFalse(99 in sink.edges)
    }

    @Test fun pasteRejectedByTransportReleasesFollowingCopyTickets() {
        pipe.keys(listOf(command, 118))
        pipe.keys(listOf(-118, 99, -99, -command))
        sink.failOn = 118
        val paste = checkNotNull(sink.resume)
        paste(true)
        paste(true)
        assertEquals(listOf(-33L), sink.copies)
        assertFalse(99 in sink.edges)
    }

    @Test fun obsoletePasteCannotSendCopiesToAnotherConnection() {
        pipe.keys(listOf(command, 118, -118, 99, -99, -command))
        val replacement = Recorder()
        pipe.target = replacement
        checkNotNull(sink.resume)(true)
        assertEquals(listOf(-33L), sink.copies)
        assertTrue(replacement.copies.isEmpty())
        assertTrue(replacement.edges.isEmpty())
    }

    @Test fun noTicketCanBeIssuedWithoutAReceiver() {
        pipe.target = null
        pipe.onCopy = { error("unexpected copy") }
        pipe.keys(listOf(command, 99, -99, -command))
    }

    @Test fun letterboxingClampingAndImePan() {
        val geometry = pipe.geometry
        pipe.move(.5f,0f,false)
        pipe.button(1)
        assertTrue(sink.clicks.all { it == 0 })
        pipe.move(1f,.92f,false)
        assertEquals(3839,geometry.remoteX)
        val y = geometry.remoteY
        pipe.inset(.42f)
        assertEquals(y,geometry.remoteY)
        assertTrue(geometry.localY < 1440 * .58f)
        pipe.inset(0f)
        pipe.move(.5f,.5f,false)
        pipe.zoomAtPointer(2f)
        assertEquals(1080f,geometry.localX,.001f)
        assertEquals(720f,geometry.localY,.001f)
        assertEquals(1920,geometry.remoteX)
        assertEquals(1080,geometry.remoteY)
    }

    @Test fun localSplitPreservesPinchFocusEvenWhenOneAxisCannotFit() {
        val g = pipe.geometry
        pipe.move(.95f,.9f,false) // cursor far from the inspected region
        pipe.pinch(.25f,.25f,.25f,.25f,3f)
        val before = checkNotNull(g.bounds)
        val x = g.remoteX
        val y = g.remoteY
        g.viewport(0,0,1.5f)
        assertFalse(g.valid)
        g.viewport(960,1400,1.5f)
        pipe.inset(0f)
        val split = checkNotNull(g.bounds)
        assertEquals(2880f,split.width,.01f)
        assertEquals(-480f,split.left,.01f)
        assertEquals(0f,split.top,.01f)
        assertEquals(x,g.remoteX)
        assertEquals(y,g.remoteY)
        assertEquals(listOf(0),sink.clicks)
        g.viewport(2160,1440,1.5f)
        val after = checkNotNull(g.bounds)
        assertEquals(before.left,after.left,.01f)
        assertEquals(before.top,after.top,.01f)
        pipe.move(.25f,.25f,false)
        assertEquals(960f,g.remoteX.toFloat(),1f)
        assertEquals(440f,g.remoteY.toFloat(),1f)
    }

    @Test fun redialRestoresOnlyTheSameRasterAndKeepsInputInvalidWhileWaiting() {
        val g = pipe.geometry
        g.pinch(.25f,.25f,.25f,.25f,3f)
        val crop = checkNotNull(g.bounds)
        g.suspendRaster()
        g.viewport(1080,720,1.25f)
        g.suspendRaster()
        assertFalse(g.valid)
        assertNull(g.bounds)
        assertEquals(0,g.remoteX)
        val replacement = DesktopGeometry()
        replacement.restore(g.crop())
        replacement.viewport(1080,720,1.25f)
        assertFalse(replacement.valid)
        assertNull(replacement.bounds)
        g.raster(3840,2160)
        replacement.raster(3840,2160)
        assertEquals(g.bounds, replacement.bounds)
        assertEquals(crop.width / 2,checkNotNull(g.bounds).width,.01f)
        assertEquals(crop.left / 2,checkNotNull(g.bounds).left,.01f)
        g.suspendRaster()
        g.raster(1920,1080)
        assertEquals(1080f,checkNotNull(g.bounds).width,.01f)
    }

    @Test fun edgePanSurvivesLocalResizeButNotAReplacementDesktop() {
        val g = pipe.geometry
        pipe.zoomAtPointer(3f)
        pipe.move(2f,2f,true)
        g.viewport(1080,720,1.25f)
        val edge = checkNotNull(g.bounds)
        assertEquals(1080f,edge.left + edge.width,.01f)
        assertEquals(720f,edge.top + edge.height,.01f)
        assertEquals(3839,g.remoteX)
        assertEquals(2159,g.remoteY)
        assertTrue(g.localX < 1080f && g.localY < 720f)
        pipe.inset(.45f)
        assertTrue(g.localY < 720f * .55f)
        pipe.inset(0f)
        g.raster(0,0)
        g.raster(3840,2160)
        val fit = checkNotNull(g.bounds)
        assertEquals(1080f,fit.width,.01f)
        assertEquals(0f,fit.left,.01f)
        assertEquals(56.25f,fit.top,.01f)
    }

    @Test fun anchoredGesturesEndOnceOnRotation() {
        pipe.magnify(MagnifyPhase.BEGIN,1.12f)
        pipe.move(.05f,.05f,true)
        pipe.magnify(MagnifyPhase.CHANGE,1.02f)
        pipe.resized()
        pipe.magnify(MagnifyPhase.END,1f)
        assertEquals(listOf(1,2,8),sink.gestures.map { it.third })
        assertTrue(sink.gestures.all { it.first == 1920 && it.second == 1080 })
    }

    @Test fun overflowReleasesKeysAndDropsOldActions() {
        pipe.keys(listOf(command,118))
        val paste = checkNotNull(sink.resume)
        repeat(5) { pipe.keys(List(1024) { if (it % 2 == 0) 65 else -65 }) }
        paste(true)
        assertEquals(listOf(command,-command),sink.edges)
    }
}
