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

    @Test fun backCancellationNeverMovesClicksOrDragsTheDesktop() {
        for (relative in listOf(false, true)) for (side in TouchPad.BackEdge.entries) {
            val x = if (side == TouchPad.BackEdge.LEFT) 2f else 998f
            val inward = if (side == TouchPad.BackEdge.LEFT) 1f else -1f
            pad.begin(Contacts(100,1,x,80f), options.copy(trackpad=relative), side)
            pad.move(Contacts(112,1,x + inward * 8f,81f))
            pad.move(Contacts(138,1,x + inward * 24f,83f))
            pad.move(Contacts(168,1,x + inward * 58f,87f))
            pad.cancel()
            pad.lift(200,0)
        }
        assertTrue(moves.isEmpty() && buttons.isEmpty())
        assertTrue(wheel.isEmpty() && gestures.isEmpty() && zoom.isEmpty())
    }

    @Test fun realEdgeTapAndShortDragStillReachTheDesktop() {
        val direct = options.copy(trackpad=false)
        pad.begin(Contacts(100,1,2f,50f), direct, TouchPad.BackEdge.LEFT)
        pad.move(Contacts(115,1,4f,50f))
        pad.lift(129,0)
        pad.begin(Contacts(500,1,2f,50f), direct, TouchPad.BackEdge.LEFT)
        pad.move(Contacts(522,1,14f,50f))
        pad.move(Contacts(541,1,48f,52f))
        assertEquals(listOf(1,0),buttons)
        pad.lift(559,0)
        assertEquals(listOf(1,0,1,0),buttons)
        assertEquals(listOf(Triple(2f,50f,false),Triple(2f,50f,false),Triple(48f,52f,false)),moves)
    }

    @Test fun verticalAndOutwardMotionStayImmediateAtTheEdge() {
        pad.begin(Contacts(100,1,2f,60f), options, TouchPad.BackEdge.LEFT)
        pad.move(Contacts(110,1,4f,76f))
        assertEquals(Triple(2f,16f,true),moves.single())
        pad.lift(140,0)
        pad.begin(Contacts(170,1,980f,60f), options, TouchPad.BackEdge.RIGHT)
        pad.move(Contacts(183,1,991f,60f))
        assertEquals(Triple(11f,0f,true),moves.last())
        assertTrue(buttons.isEmpty())
    }

    @Test fun unclaimedEdgeMotionKeepsItsDeltaWithoutWaitingForLift() {
        pad.begin(Contacts(100,1,998f,90f), options, TouchPad.BackEdge.RIGHT)
        pad.move(Contacts(130,1,980f,90f))
        pad.move(Contacts(150,1,946f,90f))
        assertTrue(moves.isEmpty())
        pad.move(Contacts(280,1,902f,90f))
        assertEquals(listOf(Triple(-52f,0f,true),Triple(-44f,0f,true)),moves)
        pad.lift(305,0)
        assertTrue(buttons.isEmpty())
    }

    @Test fun secondFingerTakesOverAnUndecidedEdgeSwipe() {
        pad.begin(Contacts(100,1,2f,30f), options, TouchPad.BackEdge.LEFT)
        pad.move(Contacts(116,1,14f,31f))
        pad.begin(Contacts(130,2,52f,30f,80f), options)
        pad.move(Contacts(145,2,52f,48f,80f))
        pad.lift(157,1)
        pad.lift(171,0)
        assertEquals(1,wheel.size)
        assertTrue(moves.isEmpty() && buttons.isEmpty())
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
