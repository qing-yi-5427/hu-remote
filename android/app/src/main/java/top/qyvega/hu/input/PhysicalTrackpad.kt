package top.qyvega.hu.input

import kotlin.math.abs
import kotlin.math.hypot
import kotlin.math.ln

/**
 * Absolute capture exposes hardware contacts. Never interpret an ACTION_DOWN as a click
 * or a pad position as a screen coordinate. Contacts here are normalized to 10 dp per mm.
 */
internal class PhysicalTrackpad(
    private val target: TouchTarget,
    private val observe: (String) -> Unit,
    private val shortcut: (String) -> Unit,
    private val localZoom: (Float) -> Unit,
    private val nativeAvailable: () -> Boolean = { false },
    private val magnify: (MagnifyPhase, Float) -> Unit = { _, _ -> },
) {
    private enum class Mode { PENDING, POINTER, PRESSED, DRAG, SCROLL, PINCH, FINISHED }
    private var mode = Mode.FINISHED
    private var first: Contacts? = null
    private var last: Contacts? = null
    private var scrollAnchor: Contacts? = null
    private var scrollDistance = 0f
    private var possiblePinchAt: Long? = null
    private var twoMoved = false
    private var downTime = 0L
    private var lastTap: Contacts? = null
    private var doubleTap = false
    private var lifting = false
    private var hardware = 0
    private var options = InputOptions()
    private val scroll = ScrollMomentum(target, filterCrossAxis = true)
    private var systemScrollAt: Long? = null
    private var activeZoom: TrackpadZoom? = null
    private var pinchRemainder = 0f
    private var pinchTime = 0L
    private var zoomSentAt: Long? = null
    private var zoomDirection = 0
    private var speed = 0f

    fun begin(p: Contacts, settings: InputOptions) {
        stopInertia()
        resetPinch()
        if (p.count == 1) {
            releaseButton()
            val tap = lastTap
            doubleTap = tap != null && p.time - tap.time in 0..280 && hypot(p.x - tap.x, p.y - tap.y) <= 90f
            lastTap = null
            downTime = p.time
            lifting = false
            speed = 0f
            options = settings
        } else {
            if (lifting || mode == Mode.FINISHED || first == null) return
            if (mode == Mode.DRAG) {
                releaseButton()
                mode = Mode.FINISHED
                return
            }
            doubleTap = false
        }
        mode = when {
            hardware != 0 -> Mode.PRESSED
            p.count in 1..4 -> Mode.PENDING
            else -> Mode.FINISHED
        }
        first = p
        last = p
        scrollAnchor = null
        scrollDistance = 0f
        possiblePinchAt = null
        twoMoved = false
        contactNames.getOrNull(p.count - 1)?.let(observe)
    }

    /** Edge events are separate from contacts, including on a single-button clickpad. */
    fun press(mask: Int) {
        if (mask == hardware || first == null || mode == Mode.FINISHED) return
        if (mask != 0) {
            resetPinch()
            if (mode == Mode.DRAG) releaseButton()
            val secondary = first?.count == 2 && mask == 1
            target.button(if (secondary) 4 else mask)
            observe(if (secondary || mask == 4) "pad.right" else "pad.press")
            mode = Mode.PRESSED
        } else {
            target.button(0)
            // A press/release can occur between DOWN and UP. Don't tap the button again.
            mode = Mode.POINTER
        }
        hardware = mask
    }

    // A pending decision keeps the last delivered point so scrolling can catch
    // up without losing any movement while a second finger joins in.
    private fun twoFingerIntent(anchor: Contacts, p: Contacts): Mode {
        val spread = abs(p.span - anchor.span)
        val drift = hypot(p.x - anchor.x, p.y - anchor.y)
        // One leading finger can change the span by twice the midpoint motion.
        // Allow for sensor jitter before concluding the fingers moved apart.
        val opposite = spread > drift * 2f + SLOP
        if (mode == Mode.SCROLL) {
            // Fingers briefly oppose each other during a U-turn. After a
            // sustained scroll, require the midpoint to settle before zooming.
            val settled = drift < SLOP && p.time - anchor.time >= SCROLL_SETTLE_MS
            val threshold = (anchor.span * .09f).coerceIn(18f, 32f)
            if (opposite && spread >= threshold && (scrollDistance < SCROLL_LOCK || settled)) {
                return Mode.PINCH
            }
            if (opposite && drift < SLOP) return Mode.PENDING
            if (drift >= SLOP) scrollAnchor = p
            return Mode.SCROLL
        }

        if (spread >= SLOP || drift >= SLOP) twoMoved = true
        if (spread >= SLOP && spread > drift * 1.45f) {
            // A pinch with one finger held still initially looks like a
            // staggered scroll. Wait only for this ambiguous start.
            val since = possiblePinchAt ?: p.time.also { possiblePinchAt = it }
            if (!opposite && p.time - since < ANCHOR_WAIT_MS) return Mode.PENDING
            if (opposite || spread > drift * 1.8f) {
                val threshold = (anchor.span * .065f).coerceIn(11f, 25f)
                return if (spread >= threshold) Mode.PINCH else Mode.PENDING
            }
        } else {
            possiblePinchAt = null
        }
        return if (drift >= SLOP) Mode.SCROLL else Mode.PENDING
    }

    fun move(p: Contacts, dispatchTime: Long = p.time) {
        val origin = first ?: return
        val from = last ?: return
        if (p.count != origin.count || lifting || mode == Mode.FINISHED) return
        val x = p.x - origin.x
        val y = p.y - origin.y
        val dx = p.x - from.x
        val dy = p.y - from.y
        var pinchSpan = from.span
        if (p.count == 2 && (mode == Mode.PENDING || mode == Mode.SCROLL)) {
            val anchor = scrollAnchor ?: origin
            val intent = twoFingerIntent(anchor, p)
            if (intent == Mode.PENDING) return
            if (intent != mode) {
                mode = intent
                if (mode == Mode.PINCH) {
                    scroll.stop()
                    pinchSpan = anchor.span
                } else {
                    scrollAnchor = p
                    observe(if (abs(x) > abs(y)) "pad.scrollX" else "pad.scrollY")
                }
            }
        }
        if (mode == Mode.PENDING) {
            val distance = hypot(x, y)
            mode = when {
                distance < SLOP -> return
                p.count == 1 && !doubleTap -> {
                    observe("pad.move")
                    Mode.POINTER
                }
                p.count == 1 || p.count == 3 && options.threeFingerDrag -> {
                    observe("pad.drag")
                    target.button(1)
                    Mode.DRAG
                }
                maxOf(abs(x), abs(y)) >= 42f -> {
                    val direction = if (abs(x) > abs(y)) {
                        if (x < 0) 2 else 3
                    } else if (y < 0) 0 else 1
                    binding(direction, p.count)
                    Mode.FINISHED
                }
                else -> Mode.PENDING
            }
        }
        when (mode) {
            Mode.POINTER, Mode.PRESSED, Mode.DRAG -> if (dx != 0f || dy != 0f) {
                // Absolute capture bypasses Android pointer acceleration. A smooth gain curve
                // preserves subpixel aiming and permits traversing a large display in a flick.
                val v = hypot(dx, dy) / (p.time - from.time).coerceIn(3, 50)
                speed = (speed * .6f + .4f * v).coerceIn(0f, 3f)
                val gain = (.56f + speed * .65f) * options.speed.coerceIn(.25f, 4f)
                target.move(dx * gain, dy * gain, true)
            }
            Mode.SCROLL -> {
                scrollDistance += hypot(dx, dy)
                scroll.move(dx, dy, p.time - from.time)
            }
            Mode.PINCH -> if (pinchSpan > 1f && p.span > 1f) pinch(p.span / pinchSpan, dispatchTime, options)
            else -> Unit
        }
        last = p
    }

    fun lift(time: Long, remaining: Int): Boolean {
        val origin = first ?: return false
        val end = last ?: return false
        if (!lifting) resetPinch(cancelled = false)
        lifting = true
        if (mode == Mode.DRAG) {
            releaseButton()
            mode = Mode.FINISHED
        }
        if (remaining > 0) return false
        val fling = mode == Mode.SCROLL && scroll.lift(time, end.time)
        if (mode == Mode.PENDING && time - downTime in 0..270 &&
            hypot(end.x - origin.x, end.y - origin.y) <= SLOP
        ) {
            when (origin.count) {
                1 -> {
                    observe("pad.tap")
                    target.click(1)
                    lastTap = end.copy(time = time)
                }
                2 -> if (!twoMoved) {
                    observe("pad.right")
                    target.click(4)
                }
                3 -> binding(4, 3)
            }
        }
        releaseButton()
        first = null
        last = null
        scrollAnchor = null
        mode = Mode.FINISHED
        return fling
    }

    private fun binding(index: Int, count: Int) {
        observe(if (count == 4) fourFingers[index] else threeFingers[index])
        val label = options.trackpadBindings.getOrNull(index)?.takeIf(InputOptions::validShortcut)
            ?: InputOptions.defaultTrackpadBindings[index]
        shortcut(label)
    }

    fun resetPinch(cancelled: Boolean = true) {
        if (activeZoom == TrackpadZoom.APP) {
            magnify(if (cancelled) MagnifyPhase.CANCEL else MagnifyPhase.END, 1f)
        }
        activeZoom = null
        resetZoomSteps()
    }

    private fun resetZoomSteps() {
        pinchRemainder = 0f
        pinchTime = 0L
        zoomSentAt = null
        zoomDirection = 0
    }

    /** Both raw and system-classified gestures use per-sample scale factors. */
    fun pinch(ratio: Float, time: Long, settings: InputOptions) {
        if (!ratio.isFinite() || ratio <= 0f || ratio == 1f) return
        observe(if (ratio > 1f) "pad.pinchOut" else "pad.pinchIn")
        // Decide once per contact sequence, even if a capability notification
        // arrives mid-gesture. Never mix shortcuts with native magnification.
        val firstDelta = activeZoom == null
        val zoom = activeZoom ?: settings.trackpadZoom.forServer(nativeAvailable())
        activeZoom = zoom
        when (zoom) {
            TrackpadZoom.LOCAL -> return localZoom(ratio)
            TrackpadZoom.OFF -> return
            TrackpadZoom.APP -> return magnify(
                if (firstDelta) MagnifyPhase.BEGIN else MagnifyPhase.CHANGE, ratio
            )
            TrackpadZoom.SHORTCUT -> Unit
        }
        // The Mac app receives discrete shortcuts. Don't flood it with a burst of
        // key chords from one quick spread or replay stale steps after fingers lift.
        if (time - pinchTime !in 0..250) resetZoomSteps()
        pinchTime = time
        pinchRemainder += ln(ratio) / STEP
        if (abs(pinchRemainder) < .99999f) return
        val direction = if (pinchRemainder > 0f) 1 else -1
        val interval = if (direction == zoomDirection) ZOOM_INTERVAL_MS else REVERSE_INTERVAL_MS
        val sent = zoomSentAt
        if (sent != null && time - sent < interval) {
            pinchRemainder = pinchRemainder.coerceIn(-1f, 1f)
            return
        }
        zoomSentAt = time
        zoomDirection = direction
        pinchRemainder = (pinchRemainder - direction) % 1f
        shortcut(if (direction > 0) "Cmd+=" else "Cmd+-")
    }

    /**
     * Without pointer capture Android 14+ can supply classified scroll distances and end
     * the stream with UP. GestureConverter leaves fling physics to the receiving app.
     * These are already scroll deltas, unlike raw contacts which use finger motion.
     */
    fun systemScroll(time: Long, dx: Float, dy: Float, end: Boolean = false): Boolean {
        if (!dx.isFinite() || !dy.isFinite()) return false
        val previous = systemScrollAt
        val elapsed = if (previous == null || time - previous !in 0..120) {
            scroll.stop()
            8L
        } else time - previous
        if (dx != 0f || dy != 0f || !end) {
            scroll.move(-dx, -dy, elapsed)
            systemScrollAt = time
        }
        if (!end) return false
        val fling = scroll.lift(time, systemScrollAt ?: time)
        systemScrollAt = null
        return fling
    }

    fun tick(time: Long): Boolean = scroll.tick(time)
    fun stopInertia() {
        systemScrollAt = null
        scroll.stop()
    }

    private fun releaseButton() {
        if (hardware != 0 || mode == Mode.DRAG) target.button(0)
        hardware = 0
    }

    fun cancelRawContacts() {
        if (first != null) cancel()
    }

    fun cancel() {
        if (first != null) observe("pad.cancel")
        releaseButton()
        first = null
        last = null
        scrollAnchor = null
        mode = Mode.FINISHED
        lastTap = null
        resetPinch()
        stopInertia()
    }

    companion object {
        private const val SLOP = 5f
        private const val SCROLL_LOCK = 18f
        private const val SCROLL_SETTLE_MS = 56L
        private const val ANCHOR_WAIT_MS = 32L
        private const val ZOOM_INTERVAL_MS = 72L
        private const val REVERSE_INTERVAL_MS = 24L
        private val STEP = ln(1.12f)
        private val contactNames = arrayOf("pad.raw.1", "pad.raw.2", "pad.raw.3", "pad.raw.4")
        private val threeFingers = arrayOf("pad.threeUp", "pad.threeDown", "pad.threeLeft", "pad.threeRight", "pad.threeTap")
        private val fourFingers = arrayOf("pad.fourUp", "pad.fourDown", "pad.fourLeft", "pad.fourRight")
    }
}
