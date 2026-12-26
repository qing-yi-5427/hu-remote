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
) {
    private enum class Mode { PENDING, POINTER, PRESSED, DRAG, SCROLL, PINCH, FINISHED }
    private var mode = Mode.FINISHED
    private var first: Contacts? = null
    private var last: Contacts? = null
    private var scrollAnchor: Contacts? = null
    private var downTime = 0L
    private var lastTap: Contacts? = null
    private var doubleTap = false
    private var lifting = false
    private var hardware = 0
    private var options = InputOptions()
    private val scroll = ScrollMomentum(target, filterCrossAxis = true)
    private var systemScrollAt: Long? = null
    private var pinchRemainder = 0f
    private var pinchTime = 0L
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
        contactNames.getOrNull(p.count - 1)?.let(observe)
    }

    /** Edge events are separate from contacts, including on a single-button clickpad. */
    fun press(mask: Int) {
        if (mask == hardware || first == null || mode == Mode.FINISHED) return
        if (mask != 0) {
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

    fun move(p: Contacts) {
        val origin = first ?: return
        val from = last ?: return
        if (p.count != origin.count || lifting || mode == Mode.FINISHED) return
        val x = p.x - origin.x
        val y = p.y - origin.y
        val dx = p.x - from.x
        val dy = p.y - from.y
        var pinchSpan = from.span
        if (mode == Mode.SCROLL) {
            // One finger often lands or starts moving before the other. A first translation
            // must not lock the entire gesture to scrolling. Compare span against recent
            // translation so a pinch is still possible after a long two-finger scroll.
            val anchor = scrollAnchor ?: origin
            val spread = abs(p.span - anchor.span)
            val drift = hypot(p.x - anchor.x, p.y - anchor.y)
            if (spread >= (anchor.span * .06f).coerceIn(10f, 26f) && spread > drift * 1.45f) {
                scroll.stop()
                mode = Mode.PINCH
                pinchSpan = anchor.span
            } else if (drift >= SCROLL_WINDOW && spread < drift * .6f) {
                scrollAnchor = p
            }
        }
        if (mode == Mode.PENDING) {
            val distance = hypot(x, y)
            val spread = abs(p.span - origin.span)
            mode = when {
                p.count == 2 && spread >= (origin.span * .03f).coerceIn(5f, 14f) && spread > distance * 1.2f ->
                    Mode.PINCH
                distance < SLOP -> return
                p.count == 2 -> {
                    if (distance >= SCROLL_WINDOW && spread < distance * .6f) scrollAnchor = p
                    observe(if (abs(x) > abs(y)) "pad.scrollX" else "pad.scrollY")
                    Mode.SCROLL
                }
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
            Mode.SCROLL -> scroll.move(dx, dy, p.time - from.time)
            Mode.PINCH -> if (pinchSpan > 1f && p.span > 1f) pinch(p.span / pinchSpan, p.time, options)
            else -> Unit
        }
        last = p
    }

    fun lift(time: Long, remaining: Int): Boolean {
        val origin = first ?: return false
        val end = last ?: return false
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
                2 -> {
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

    fun resetPinch() {
        pinchRemainder = 0f
        pinchTime = 0L
    }

    /** Both raw and system-classified gestures use per-sample scale factors. */
    fun pinch(ratio: Float, time: Long, settings: InputOptions) {
        if (!ratio.isFinite() || ratio <= 0f || ratio == 1f) return
        observe(if (ratio > 1f) "pad.pinchOut" else "pad.pinchIn")
        if (settings.trackpadLocalZoom) {
            localZoom(ratio)
            return
        }
        // ARD doesn't expose a portable magnification packet. Accumulate small changes on
        // a logarithmic scale so spreading and closing the fingers exactly undo each other.
        if (time - pinchTime !in 0..250) pinchRemainder = 0f
        pinchTime = time
        pinchRemainder += ln(ratio) / STEP
        val steps = (pinchRemainder + if (pinchRemainder < 0) -.00001f else .00001f).toInt()
        pinchRemainder -= steps
        repeat(abs(steps).coerceAtMost(4)) { shortcut(if (steps > 0) "Cmd+=" else "Cmd+-") }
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
        private const val SCROLL_WINDOW = 34f
        private val STEP = ln(1.12f)
        private val contactNames = arrayOf("pad.raw.1", "pad.raw.2", "pad.raw.3", "pad.raw.4")
        private val threeFingers = arrayOf("pad.threeUp", "pad.threeDown", "pad.threeLeft", "pad.threeRight", "pad.threeTap")
        private val fourFingers = arrayOf("pad.fourUp", "pad.fourDown", "pad.fourLeft", "pad.fourRight")
    }
}
