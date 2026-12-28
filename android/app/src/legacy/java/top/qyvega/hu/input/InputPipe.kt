package top.qyvega.hu.input

/**
 * Keep the newest absolute position, sum relative and scroll deltas, and compose zoom
 * factors. Flush before an edge or mode change to preserve order without a frame delay.
 * Only validated numbers enter the script.
 */
internal class InputPipe(
    private val clockMs: () -> Long = { System.nanoTime() / 1_000_000L },
    private val evaluate: (String, (() -> Unit)?) -> Unit,
) {
    private enum class Kind { ABSOLUTE, RELATIVE, WHEEL, MAGNIFY }
    private data class Motion(val x: Float, val y: Float, val kind: Kind)
    private var inFlight = 0
    private var lastMagnifyMs: Long? = null
    private var generation = 0
    private var pending: Motion? = null
    var onCopy: () -> Long = { 0L }
    private val chord = mutableSetOf<Int>()

    fun move(x: Float, y: Float, relative: Boolean) =
        motion(x, y, if (relative) Kind.RELATIVE else Kind.ABSOLUTE)

    // Axis reversal can turn an absent axis into -0.0 in the WebView bridge.
    fun wheel(dx: Float, dy: Float) = motion(if (dx==0f) 0f else dx, if (dy==0f) 0f else dy, Kind.WHEEL)

    private fun motion(x: Float, y: Float, kind: Kind) {
        if (!x.isFinite() || !y.isFinite()) return
        val previous = pending
        if (previous != null && previous.kind != kind) flush()
        pending = when {
            previous?.kind != kind || kind == Kind.ABSOLUTE -> Motion(x, y, kind)
            // Several historical samples may arrive in one MotionEvent.
            kind == Kind.MAGNIFY -> Motion((previous.x * x).coerceIn(.125f, 8f), 0f, kind)
            else -> Motion(previous.x + x, previous.y + y, kind)
        }
        drain()
    }

    private fun script(move: Motion) = when (move.kind) {
        Kind.WHEEL -> "window.huInput?.('wheel',${move.x},${move.y})"
        Kind.MAGNIFY -> "window.huInput?.('magnify',${MagnifyPhase.CHANGE.code},${move.x})"
        else -> "window.huInput?.('move',${move.x},${move.y},${move.kind == Kind.RELATIVE})"
    }

    private fun drain() {
        val move = pending ?: return
        if (move.kind == Kind.MAGNIFY) {
            // Standard framebuffer decoding can delay evaluateJavascript callbacks
            // by many frames. Allow two more ordered samples, at most one per
            // frame while busy. Never enqueue an unbounded tail after lift.
            if (inFlight >= 3) return
            val now = clockMs()
            if (inFlight > 0 && lastMagnifyMs?.let { now - it < 16 } == true) return
            lastMagnifyMs = now
        } else if (inFlight != 0) return
        pending = null
        inFlight++
        val sent = generation
        evaluate(script(move)) {
            if (sent == generation) {
                inFlight--
                drain()
            }
        }
    }

    private fun flush() {
        pending?.let { evaluate(script(it), null) }
        pending = null
    }

    private fun edge(command: String) {
        flush()
        evaluate("window.huInput?.($command)", null)
    }

    fun begin() = edge("'start'")
    fun inset(fraction: Float) = edge("'inset',${fraction.coerceIn(0f, .95f)}")

    // Physical modifiers may arrive in an earlier batch. Register only a
    // fresh plain Cmd+C/X edge, while the Android window still owns focus.
    // The renderer checks the actual shortcut independently before a pull.
    private fun held(left: Int) = left in chord || left + 1 in chord
    fun keys(keys: List<Int>) {
        var issued = 0L
        for (edge in keys) {
            val key = kotlin.math.abs(edge)
            if (key !in MacKeys.SHIFT..(MacKeys.CONTROL + 1) && key !in MacKeys.OPTION..(MacKeys.COMMAND + 1) &&
                key != 'c'.code && key != 'x'.code) continue
            if (edge < 0) chord.remove(key)
            else if (chord.add(key) && issued == 0L && (key == 'c'.code || key == 'x'.code) &&
                held(MacKeys.COMMAND) && !held(MacKeys.CONTROL) && !held(MacKeys.OPTION) && !held(MacKeys.SHIFT)) {
                issued = onCopy()
            }
        }
        val grant = if (issued > 0) ",$issued" else ""
        edge("'keys',[${keys.joinToString(",")}]$grant")
    }
    fun button(mask: Int) = edge("'button',$mask")

    fun magnify(phase: MagnifyPhase, factor: Float) {
        if (!factor.isFinite() || factor <= 0f) return
        if (phase == MagnifyPhase.CHANGE) return motion(factor, 0f, Kind.MAGNIFY)
        lastMagnifyMs = null
        if (phase == MagnifyPhase.CANCEL && pending?.kind == Kind.MAGNIFY) pending = null
        edge("'magnify',${phase.code},$factor")
    }

    fun zoomAtPointer(ratio: Float) {
        if (ratio.isFinite() && ratio > 0) edge("'zoomAtPointer',$ratio")
    }

    fun pinch(x: Float, y: Float, nextX: Float, nextY: Float, ratio: Float) {
        if (x.isFinite() && y.isFinite() && nextX.isFinite() && nextY.isFinite() && ratio.isFinite()) {
            edge("'pinch',$x,$y,$nextX,$nextY,$ratio")
        }
    }

    fun release(@Suppress("UNUSED_PARAMETER") deactivate: Boolean = false) {
        chord.clear()
        pending = null
        generation++
        inFlight = 0
        lastMagnifyMs = null
        edge("'release'")
    }
}
