package top.qyvega.hu.input

import org.junit.Assert.*
import org.junit.Test

class InputPipeTest {
    private val sent = mutableListOf<String>()
    private val callbacks = mutableListOf<() -> Unit>()
    private val pipe = InputPipe { script, done ->
        sent.add(script)
        if (done != null) callbacks.add(done)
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
