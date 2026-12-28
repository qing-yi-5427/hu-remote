package top.qyvega.hu.input

import java.util.concurrent.CountDownLatch
import org.json.JSONArray

/** Exercise the same Activity, key events and gesture sequence as the comparison APK. */
class InputAndroidTest : InputCases() {
    private val keys = mutableListOf<Int>()
    private val moves = mutableListOf<List<Int>>()
    private val buttons = mutableListOf<Int>()
    private val wheels = mutableListOf<List<Float>>()
    private val magnify = mutableListOf<Int>()
    private var mask = 0
    private var order: MutableList<Int>? = null

    override fun prepare(loaded: CountDownLatch) {
        view.pipe.target = object : InputTarget {
            override fun keys(edges: IntArray): Boolean {
                keys.addAll(edges.toList())
                order?.addAll(edges.toList())
                return true
            }
            override fun pointer(x: Int, y: Int, buttons: Int) {
                if (mask == buttons) moves.add(listOf(x, y))
                else {
                    mask = buttons
                    this@InputAndroidTest.buttons.add(buttons)
                    order?.add(buttons)
                }
            }
            override fun scroll(x: Int, y: Int, dx: Float, dy: Float) { wheels.add(listOf(dx, dy)) }
            override fun magnify(x: Int, y: Int, phase: Int, ratio: Double) {
                // Compare logical gesture phases. ard_core::gestures separately
                // checks their wire encoding against captured reference bytes.
                if (phase == 1) magnify.add(1)
                if (phase == 4 || phase == 8) magnify.add(phase)
                else if (ratio != 1.0) magnify.add(2)
            }
            override fun copy(id: Long, accepted: Boolean) = Unit
            override fun beforePaste(resume: (Boolean) -> Unit) = resume(true)
            override fun checkKeyboard() = Unit
            override fun cancelKeyboardCheck() = Unit
            override fun cursorMoved() = Unit
        }
        view.post {
            view.pipe.geometry.run {
                viewport(view.width, view.height, view.resources.displayMetrics.density)
                raster(view.width, view.height)
            }
            loaded.countDown()
        }
    }

    override fun dispose() { view.pipe.target = null }

    override fun probe(kind: Probe): String {
        var result = ""
        instrument.runOnMainSync {
            fun MutableList<*>.drain() = JSONArray(this).toString().also { clear() }
            result = when (kind) {
                Probe.READY -> (view.pipe.target != null && view.pipe.geometry.valid).toString()
                Probe.KEYS -> keys.drain()
                Probe.BUTTONS -> buttons.drain()
                Probe.MOVED -> moves.isNotEmpty().toString().also { moves.clear() }
                Probe.RESET_MOVES, Probe.MOVES -> moves.drain()
                Probe.WHEELS -> wheels.drain()
                Probe.VALID_MOVES -> (moves.isNotEmpty() && moves.all { it.all { n -> n >= 0 } }).toString()
                Probe.START_ORDER -> "".also { order = mutableListOf() }
                Probe.ORDER -> checkNotNull(order).drain()
                Probe.STOP_ORDER -> "".also { order = null }
                Probe.SCALE -> (checkNotNull(view.pipe.geometry.bounds).width / view.width).toString().removeSuffix(".0")
                Probe.ENABLE_MAGNIFY, Probe.DISABLE_MAGNIFY -> ""
                Probe.MAGNIFY -> magnify.drain()
                Probe.PENDING -> JSONArray(listOf(keys, buttons, moves, wheels)).toString()
            }
        }
        return result
    }
}
