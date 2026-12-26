package top.qyvega.hu.input

import android.view.MotionEvent.*
import org.junit.Assert.*
import org.junit.Test

class ClassifiedPadGestureTest {
    private val stream = ClassifiedPadGesture()

    @Test fun aSingleSyntheticContactTakesPriorityOverTheRawDeviceSource() {
        for (kind in listOf(CLASSIFICATION_PINCH,CLASSIFICATION_TWO_FINGER_SWIPE)) {
            assertEquals(kind,stream.resolve(3,ACTION_DOWN,1,kind,true))
            assertEquals(kind,stream.resolve(3,ACTION_MOVE,1,kind,true))
            assertEquals(kind,stream.resolve(3,ACTION_UP,1,CLASSIFICATION_NONE,true))
            assertNull(stream.resolve(3,ACTION_DOWN,1,CLASSIFICATION_NONE,true))
        }
    }

    @Test fun classificationMayArriveOnMoveAndNeverAffectsAnotherDevice() {
        assertNull(stream.resolve(3,ACTION_DOWN,1,CLASSIFICATION_NONE,true))
        assertEquals(CLASSIFICATION_PINCH,stream.resolve(3,ACTION_MOVE,1,CLASSIFICATION_PINCH,true))
        assertNull(stream.resolve(8,ACTION_MOVE,1,CLASSIFICATION_NONE,false))
        assertEquals(CLASSIFICATION_PINCH,stream.resolve(3,ACTION_MOVE,1,CLASSIFICATION_NONE,true))
        stream.clear()
        assertNull(stream.resolve(3,ACTION_UP,1,CLASSIFICATION_NONE,true))
    }

    @Test fun aMultiContactCaptureStaysRawThroughTheLastLift() {
        assertNull(stream.resolve(3,ACTION_DOWN,1,CLASSIFICATION_NONE,true))
        assertNull(stream.resolve(3,ACTION_POINTER_DOWN,2,CLASSIFICATION_PINCH,true))
        assertNull(stream.resolve(3,ACTION_MOVE,2,CLASSIFICATION_PINCH,true))
        assertNull(stream.resolve(3,ACTION_POINTER_UP,2,CLASSIFICATION_PINCH,true))
        assertNull(stream.resolve(3,ACTION_UP,1,CLASSIFICATION_PINCH,true))
        assertEquals(CLASSIFICATION_PINCH,stream.resolve(3,ACTION_DOWN,1,CLASSIFICATION_PINCH,true))
    }
}
