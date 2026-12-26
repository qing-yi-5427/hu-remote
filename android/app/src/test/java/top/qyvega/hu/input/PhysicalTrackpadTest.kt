package top.qyvega.hu.input

import org.junit.Assert.*
import org.junit.Test

class PhysicalTrackpadTest {
    private val observed = mutableListOf<String>()
    private val moves = mutableListOf<Pair<Float,Float>>()
    private val buttons = mutableListOf<Int>()
    private val wheel = mutableListOf<Pair<Float,Float>>()
    private val shortcuts = mutableListOf<String>()
    private val zoom = mutableListOf<Float>()
    private val pad = PhysicalTrackpad(object : TouchTarget {
        override fun move(x: Float, y: Float, relative: Boolean) {
            assertTrue("Raw contacts never set the screen position",relative)
            moves.add(x to y)
        }
        override fun button(mask: Int) { buttons.add(mask) }
        override fun wheel(dx: Float, dy: Float) { wheel.add(dx to dy) }
        override fun pinch(from: Contacts, to: Contacts, ratio: Float) = fail("Touchscreen path")
        override fun binding(index: Int) = fail("Touchscreen path")
    }, { observed.add(it) }, { shortcuts.add(it) }, { zoom.add(it) })

    private val defaults = InputOptions(trackpad = false)
    private fun p(n: Int, time: Long, x: Float = 0f, y: Float = 0f, span: Float = 180f) =
        Contacts(time,n,300f + x,250f + y,span)
    private fun down(n: Int, settings: InputOptions = defaults, time: Long = 100) {
        for (i in 1..n) pad.begin(p(i,time),settings)
    }

    @Test fun touchAndLiftAreNotButtonEdgesUntilAnIntentionalTap() {
        down(1)
        assertTrue(buttons.isEmpty())
        pad.move(p(1,110,x=1f))
        pad.lift(175,0)
        down(2,time=200)
        pad.lift(225,1)
        pad.move(p(1,230,x=100f))
        pad.lift(260,0)
        down(1,time=300)
        pad.lift(850,0)
        assertEquals(listOf(1,0,4,0),buttons)
        assertTrue(moves.isEmpty())
        assertTrue(observed.containsAll(listOf("pad.raw.1","pad.raw.2","pad.tap","pad.right")))
    }

    @Test fun clickpadPressAndReleaseDoNotGenerateSyntheticTaps() {
        down(1)
        pad.press(1)
        pad.press(1)
        pad.move(p(1,122,x=20f))
        pad.press(0)
        pad.lift(150,0)
        down(2,time=180)
        pad.press(1)
        pad.press(0)
        pad.lift(220,0)
        assertEquals(listOf(1,0,4,0),buttons)
        assertEquals(1,moves.size)
        assertEquals(0,observed.count { it == "pad.tap" })
    }

    @Test fun relativePointerSpeedKeepsFineAimingAndAllowsLargeFlicks() {
        down(1)
        pad.move(p(1,140,x=6f))
        pad.move(p(1,150,x=60f))
        pad.lift(165,0)
        assertTrue(moves[0].first in 1f..6f)
        assertTrue(moves[1].first > 54f)
        assertTrue(buttons.isEmpty())
        moves.clear()
        down(1, defaults.copy(speed=.25f),time=200)
        pad.move(p(1,240,x=6f))
        assertTrue(moves.single().first in 0f..1.5f)
    }

    @Test fun twoAxesStayFractionalAndScrollNeverBecomesBrowserNavigation() {
        down(2)
        pad.move(p(2,120,x=18.5f,y=-4.25f))
        pad.move(p(2,136,x=38f,y=-12f,span=215f))
        pad.lift(145,1)
        assertTrue(pad.lift(150,0))
        assertEquals(-18.5f to 4.25f,wheel.first())
        assertTrue(pad.tick(166))
        assertEquals(3,wheel.size)
        down(1,time=180)
        assertFalse(pad.tick(195))
        assertTrue(buttons.isEmpty() && shortcuts.isEmpty() && zoom.isEmpty())
        assertTrue("pad.scrollX" in observed)
    }

    @Test fun pinchIsIncrementalAndTheReverseGestureRestoresAppZoom() {
        down(2)
        pad.move(p(2,112,span=191f))
        assertTrue(shortcuts.isEmpty())
        pad.move(p(2,127,span=205f))
        pad.move(p(2,143,span=216f))
        assertEquals(listOf("Cmd+="),shortcuts)
        pad.move(p(2,155,span=180f))
        pad.lift(180,0)
        assertEquals(listOf("Cmd+=","Cmd+-"),shortcuts)
        assertTrue(wheel.isEmpty() && buttons.isEmpty() && moves.isEmpty() && zoom.isEmpty())
        assertTrue(observed.containsAll(listOf("pad.pinchOut","pad.pinchIn")))
    }

    @Test fun aPinchCanStartWithOneMovingFingerOrAfterAnInitialScroll() {
        down(2)
        pad.move(p(2,110,x=3f,span=186f))
        pad.move(p(2,125,x=12f,span=204f))
        pad.lift(150,0)
        assertEquals(listOf("Cmd+="),shortcuts)
        assertTrue(wheel.isEmpty())
        down(2,time=200)
        pad.move(p(2,215,x=6f))
        pad.move(p(2,230,x=8f,span=165f))
        pad.move(p(2,240,x=9f,span=154f))
        assertFalse(pad.lift(260,0))
        assertEquals(listOf("Cmd+=","Cmd+-"),shortcuts)
        assertEquals(listOf(-6f to -0f),wheel)
    }

    @Test fun spreadingAfterALongScrollPicksUpCurrentDistanceWithoutFling() {
        down(2)
        pad.move(p(2,120,x=60f,span=182f))
        pad.move(p(2,140,x=180f,span=187f))
        pad.move(p(2,160,x=183f,span=213f))
        assertFalse(pad.lift(170,0))
        assertFalse(pad.tick(190))
        assertEquals(2,wheel.size)
        assertEquals(listOf("Cmd+="),shortcuts)
        assertTrue("pad.pinchOut" in observed)
    }

    @Test fun twoFingerTranslationWithSmallSpanJitterDoesNotTriggerZoom() {
        down(2)
        repeat(12) { i ->
            pad.move(p(2,115L + 15L * i,y=8f*(i+1),span=180f + (i % 4) * 1.7f))
        }
        pad.lift(305,0)
        assertEquals(12,wheel.size)
        assertTrue(shortcuts.isEmpty() && zoom.isEmpty())
        assertFalse(observed.any { it.startsWith("pad.pinch") })
    }

    @Test fun aPauseBeforeLiftCancelsFlingEvenWhenTheSensorKeepsReporting() {
        down(2)
        pad.move(p(2,120,y=40f))
        repeat(8) { i -> pad.move(p(2,130L + i*10,y=40f)) }
        assertFalse(pad.lift(210,0))
        assertFalse(pad.tick(230))
        assertEquals(1,wheel.size)
    }

    @Test fun classifiedPadPreservesScrollAxisSignsAndFlingStopsOnNextTouch() {
        pad.systemScroll(10,0f,0f)
        pad.systemScroll(18,-7.5f,3.75f)
        pad.systemScroll(26,-15f,7.5f)
        assertTrue(pad.systemScroll(27,0f,0f,end=true))
        assertEquals(listOf(-7.5f to 3.75f,-15f to 7.5f),wheel)
        assertTrue(pad.tick(35))
        assertTrue(wheel.last().first < 0 && wheel.last().second > 0)
        pad.stopInertia()
        assertFalse(pad.tick(44))
        assertTrue(buttons.isEmpty() && moves.isEmpty())
    }

    @Test fun classifiedPadNeedsAGenuineVelocitySampleBeforeItCanFling() {
        assertFalse(pad.systemScroll(10,0f,0f,end=true))
        pad.systemScroll(20,0f,25f)
        assertFalse(pad.systemScroll(140,0f,0f,end=true))
        assertFalse(pad.tick(155))
        assertEquals(listOf(0f to 25f),wheel)
    }

    @Test fun physicalScrollRejectsAlternatingSidewaysJitterIncludingItsFling() {
        down(2)
        repeat(10) { i ->
            pad.move(p(2,110L+i*10,x=if (i%2==0) .4f else 0f,y=(i+1)*8f))
        }
        assertTrue(pad.lift(205,0))
        assertTrue(pad.tick(221))
        assertTrue(wheel.all { it.first == 0f && it.second < 0f })
        assertEquals(11,wheel.size)
    }

    @Test fun aShallowDiagonalKeepsItsNetTravelAndFineHorizontalScrollIsUntouched() {
        repeat(8) { pad.systemScroll(10L+8L*it,8f,.25f) }
        assertEquals(64f,wheel.sumOf { it.first.toDouble() }.toFloat(),0f)
        assertEquals(2f,wheel.sumOf { it.second.toDouble() }.toFloat(),0f)
        pad.stopInertia()
        pad.systemScroll(120,.125f,0f)
        assertEquals(.125f to 0f,wheel.last())
        pad.systemScroll(128,4f,4f)
        assertEquals(4f to 4f,wheel.last())
    }

    @Test fun aLateClassifiedMoveCancelsTheRawPendingTapExactlyOnce() {
        down(1)
        pad.cancelRawContacts()
        pad.systemScroll(110,0f,10f)
        pad.cancelRawContacts()
        assertTrue(pad.systemScroll(115,0f,0f,end=true))
        assertFalse(pad.lift(120,0))
        assertTrue(buttons.isEmpty())
        assertEquals(1,observed.count { it=="pad.cancel" })
    }

    @Test fun scrollMomentumHasTheSameTravelAtSixtyAndOneHundredTwentyHertz() {
        fun distance(frame: Long): Float {
            wheel.clear()
            down(2)
            pad.move(p(2,120,y=20f))
            pad.lift(130,0)
            var time = 130L
            while (time < 450) {
                time += frame
                assertTrue(pad.tick(time))
            }
            pad.cancel()
            return wheel.sumOf { it.second.toDouble() }.toFloat()
        }
        assertEquals(distance(16),distance(8),.001f)
    }

    @Test fun localPinchUsesPointerAnchorEvenWhenScreenUsesDirectTouch() {
        down(2,defaults.copy(trackpadLocalZoom=true))
        pad.move(p(2,120,x=30f,span=270f))
        pad.lift(160,0)
        assertEquals(listOf(1.5f),zoom)
        assertTrue(shortcuts.isEmpty() && buttons.isEmpty() && moves.isEmpty())
    }

    @Test fun cancelledOrSeparatePinchesDoNotAccumulateZoom() {
        pad.pinch(1.10f,10L,defaults)
        pad.resetPinch()
        pad.pinch(1.10f,20L,defaults)
        pad.pinch(1.10f,400L,defaults)
        pad.pinch(Float.NaN,410L,defaults)
        pad.pinch(Float.POSITIVE_INFINITY,420L,defaults)
        pad.pinch(-3f,430L,defaults)
        pad.pinch(0f,440L,defaults)
        assertTrue(shortcuts.isEmpty())
    }

    @Test fun naturalThreeFingerDirectionsAreSentOnceAndIgnoreTrailingContacts() {
        for ((x,y) in listOf(0f to -52f,0f to 52f,-52f to 0f,52f to 0f,0f to 0f)) {
            down(3)
            pad.move(p(3,135,x,y))
            pad.move(p(3,154,x*2,y*2))
            pad.lift(160,2)
            pad.move(p(2,170,span=310f))
            pad.lift(185,1)
            pad.lift(200,0)
        }
        assertEquals(listOf("Ctrl+Up","Ctrl+Down","Ctrl+Right","Ctrl+Left","Keyboard"),shortcuts)
        assertTrue(moves.isEmpty() && wheel.isEmpty() && buttons.isEmpty())
    }

    @Test fun threeFingerDragReleasesOnFirstLiftAndFourFingersSwitchSpaces() {
        val options = defaults.copy(threeFingerDrag=true)
        down(3,options)
        pad.move(p(3,125,x=75f))
        pad.lift(138,2)
        assertEquals(listOf(1,0),buttons)
        pad.lift(150,0)
        down(4,options,180)
        pad.move(p(4,200,x=-52f))
        pad.lift(230,0)
        assertEquals(listOf("Ctrl+Right"),shortcuts)
        assertTrue(observed.containsAll(listOf("pad.raw.3","pad.raw.4","pad.drag","pad.fourLeft")))
        assertEquals(1,moves.size)
        assertEquals(listOf(1,0),buttons)
    }

    @Test fun trackpadBindingsAreIndependentOfScreenBindingsAndValidateLabels() {
        val options = defaults.copy(bindings=listOf("Cmd+T"), trackpadBindings=listOf("Cmd+Z","invalid"))
        for (y in listOf(-55f,55f)) {
            down(3,options)
            pad.move(p(3,120,y=y))
            pad.lift(130,0)
        }
        assertEquals(listOf("Cmd+Z","Ctrl+Down"),shortcuts)
    }

    @Test fun cancelledHardwareAndDoubleTapDragsReleaseExactlyOnce() {
        down(1)
        pad.lift(130,0)
        down(1,time=185)
        pad.move(p(1,214,x=80f))
        pad.cancel()
        pad.cancel()
        pad.lift(255,0)
        down(1,time=300)
        pad.press(1)
        pad.cancel()
        pad.press(0)
        assertEquals(listOf(1,0,1,0,1,0),buttons)
        assertEquals(2,observed.count { it == "pad.cancel" })
    }
}
