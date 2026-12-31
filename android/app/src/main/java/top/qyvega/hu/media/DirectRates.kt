package top.qyvega.hu.media

import kotlin.math.roundToInt

/** Main-looper diagnostics for the native debug SurfaceView only. A Surface
 * vote is a hint. Neither that vote nor Display.refreshRate counts as a
 * displayed picture. Those are measured separately by SurfaceFlinger. */
internal class DirectRates(val panelVote: Boolean) {
    var requested = 0
        private set
    var voteCount = 0
        private set
    var voteErrors = 0
        private set
    var mode = 0
        private set
    var app = 0
        private set
    var reads = 0
        private set
    var changes = 0
        private set

    private fun milliHz(value: Float?) =
        if (value != null && value in 1f..1_000f) (value * 1000).roundToInt() else 0

    fun vote(panelHz: Float?, apply: (Float) -> Unit) {
        val hz = if (panelVote && panelHz != null && panelHz in 60f..240f) panelHz else 60f
        mode = milliHz(panelHz)
        requested = milliHz(hz)
        voteCount++
        try {
            apply(hz)
        } catch (_: RuntimeException) {
            voteErrors++
        }
    }

    fun read(panelHz: Float?, appHz: Float?) {
        val observed = milliHz(panelHz)
        val assigned = milliHz(appHz)
        val switched = (voteCount > 0 || reads > 0) && observed != mode
        val reassigned = reads > 0 && assigned != app
        if (switched || reassigned) changes++
        mode = observed
        app = assigned
        reads++
    }
}
