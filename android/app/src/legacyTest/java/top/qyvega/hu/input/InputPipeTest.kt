package top.qyvega.hu.input

import org.junit.Assert.*
import org.junit.Test

class InputPipeTest {
    private val sent = mutableListOf<String>()
    private val callbacks = mutableListOf<() -> Unit>()
    private var now = 0L
    private val pipe = InputPipe(clockMs = { now }) { script, done ->
        sent.add(script)
        if (done != null) callbacks.add(done)
    }

    @Test fun grantOnlyOneFreshCopyAcrossPhysicalAndToolbarBatches() {
        var count=100L
        pipe.onCopy={ ++count }
        val cmd=MacKeys.COMMAND
        val c='c'.code
        val x='x'.code
        pipe.keys(listOf(cmd,c,-c,-cmd))
        assertEquals("window.huInput?.('keys',[$cmd,$c,-$c,-$cmd],101)",sent.last())
        pipe.keys(listOf(cmd+1))
        pipe.keys(listOf(x))
        assertEquals("window.huInput?.('keys',[$x],102)",sent.last())
        pipe.keys(listOf(x))
        pipe.keys(listOf(-x))
        pipe.keys(listOf(x,-x))
        assertEquals(103L,count)
        pipe.release()
        pipe.keys(listOf(c,-c))
        assertEquals("window.huInput?.('keys',[$c,-$c])",sent.last())
        assertEquals(103L,count)
    }

    @Test fun modifiedChordsPasteAndPlainTypingDoNotReadClipboardMetadata() {
        pipe.onCopy={ error("unexpected clipboard access") }
        val cmd=MacKeys.COMMAND
        val c='c'.code
        for (modifier in listOf(MacKeys.SHIFT,MacKeys.OPTION,MacKeys.CONTROL)) {
            for (sym in modifier..modifier+1) pipe.keys(listOf(cmd,sym,c,-c,-sym,-cmd))
        }
        pipe.keys(listOf(cmd,118,-118,-cmd))
        pipe.keys(listOf(c,-c,120,-120))
        pipe.onCopy={ 0L }
        pipe.keys(listOf(cmd,c,-c,-cmd))
        assertEquals("window.huInput?.('keys',[$cmd,$c,-$c,-$cmd])",sent.last())
    }

    @Test fun magnifyPreservesTheProductOfSamplesWhenTheViewerIsBusy() {
        pipe.magnify(MagnifyPhase.BEGIN,1.125f)
        pipe.magnify(MagnifyPhase.CHANGE,1.25f)
        repeat(150) { pipe.magnify(MagnifyPhase.CHANGE,1.001f) }
        assertEquals(2,sent.size)
        pipe.magnify(MagnifyPhase.END,1f)
        callbacks.single()()
        assertEquals(4,sent.size)
        assertTrue(sent[0].endsWith("('magnify',1,1.125)"))
        assertTrue(sent[1].endsWith("('magnify',2,1.25)"))
        assertTrue(sent[2].contains("('magnify',2,"))
        val merged = sent[2].substringAfterLast(',').dropLast(1).toDouble()
        assertEquals(Math.pow(1.001,150.0),merged,.00002)
        assertTrue(sent[3].endsWith("('magnify',4,1.0)"))
    }

    @Test fun magnifyCanAdvancePastALateCallbackButCannotBuildAnUnboundedQueue() {
        pipe.magnify(MagnifyPhase.BEGIN,1.125f)
        repeat(100) {
            now = it * 8L
            pipe.magnify(MagnifyPhase.CHANGE,1.002f)
        }
        assertEquals(3,callbacks.size)
        assertEquals(4,sent.size)
        callbacks[1]()
        assertEquals(5,sent.size)
        pipe.magnify(MagnifyPhase.CHANGE,.997f)
        pipe.magnify(MagnifyPhase.END,1f)
        val factors = sent.filter { it.contains("('magnify',2,") }
            .map { it.substringAfterLast(',').dropLast(1).toDouble() }
        assertEquals(Math.pow(1.002,100.0)*.997,factors.reduce(Double::times),.00002)
        assertTrue(sent.last().endsWith("('magnify',4,1.0)"))
        val count = sent.size
        listOf(0,2,3).forEach { callbacks[it]() }
        assertEquals(count,sent.size)
    }

    @Test fun callbacksFromAnOldPinchCannotDrainANewSession() {
        repeat(3) {
            now += 16
            pipe.magnify(MagnifyPhase.CHANGE,1.01f)
        }
        pipe.release()
        pipe.move(0f,0f,false)
        pipe.move(.25f,.5f,false)
        repeat(3) { callbacks[it]() }
        assertEquals(5,sent.size)
        callbacks[3]()
        assertTrue(sent.last().endsWith("('move',0.25,0.5,false)"))
    }

    @Test fun lateWebViewCallbacksRetainIntermediateZoomLevelsAndNeverReplayAfterLift() {
        // A gesture from 200 to 320 units, with 80 ms callback latency.
        val replies = ArrayDeque<Pair<Long,() -> Unit>>()
        var lastOutput = 0L
        var factor = 1.0
        var updates = 0
        val delayed = InputPipe(clockMs = { now }) { command, done ->
            if (command.contains("('magnify',2,")) {
                lastOutput = now
                factor *= command.substringAfterLast(',').dropLast(1).toDouble()
                updates++
            }
            if (done != null) replies.addLast(now + 80 to done)
            assertTrue(replies.size <= 3)
        }
        delayed.magnify(MagnifyPhase.BEGIN,1f)
        for (tick in 0..54) {
            now = tick * 16L
            while (replies.isNotEmpty() && replies.first().first <= now) replies.removeFirst().second()
            if (tick < 48) {
                val span = 200f + tick * 2.5f
                delayed.magnify(MagnifyPhase.CHANGE,(span + 2.5f) / span)
            } else if (tick == 48) delayed.magnify(MagnifyPhase.END,1f)
        }
        assertTrue(replies.isEmpty())
        assertTrue(updates >= 30)
        assertTrue(lastOutput <= 768L)
        assertEquals(1.6,factor,.00001)
    }

    @Test fun cancellationDropsOnlyTheUnsentPinchTail() {
        for (invalid in listOf(Float.NaN,Float.POSITIVE_INFINITY,0f,-1f)) {
            pipe.magnify(MagnifyPhase.CHANGE,invalid)
        }
        pipe.magnify(MagnifyPhase.BEGIN,1.1f)
        pipe.magnify(MagnifyPhase.CHANGE,.98f)
        pipe.magnify(MagnifyPhase.CHANGE,.91f)
        pipe.magnify(MagnifyPhase.CANCEL,1f)
        pipe.release()
        callbacks.single()()
        assertEquals(4,sent.size)
        assertTrue(sent[2].endsWith("('magnify',8,1.0)"))
        assertTrue(sent[3].endsWith("('release')"))
    }

    @Test fun highRateMouseBurstsRetainTheLatestPositionBeforeTheClick() {
        pipe.move(0f,0f,false)
        repeat(1000) { pipe.move((it+1)/1000f,.5f,false) }
        assertEquals(1, sent.size)
        pipe.button(1)
        pipe.button(0)
        callbacks.single()()
        assertEquals(4, sent.size)
        assertTrue(sent[1].endsWith("('move',1.0,0.5,false)"))
        assertTrue(sent[2].endsWith("('button',1)"))
        assertTrue(sent[3].endsWith("('button',0)"))
    }

    @Test fun capturedMouseSumsDeltasAndPreservesKeyOrdering() {
        pipe.move(.125f,.5f,true)
        pipe.move(.25f,-.5f,true)
        pipe.move(.5f,.5f,true)
        pipe.keys(listOf(32,-32))
        assertTrue(sent[1].endsWith("('move',0.75,0.0,true)"))
        assertTrue(sent[2].endsWith("('keys',[32,-32])"))
    }

    @Test fun touchpadScrollCoalescesWithoutLosingFractionalMotionOrReorderingGestures() {
        pipe.wheel(3.5f,-1f)
        repeat(200) { pipe.wheel(.125f,-.5f) }
        assertEquals(1,sent.size)
        callbacks[0]()
        assertEquals(2,sent.size)
        assertTrue(sent[1].endsWith("('wheel',25.0,-100.0)"))
        pipe.wheel(.25f,2.5f)
        pipe.move(.75f,-.5f,true)
        pipe.zoomAtPointer(1.5f)
        callbacks[1]()
        assertEquals(5,sent.size)
        assertTrue(sent[2].endsWith("('wheel',0.25,2.5)"))
        assertTrue(sent[3].endsWith("('move',0.75,-0.5,true)"))
        assertTrue(sent[4].endsWith("('zoomAtPointer',1.5)"))
    }

    @Test fun releaseInvalidatesMoveCallbacksAndRejectsInvalidNumbers() {
        pipe.move(.25f,.5f,true)
        pipe.move(.3f,.75f,true)
        pipe.release()
        pipe.move(.25f,Float.NaN,false)
        pipe.wheel(Float.POSITIVE_INFINITY, 0f)
        pipe.pinch(0f,0f,0f,Float.NaN,1f)
        callbacks.single()()
        assertEquals(2,sent.size)
        assertTrue(sent.last().endsWith("('release')"))
    }
}
