package top.qyvega.hu.input

import kotlin.math.abs
import kotlin.math.hypot
import kotlin.math.ln
import kotlin.math.pow

/** All distances are dp. IDs and contact order can change as fingers are lifted. */
internal data class Contacts(val time: Long, val count: Int, val x: Float, val y: Float, val span: Float = 0f)

internal interface TouchTarget {
    fun move(x: Float, y: Float, relative: Boolean)
    fun button(mask: Int)
    fun wheel(dx: Float, dy: Float)
    fun pinch(from: Contacts, to: Contacts, ratio: Float)
    fun binding(index: Int)
    fun click(mask: Int) {
        button(mask)
        button(0)
    }
}

/**
 * A gesture keeps its maximum finger count until the final lift. For example, the last
 * finger of a two-finger scroll must never become a one-finger click or a drag.
 */
internal class TouchPad(
    private val target: TouchTarget,
    private val slop: Float = 6f,
    private val longPress: Long = 480,
    private val doubleTap: Long = 300,
) {
    enum class BackEdge { LEFT, RIGHT }

    private enum class Mode { PENDING, POINTER, DRAG, SCROLL, PINCH, CANCELLED }
    private var edge: BackEdge? = null
    private var heldMove: Contacts? = null
    private var mode = Mode.PENDING
    private var start: Contacts? = null
    private var last: Contacts? = null
    private var tap: Contacts? = null
    private var options = InputOptions()
    private var secondTap = false
    private var lifted = false
    private val scroll = ScrollMomentum(target)

    fun begin(p: Contacts, settings: InputOptions, backEdge: BackEdge? = null) {
        stopInertia()
        edge = if (p.count == 1) backEdge else null
        heldMove = null
        if (p.count == 1) {
            if (mode == Mode.DRAG) target.button(0)
            lifted = false
            val recent = tap
            secondTap = recent != null && p.time - recent.time in 0..doubleTap &&
                hypot(p.x - recent.x, p.y - recent.y) < 48f
            tap = null
        } else {
            if (lifted || mode == Mode.CANCELLED || start == null) return
            if (mode == Mode.DRAG) {
                target.button(0)
                mode = Mode.CANCELLED
                return
            }
            secondTap = false
        }
        options = settings
        mode = if (p.count in 1..3) Mode.PENDING else Mode.CANCELLED
        last = p
        start = p
    }

    fun move(p: Contacts) {
        val side = edge
        if (side != null) {
            val down = start ?: return
            val dx = if (side == BackEdge.LEFT) p.x - down.x else down.x - p.x
            val dy = abs(p.y - down.y)
            // Android can deliver several MOVE events before it claims a Back
            // swipe with CANCEL. Do not move the Mac pointer or start a drag
            // during that decision. A real tap or drag must still reach the Mac.
            if (p.count == 1 && p.time - down.time < minOf(160L, longPress)) {
                if (hypot(dx, dy) < slop) return
                if (dx >= dy) {
                    heldMove = p
                    return
                }
            }
            releaseEdge()
        }
        applyMotion(p)
    }

    private fun releaseEdge() {
        edge = null
        val move = heldMove
        heldMove = null
        if (move != null) applyMotion(move)
    }

    private fun applyMotion(p: Contacts) {
        val first = start ?: return
        val from = last ?: return
        if (lifted || first.count != p.count || mode == Mode.CANCELLED) return
        val distance = hypot(p.x - first.x, p.y - first.y)
        if (mode == Mode.PENDING) {
            mode = when {
                p.count == 3 -> Mode.PENDING
                p.count == 2 && abs(p.span - first.span) >= maxOf(slop, first.span * .055f) -> Mode.PINCH
                distance < slop -> return
                p.count == 2 -> Mode.SCROLL
                secondTap || !options.trackpad || p.time - first.time >= longPress -> {
                    if (!options.trackpad) target.move(first.x, first.y, false)
                    target.button(1)
                    Mode.DRAG
                }
                else -> Mode.POINTER
            }
        } else if (mode == Mode.SCROLL && abs(p.span - first.span) >= maxOf(slop * 2, first.span * .12f)) {
            mode = Mode.PINCH
        }

        val dx = p.x - from.x
        val dy = p.y - from.y
        when (mode) {
            Mode.POINTER, Mode.DRAG -> if (options.trackpad) {
                val speed = options.speed.coerceIn(.25f, 4f)
                target.move(dx * speed, dy * speed, true)
            } else target.move(p.x, p.y, false)
            Mode.SCROLL -> scroll.move(dx, dy, p.time - from.time)
            Mode.PINCH -> if (from.span > 1 && p.span > 1) target.pinch(from, p, p.span / from.span)
            else -> Unit
        }
        last = p
    }

    fun lift(time: Long, remaining: Int): Boolean {
        if (remaining == 0 && edge != null) releaseEdge()
        val first = start ?: return false
        val end = last ?: return false
        lifted = true
        if (remaining != 0) return false
        start = null
        last = null
        val duration = time - first.time
        when (mode) {
            Mode.PENDING -> when (first.count) {
                1 -> {
                    if (!options.trackpad) target.move(first.x, first.y, false)
                    target.click(if (duration >= longPress) 4 else 1)
                    if (duration < longPress) tap = end.copy(time = time)
                }
                2 -> {
                    if (!options.trackpad) target.move(first.x, first.y, false)
                    target.click(4)
                }
                3 -> {
                    val dx = end.x - first.x
                    val dy = end.y - first.y
                    val extent = maxOf(abs(dx), abs(dy))
                    val binding = when {
                        extent <= slop * 2 && duration < longPress -> 4
                        extent < maxOf(slop * 3, 24f) -> -1
                        abs(dx) > abs(dy) -> if (dx < 0f) 2 else 3
                        else -> if (dy < 0f) 0 else 1
                    }
                    if (binding >= 0) target.binding(binding)
                }
            }
            Mode.DRAG -> target.button(0)
            else -> Unit
        }
        val fling = mode == Mode.SCROLL && scroll.lift(time, end.time)
        mode = Mode.PENDING
        return fling
    }

    fun tick(time: Long): Boolean = scroll.tick(time)
    fun stopInertia() = scroll.stop()

    fun cancel() {
        edge = null
        heldMove = null
        if (mode == Mode.DRAG) target.button(0)
        mode = Mode.CANCELLED
        start = null
        last = null
        tap = null
        stopInertia()
    }
}

/** Keep scroll deltas fractional all the way to the ARD compact scroll packet. */
internal class ScrollMomentum(private val target: TouchTarget, filterCrossAxis: Boolean = false) {
    private var vx = 0f
    private var vy = 0f
    private var inertiaAt = 0L
    private val horizontal = if (filterCrossAxis) MinorAxis() else null
    private val vertical = if (filterCrossAxis) MinorAxis() else null

    fun move(x: Float, y: Float, elapsed: Long) {
        val dx = horizontal?.filter(x, y) ?: x
        val dy = vertical?.filter(y, x) ?: y
        val dt = elapsed.coerceIn(4, 60).toFloat()
        if (dx != 0f || dy != 0f) target.wheel(-dx, -dy)
        // Use elapsed time rather than the number of sensor reports. A stationary
        // contact immediately before lift also needs to decelerate the fling.
        val previous = .4f.pow(dt / 8f)
        vx = (vx * previous - (1 - previous) * dx / dt).coerceIn(-3f, 3f)
        vy = (vy * previous - (1 - previous) * dy / dt).coerceIn(-3f, 3f)
    }

    fun lift(time: Long, end: Long): Boolean {
        if (time - end in 0..74 && hypot(vx, vy) > .12f) inertiaAt = time
        return inertiaAt != 0L
    }

    fun tick(time: Long): Boolean {
        if (inertiaAt == 0L) return false
        val dt = time - inertiaAt
        if (dt <= 0) return true
        if (dt > 100L || hypot(vx, vy) < .025f) {
            stop()
            return false
        }
        val decay = .84f.pow(dt / 16f)
        // Integrate the entire frame interval so 60 Hz and 120 Hz travel equally far.
        val distance = (1f - decay) * DECAY_MS
        target.wheel(vx * distance, vy * distance)
        vx *= decay
        vy *= decay
        inertiaAt = time
        return true
    }

    fun stop() {
        inertiaAt = 0L
        vx = 0f
        vy = 0f
        horizontal?.pending = 0f
        vertical?.pending = 0f
    }

    /** The ARD legacy wheel packet rounds every non-zero axis to at least one line.
     * Cancel tiny alternating sideways noise before estimating fling velocity. A
     * sustained shallow diagonal still accumulates its full travel in 1 dp steps. */
    private class MinorAxis {
        var pending = 0f

        fun filter(delta: Float, other: Float): Float {
            if (delta == 0f) return delta
            if (abs(delta) <= .75f && abs(delta) * 8f < abs(other)) {
                pending += delta
                if (abs(pending) < 1f) return 0f
                val result = pending
                pending = 0f
                return result
            }
            pending = 0f
            return delta
        }
    }

    private companion object {
        val DECAY_MS = -16f / ln(.84f)
    }
}
