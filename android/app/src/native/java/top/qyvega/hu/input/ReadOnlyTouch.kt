package top.qyvega.hu.input

import android.annotation.SuppressLint
import android.view.InputDevice
import android.view.MotionEvent
import android.view.View
import kotlin.math.hypot

/** View-only inspection has no input target. Keep consuming the gesture
 * if control resumes or a different connection takes over mid-touch. */
internal class ReadOnlyTouch(
    private val geometry: DesktopGeometry,
    private val activeAttempt: () -> Int,
) : View.OnTouchListener {
    private var captured = false
    private var attempt = 0
    private var fingers = 0
    private var x = 0f
    private var y = 0f
    private var span = 0f

    @SuppressLint("ClickableViewAccessibility") // A tap must never click on the remote desktop.
    override fun onTouch(view: View, event: MotionEvent): Boolean {
        val action = event.actionMasked
        if (action == MotionEvent.ACTION_DOWN) {
            attempt = activeAttempt()
            captured = attempt != 0 && event.isFromSource(InputDevice.SOURCE_TOUCHSCREEN)
            fingers = 0
        }
        if (!captured) return false
        if (action == MotionEvent.ACTION_CANCEL || action == MotionEvent.ACTION_UP) {
            captured = false
            return true
        }
        if (attempt == 0 || activeAttempt() != attempt || !geometry.valid) {
            attempt = 0
            return true
        }
        if (event.pointerCount > 2 || action == MotionEvent.ACTION_POINTER_UP) {
            fingers = 0
            return true
        }

        val pair = event.pointerCount == 2
        val cx = (if (pair) (event.x + event.getX(1)) * .5f else event.x) / view.width
        val cy = (if (pair) (event.y + event.getY(1)) * .5f else event.y) / view.height
        val distance = if (pair) hypot(event.x - event.getX(1), event.y - event.getY(1)) else 0f
        if (action == MotionEvent.ACTION_MOVE && fingers == event.pointerCount) {
            val minimum = 8f * view.resources.displayMetrics.density
            val ratio = if (pair && minOf(span, distance) >= minimum) distance / span else 1f
            geometry.pinch(x, y, cx, cy, ratio)
        }
        x = cx
        y = cy
        span = distance
        fingers = event.pointerCount
        return true
    }
}
