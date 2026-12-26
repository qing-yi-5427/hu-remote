package top.qyvega.hu.input

/**
 * One in-flight asynchronous WebView motion. Keep the newest absolute position, or sum
 * relative and scroll deltas. Flush before a key/button edge or mode change to preserve order
 * without waiting for the next display refresh. Only validated numbers enter the script.
 */
internal class InputPipe(private val evaluate: (String, (() -> Unit)?) -> Unit) {
    private enum class Kind { ABSOLUTE, RELATIVE, WHEEL }
    private data class Motion(val x: Float, val y: Float, val kind: Kind)
    private var waiting = false
    private var generation = 0
    private var pending: Motion? = null

    fun move(x: Float, y: Float, relative: Boolean) =
        motion(x, y, if (relative) Kind.RELATIVE else Kind.ABSOLUTE)

    // Axis reversal can turn an absent axis into -0.0 in the WebView bridge.
    fun wheel(dx: Float, dy: Float) = motion(if (dx==0f) 0f else dx, if (dy==0f) 0f else dy, Kind.WHEEL)

    private fun motion(x: Float, y: Float, kind: Kind) {
        if (!x.isFinite() || !y.isFinite()) return
        val previous = pending
        if (previous != null && previous.kind != kind) flush()
        val next = if (kind != Kind.ABSOLUTE && previous?.kind == kind) {
            Motion(previous.x + x, previous.y + y, kind)
        } else Motion(x, y, kind)
        if (waiting) pending = next else issue(next)
    }

    private fun script(move: Motion) = if (move.kind == Kind.WHEEL) {
        "window.huInput?.('wheel',${move.x},${move.y})"
    } else {
        "window.huInput?.('move',${move.x},${move.y},${move.kind == Kind.RELATIVE})"
    }

    private fun issue(move: Motion) {
        waiting = true
        val sent = generation
        evaluate(script(move)) {
            if (sent == generation) {
                waiting = false
                pending?.let {
                    pending = null
                    issue(it)
                }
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
    fun keys(keys: List<Int>) = edge("'keys',[${keys.joinToString(",")}]")
    fun button(mask: Int) = edge("'button',$mask")

    fun zoomAtPointer(ratio: Float) {
        if (ratio.isFinite() && ratio > 0) edge("'zoomAtPointer',$ratio")
    }

    fun pinch(x: Float, y: Float, nextX: Float, nextY: Float, ratio: Float) {
        if (x.isFinite() && y.isFinite() && nextX.isFinite() && nextY.isFinite() && ratio.isFinite()) {
            edge("'pinch',$x,$y,$nextX,$nextY,$ratio")
        }
    }

    fun release() {
        pending = null
        generation++
        waiting = false
        edge("'release'")
    }
}
