package top.qyvega.hu.input

import android.annotation.TargetApi
import android.os.Build
import android.os.SystemClock
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.MotionEvent.*
import android.view.ViewConfiguration
import android.view.WindowInsets
import kotlin.math.abs
import kotlin.math.hypot

/** Mouse buttons are sent as standard RFB masks. ard-patch remaps them for Apple exactly once. */
internal class RemotePointer(
    private val view: RemoteInputView,
    private val pipe: InputPipe,
) : TouchTarget {
    private val density get() = view.resources.displayMetrics.density
    private val options get() = view.inputOptions
    private val pad = TouchPad(
        this, ViewConfiguration.get(view.context).scaledTouchSlop / density,
        ViewConfiguration.getLongPressTimeout().toLong(), ViewConfiguration.getDoubleTapTimeout().toLong(),
    )
    private var buttons = 0
    private var eventMeta = 0
    private val classification = ClassifiedPadGesture()
    private var sideButtons = 0
    private var lastSide = 0
    private var sideAt = 0L
    private val directions = mutableSetOf<Int>()
    private var heldSince = 0L
    private var previousTick = 0L
    private var centerAt: Long? = null
    private var animationPosted = false
    private val physical = PhysicalTrackpad(
        this, { view.onGestureObserved(it) }, { view.shortcut(it) }, pipe::zoomAtPointer,
        { view.nativeMagnifyAvailable }, pipe::magnify,
    )
    private var padScaleX = 1f
    private var padScaleY = 1f

    override fun move(x: Float, y: Float, relative: Boolean) {
        if (view.width > 0 && view.height > 0) pipe.move(x * density / view.width, y * density / view.height, relative)
    }

    override fun button(mask: Int) {
        if (buttons == mask) return
        if (buttons == 0 && eventMeta != 0 && !view.gestureTest) view.beginPointerChord(eventMeta)
        buttons = mask
        pipe.button(mask)
        if (mask == 0) view.finishPointerChord()
    }

    fun accessibilityClick(): Boolean {
        if (buttons != 0) return false
        pad.stopInertia()
        physical.stopInertia()
        click(1)
        return true
    }

    override fun wheel(dx: Float, dy: Float) {
        val sign = if (options.reverseScroll) -1f else 1f
        pipe.wheel(dx * sign, dy * sign)
    }

    override fun pinch(from: Contacts, to: Contacts, ratio: Float) {
        if (view.width <= 0 || view.height <= 0) return
        val x = density / view.width
        val y = density / view.height
        pipe.pinch(from.x * x, from.y * y, to.x * x, to.y * y, ratio)
    }

    override fun binding(index: Int) {
        val label = options.bindings.getOrNull(index)?.takeIf(InputOptions::validShortcut)
            ?: InputOptions.defaultBindings[index]
        view.shortcut(label)
    }

    fun dispatch(e: MotionEvent, captured: Boolean = false): Boolean {
        eventMeta = e.metaState
        return try { route(e, captured) } finally { eventMeta = 0 }
    }

    private fun route(e: MotionEvent, captured: Boolean): Boolean {
        if (e.actionMasked == ACTION_CANCEL) {
            cancel()
            return true
        }
        if (e.pointerCount == 0 || view.width == 0 || view.height == 0) return false
        val tool = e.getToolType(0)
        val pen = tool == TOOL_TYPE_STYLUS || tool == TOOL_TYPE_ERASER
        // Xiaomi's IIC keyboard and built-in MOUSE | TOUCHPAD can both be non-external.
        // Route by the event source, tool and classification, never InputDevice.isExternal.
        val mouse = captured || tool == TOOL_TYPE_MOUSE || e.isFromSource(InputDevice.SOURCE_MOUSE) ||
            e.isFromSource(InputDevice.SOURCE_MOUSE_RELATIVE)
        val raw = !pen && e.isFromSource(InputDevice.SOURCE_TOUCHPAD) && (captured || !mouse) &&
            e.actionMasked != ACTION_SCROLL
        if (!pen && Build.VERSION.SDK_INT >= 34) {
            // Some OEMs emit a single synthetic point even in absolute capture mode.
            // Multi-contact raw streams keep their ownership through the last lift.
            val kind = classification.resolve(e.deviceId, e.actionMasked, e.pointerCount, e.classification, raw)
            if (kind != null) {
                if (raw) physical.cancelRawContacts()
                if (touchpadGesture(e, kind)) return true
            }
        }
        if (raw) return rawTouchpad(e)
        // AOSP emits a synthetic HOVER_ENTER on returning from a classified swipe.
        // Only new user motion or contact should interrupt the just-started fling.
        if (e.actionMasked != ACTION_HOVER_ENTER && e.actionMasked != ACTION_HOVER_EXIT) physical.stopInertia()
        if (!mouse && !pen && e.actionMasked != ACTION_SCROLL) {
            return view.gestureTest || touch(e)
        }
        pad.stopInertia()
        val action = e.actionMasked
        if (action == ACTION_HOVER_EXIT) return true
        if (action != ACTION_DOWN && action != ACTION_UP && action != ACTION_MOVE &&
            action != ACTION_BUTTON_PRESS && action != ACTION_BUTTON_RELEASE && action != ACTION_SCROLL &&
            action != ACTION_HOVER_ENTER && action != ACTION_HOVER_MOVE
        ) return false
        val relative = captured || e.isFromSource(InputDevice.SOURCE_MOUSE_RELATIVE)
        val padTool = tool == TOOL_TYPE_FINGER
        if (!pen && (action == ACTION_MOVE || action == ACTION_HOVER_MOVE)) {
            view.onGestureObserved(if (padTool) "pad.move" else "mouse.move")
        }
        if (!relative) {
            pipe.move(e.x / view.width, e.y / view.height, false)
        } else if (action == ACTION_MOVE || action == ACTION_HOVER_MOVE) {
            // Captured mouse coordinates are deltas. Batched relative samples cannot be dropped.
            var dx = e.x
            var dy = e.y
            for (i in 0 until e.historySize) {
                dx += e.getHistoricalX(i)
                dy += e.getHistoricalY(i)
            }
            val speed = options.speed.coerceIn(.25f, 4f)
            pipe.move(dx * speed / view.width, dy * speed / view.height, true)
        }
        if (action == ACTION_SCROLL) {
            var dx = e.getAxisValue(AXIS_HSCROLL)
            var dy = -e.getAxisValue(AXIS_VSCROLL)
            if (dx == 0f && dy == 0f) dy = -e.getAxisValue(AXIS_SCROLL)
            if (e.metaState and KeyEvent.META_SHIFT_MASK != 0 && dx == 0f) {
                dx = dy
                dy = 0f
            }
            // Keep fractional detents from high-resolution wheels and precision touchpads.
            view.onGestureObserved(if (!padTool) "mouse.wheel" else if (abs(dx) > abs(dy)) "pad.scrollX" else "pad.scrollY")
            wheel(dx * 45f, dy * 45f)
            return true
        }
        val state = when (action) {
            ACTION_BUTTON_PRESS -> e.buttonState or e.actionButton
            ACTION_BUTTON_RELEASE -> e.buttonState and e.actionButton.inv()
            ACTION_UP -> 0
            else -> e.buttonState
        }
        if (pen) {
            val tip = action == ACTION_MOVE || action == ACTION_DOWN
            if (tip || action == ACTION_UP || action == ACTION_HOVER_MOVE) {
                button(if (!tip) 0 else if (
                    state and (BUTTON_STYLUS_PRIMARY or BUTTON_STYLUS_SECONDARY or BUTTON_SECONDARY) != 0 ||
                    tool == TOOL_TYPE_ERASER
                ) 4 else 1)
            }
            return true
        }
        val sides = state and (BUTTON_BACK or BUTTON_FORWARD)
        val pressed = sides and sideButtons.inv()
        if (pressed and BUTTON_BACK != 0) side(KeyEvent.KEYCODE_BACK, e.eventTime)
        if (pressed and BUTTON_FORWARD != 0) side(KeyEvent.KEYCODE_FORWARD, e.eventTime)
        sideButtons = sides
        val mask = if (action == ACTION_DOWN && state == 0 && !padTool) 1 else buttonMask(state)
        if (mask != 0 && mask != buttons) {
            view.onGestureObserved(if (!padTool) "mouse.press" else if (mask == 4) "pad.right" else "pad.press")
        }
        button(mask)
        return true
    }

    private fun rawTouchpad(e: MotionEvent): Boolean {
        pad.stopInertia()
        if (e.actionMasked == ACTION_DOWN) {
            // Range resolution is hardware units/mm. Some I²C keyboards advertise only a
            // range; estimate from a typical tablet keyboard pad in that case.
            fun units(axis: Int, millimeters: Float): Float {
                val range = e.device?.getMotionRange(axis, InputDevice.SOURCE_TOUCHPAD)
                return when {
                    range == null -> 1f
                    range.resolution > 0 -> 10f / range.resolution
                    range.range > 0 -> 10f * millimeters / range.range
                    else -> 1f
                }
            }
            padScaleX = units(AXIS_X, 120f)
            padScaleY = units(AXIS_Y, 75f)
        }
        fun sample(history: Int = -1): Contacts {
            val n = e.pointerCount
            var x = 0f
            var y = 0f
            var span = 0f
            for (i in 0 until n) {
                val px = (if (history < 0) e.getX(i) else e.getHistoricalX(i, history)) * padScaleX
                val py = (if (history < 0) e.getY(i) else e.getHistoricalY(i, history)) * padScaleY
                if (n == 2 && i == 1) span = hypot(x - px, y - py)
                x += px
                y += py
            }
            val time = if (history < 0) e.eventTime else e.getHistoricalEventTime(history)
            return Contacts(time, n, x / n, y / n, span)
        }
        when (e.actionMasked) {
            ACTION_DOWN, ACTION_POINTER_DOWN -> {
                physical.begin(sample(), options)
                if (e.buttonState != 0) physical.press(buttonMask(e.buttonState))
            }
            ACTION_MOVE -> {
                physical.press(buttonMask(e.buttonState))
                // One sample per display frame is enough for smooth motion, but the
                // intermediate samples are needed to tell pinch from scroll and estimate speed.
                // Historical samples retain their sensor timestamps for recognition and
                // scroll physics, but the Mac would receive every key chord right now.
                val dispatchTime = SystemClock.uptimeMillis()
                for (i in 0 until e.historySize) physical.move(sample(i), dispatchTime)
                physical.move(sample(), dispatchTime)
            }
            ACTION_BUTTON_PRESS -> physical.press(buttonMask(e.buttonState or e.actionButton))
            ACTION_BUTTON_RELEASE -> physical.press(buttonMask(e.buttonState and e.actionButton.inv()))
            ACTION_UP, ACTION_POINTER_UP -> {
                if (e.flags and FLAG_CANCELED != 0) physical.cancel()
                else if (physical.lift(e.eventTime, e.pointerCount - 1)) schedule()
            }
        }
        return true
    }

    /**
     * Modern integrated trackpads can emit synthetic DOWN/MOVE/UP for a scroll or pinch.
     * These are never mouse clicks. Axis values are per sample, not cumulative.
     */
    @TargetApi(34)
    private fun touchpadGesture(e: MotionEvent, kind: Int): Boolean {
        pad.stopInertia()
        if (kind == CLASSIFICATION_PINCH) {
            physical.stopInertia()
            if (e.actionMasked == ACTION_DOWN) physical.resetPinch()
            var scale = 1f
            for (i in 0 until e.historySize) {
                val delta = e.getHistoricalAxisValue(AXIS_GESTURE_PINCH_SCALE_FACTOR, i)
                if (delta > 0f) scale *= delta
            }
            val delta = e.getAxisValue(AXIS_GESTURE_PINCH_SCALE_FACTOR)
            if (delta > 0f) scale *= delta
            physical.pinch(scale, SystemClock.uptimeMillis(), options)
            if (e.actionMasked == ACTION_UP) physical.resetPinch(cancelled = e.flags and FLAG_CANCELED != 0)
        } else {
            physical.resetPinch()
            if (e.actionMasked == ACTION_DOWN) physical.stopInertia()
            for (i in 0 until e.historySize) {
                physical.systemScroll(
                    e.getHistoricalEventTime(i),
                    e.getHistoricalAxisValue(AXIS_GESTURE_SCROLL_X_DISTANCE, i) / density,
                    e.getHistoricalAxisValue(AXIS_GESTURE_SCROLL_Y_DISTANCE, i) / density,
                )
            }
            val dx = e.getAxisValue(AXIS_GESTURE_SCROLL_X_DISTANCE) / density
            val dy = e.getAxisValue(AXIS_GESTURE_SCROLL_Y_DISTANCE) / density
            if (dx != 0f || dy != 0f) {
                view.onGestureObserved(if (abs(dx) > abs(dy)) "pad.scrollX" else "pad.scrollY")
            } else if (e.actionMasked == ACTION_SCROLL && e.historySize == 0) return false // Legacy detent-only events.
            if (physical.systemScroll(e.eventTime, dx, dy, end = e.actionMasked == ACTION_UP)) schedule()
        }
        return true
    }

    /** Android can emit both a button edge and a Back/Forward key for a side button. */
    fun side(code: Int, time: Long) {
        if (code == lastSide && time - sideAt in 0..45) return
        lastSide = code
        sideAt = time
        view.shortcut(if (code == KeyEvent.KEYCODE_BACK) "Cmd+[" else "Cmd+]")
    }

    private val offset = IntArray(2)

    private fun backEdge(e: MotionEvent): TouchPad.BackEdge? {
        if (!e.isFromSource(InputDevice.SOURCE_TOUCHSCREEN)) return null
        val insets = view.rootWindowInsets?.getInsetsIgnoringVisibility(WindowInsets.Type.systemGestures())
            ?: return null
        if (insets.left == 0 && insets.right == 0) return null
        view.getLocationInWindow(offset)
        val x = e.x + offset[0]
        return when {
            insets.left > 0 && x < insets.left -> TouchPad.BackEdge.LEFT
            insets.right > 0 && x >= view.rootView.width - insets.right -> TouchPad.BackEdge.RIGHT
            else -> null
        }
    }

    private fun touch(e: MotionEvent): Boolean {
        fun contacts(): Contacts {
            val n = e.pointerCount
            var x = 0f
            var y = 0f
            for (i in 0 until n) {
                x += e.getX(i)
                y += e.getY(i)
            }
            val span = if (n == 2) hypot(e.x - e.getX(1), e.y - e.getY(1)) / density else 0f
            return Contacts(e.eventTime, n, x / n / density, y / n / density, span)
        }
        when (e.actionMasked) {
            ACTION_DOWN -> pad.begin(contacts(), options, backEdge(e))
            ACTION_POINTER_DOWN -> pad.begin(contacts(), options)
            ACTION_MOVE -> pad.move(contacts())
            ACTION_UP, ACTION_POINTER_UP -> {
                if (pad.lift(e.eventTime, e.pointerCount - 1)) schedule()
            }
            else -> return false
        }
        return true
    }

    fun dpad(key: KeyEvent): Boolean {
        val down = key.action == KeyEvent.ACTION_DOWN
        when (key.keyCode) {
            KeyEvent.KEYCODE_DPAD_UP, KeyEvent.KEYCODE_DPAD_DOWN,
            KeyEvent.KEYCODE_DPAD_LEFT, KeyEvent.KEYCODE_DPAD_RIGHT -> {
                if (down && key.repeatCount == 0) {
                    if (directions.isEmpty()) {
                        heldSince = key.eventTime
                        previousTick = heldSince
                    }
                    directions.add(key.keyCode)
                    advance(10f)
                    schedule()
                } else if (!down) directions.remove(key.keyCode)
            }
            KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_DPAD_CENTER, KeyEvent.KEYCODE_BUTTON_A -> {
                if (down && key.repeatCount == 0) centerAt = key.eventTime
                else if (!down) {
                    val start = centerAt
                    centerAt = null
                    if (start != null && !key.isCanceled) click(if (key.eventTime - start >= 500) 4 else 1)
                }
            }
            else -> return false
        }
        return true
    }

    private fun advance(distance: Float) {
        fun axis(plus: Int, minus: Int) = (if (plus in directions) 1 else 0) - (if (minus in directions) 1 else 0)
        val dx = axis(KeyEvent.KEYCODE_DPAD_RIGHT, KeyEvent.KEYCODE_DPAD_LEFT)
        val dy = axis(KeyEvent.KEYCODE_DPAD_DOWN, KeyEvent.KEYCODE_DPAD_UP)
        val d = distance * options.speed.coerceIn(.25f, 4f)
        move(dx * d, dy * d, true)
    }

    private fun schedule() {
        if (animationPosted) return
        animationPosted = true
        view.postOnAnimation(tick)
    }

    private val tick = Runnable {
        animationPosted = false
        if (view.acceptsInput) {
            val time = SystemClock.uptimeMillis()
            if (directions.isNotEmpty()) {
                if (time - heldSince >= 160) {
                    val velocity = ((time - heldSince) / 900f).coerceIn(.18f, .95f)
                    advance((time - previousTick).coerceIn(0, 48) * velocity)
                }
                previousTick = time
            }
            if (pad.tick(time) || physical.tick(time) || directions.isNotEmpty()) schedule()
        }
    }

    fun cancel() {
        view.removeCallbacks(tick)
        animationPosted = false
        classification.clear()
        pad.cancel()
        physical.cancel()
        directions.clear()
        centerAt = null
        sideButtons = 0
        button(0)
    }

    companion object {
        fun buttonMask(buttons: Int): Int =
            (buttons and BUTTON_PRIMARY) or ((buttons and BUTTON_SECONDARY) shl 1) or
                ((buttons and BUTTON_TERTIARY) shr 1)
    }
}

/** Android may add classification on MOVE or clear it for the matching UP. */
internal class ClassifiedPadGesture {
    private var device: Int? = null
    // A device with no synthetic classification is delivering real raw contacts.
    private var kind: Int? = null

    @TargetApi(34)
    fun resolve(id: Int, action: Int, count: Int, reported: Int, raw: Boolean): Int? {
        if (device == id && (action == ACTION_DOWN || action == ACTION_CANCEL)) clear()
        if (action == ACTION_CANCEL) return null
        if (raw && count > 1) {
            device = id
            kind = null
            return null
        }
        if (raw && device == id && kind == null) {
            if (action == ACTION_UP) clear()
            return null
        }
        val current = when (reported) {
            CLASSIFICATION_PINCH, CLASSIFICATION_TWO_FINGER_SWIPE -> reported
            else -> if (device == id && (action == ACTION_MOVE || action == ACTION_UP)) kind else null
        }
        if (current != null && (action == ACTION_DOWN || action == ACTION_MOVE)) {
            device = id
            kind = current
        }
        if (action == ACTION_UP && device == id) clear()
        return current
    }

    fun clear() {
        device = null
        kind = null
    }
}
