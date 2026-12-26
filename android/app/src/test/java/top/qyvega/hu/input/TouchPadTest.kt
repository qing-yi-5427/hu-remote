package top.qyvega.hu.input

import android.view.MotionEvent.*
import org.junit.Assert.*
import org.junit.Test

class TouchPadTest {
    private val buttons = mutableListOf<Int>()
    private val wheel = mutableListOf<Pair<Float,Float>>()
    private val moves = mutableListOf<Triple<Float,Float,Boolean>>()
    private val gestures = mutableListOf<Int>()
    private val zoom = mutableListOf<Float>()
    private val options = InputOptions()
    private val pad = TouchPad(object : TouchTarget {
        override fun move(x: Float, y: Float, relative: Boolean) { moves.add(Triple(x,y,relative)) }
        override fun button(mask: Int) { buttons.add(mask) }
        override fun wheel(dx: Float, dy: Float) { wheel.add(dx to dy) }
        override fun pinch(from: Contacts, to: Contacts, ratio: Float) { zoom.add(ratio) }
        override fun binding(index: Int) { gestures.add(index) }
    })
    private fun begin(n: Int = 1, options: InputOptions = this.options) {
        for (i in 1..n) pad.begin(Contacts(100,i,10f,30f,100f), options)
    }

    @Test fun simpleTapAndLongPressAreLeftAndRightClicks() {
        begin()
        pad.move(Contacts(120,1,12f,33f))
        pad.lift(145,0)
        begin()
        pad.lift(700,0)
        assertEquals(listOf(1,0,4,0), buttons)
        assertTrue(moves.isEmpty())
    }

    @Test fun trackpadMotionMovesByDeltaWithSensitivity() {
        begin(options=options.copy(speed=1.5f))
        pad.move(Contacts(120,1,16f,38f))
        pad.move(Contacts(136,1,18f,36f))
        pad.lift(150,0)
        assertEquals(listOf(Triple(9f,12f,true), Triple(3f,-3f,true)), moves)
        assertTrue(buttons.isEmpty())
    }

    @Test fun directDragStartsAtTouchOriginAndCancelReleasesOnlyOnce() {
        begin(options=options.copy(trackpad=false))
        pad.move(Contacts(110,1,50f,40f))
        pad.cancel()
        pad.cancel()
        pad.lift(130,0)
        assertEquals(listOf(Triple(10f,30f,false), Triple(50f,40f,false)), moves)
        assertEquals(listOf(1,0), buttons)
    }

    @Test fun longPressDragAndDoubleTapDragBothHoldPrimaryButton() {
        begin()
        pad.move(Contacts(700,1,25f,35f))
        pad.lift(850,0)
        pad.begin(Contacts(1000,1,20f,30f),options)
        pad.lift(1070,0)
        pad.begin(Contacts(1150,1,19f,31f),options)
        pad.move(Contacts(1160,1,45f,51f))
        pad.lift(1200,0)
        assertEquals(listOf(1,0,1,0,1,0), buttons)
        assertEquals(2, moves.size)
    }

    @Test fun twoFingerTapLiftingInStagesNeverClicksWithLastFinger() {
        begin(2)
        pad.lift(150,1)
        pad.move(Contacts(160,1,340f,50f))
        pad.lift(180,0)
        assertEquals(listOf(4,0),buttons)
        assertTrue(moves.isEmpty())
    }

    @Test fun touchScrollHasBoundedInertiaAndNewContactStopsIt() {
        begin(2)
        pad.move(Contacts(120,2,20f,60f,101f))
        pad.move(Contacts(136,2,30f,78f,104f))
        pad.lift(150,1)
        assertTrue(pad.lift(155,0))
        assertTrue(pad.tick(171))
        assertTrue(pad.tick(187))
        assertEquals(-10f to -30f, wheel.first())
        assertTrue(wheel[3].second > wheel[2].second)
        assertTrue(wheel[3].second < 0f)
        pad.begin(Contacts(190,1,10f,12f),options)
        assertFalse(pad.tick(202))
        assertTrue(buttons.isEmpty())
    }

    @Test fun pinchIsExclusiveOfTapAndScroll() {
        begin(2)
        pad.move(Contacts(130,2,55f,68f,140f))
        pad.move(Contacts(150,2,55f,68f,210f))
        assertFalse(pad.lift(165,0))
        assertEquals(listOf(1.4f,1.5f),zoom)
        assertTrue(wheel.isEmpty() && buttons.isEmpty())
    }

    @Test fun threeFingerGesturesHaveStableOrderAndCancelFourFingerTouches() {
        for ((x,y) in listOf(10f to -20f,10f to 75f,-30f to 30f,100f to 30f,12f to 29f)) {
            begin(3)
            pad.move(Contacts(120,3,x,y))
            pad.lift(145,2)
            pad.lift(160,1)
            pad.lift(175,0)
        }
        begin(4)
        pad.lift(190,0)
        assertEquals(listOf(0,1,2,3,4),gestures)
        assertTrue(moves.isEmpty() && buttons.isEmpty() && wheel.isEmpty())
    }

    @Test fun mouseOrderingUsesRfbNotTheAlreadySwappedArdBits() {
        assertEquals(1, RemotePointer.buttonMask(BUTTON_PRIMARY))
        assertEquals(4, RemotePointer.buttonMask(BUTTON_SECONDARY))
        assertEquals(2, RemotePointer.buttonMask(BUTTON_TERTIARY))
        assertEquals(7, RemotePointer.buttonMask(BUTTON_PRIMARY or BUTTON_SECONDARY or BUTTON_TERTIARY or BUTTON_BACK))
    }
}
