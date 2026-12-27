package top.qyvega.hu.media

/**
 * UI-thread gate. Consecutive visible layouts share a handoff, keyed by
 * their first serial. A pan may arrive on every frame. It moves the layer
 * without restarting either fence, and only the latest layout gets an ACK.
 * A hide, surface loss or close invalidates both outstanding callbacks.
 */
internal class VideoPlacement {
    private var first = 0
    private var requested = 0
    private var layoutReady = false
    private var switching = false

    fun request(serial: Int): Boolean {
        require(serial > 0)
        requested = serial
        if (first != 0) return false
        first = serial
        return true
    }

    /** True when a tentative change of layer order needs rolling back. */
    fun cancel(): Boolean {
        val interrupted = switching
        first = 0
        requested = 0
        layoutReady = false
        switching = false
        return interrupted
    }

    fun commit(serial: Int): Boolean {
        if (serial == 0 || first != serial || layoutReady) return false
        layoutReady = true
        return true
    }

    fun beginReveal(hasPicture: Boolean): Int {
        if (!layoutReady || !hasPicture || switching) return 0
        switching = true
        return first
    }

    fun takeVisible(handoff: Int): Int {
        if (!switching || first != handoff) return 0
        val serial = requested
        cancel()
        return serial
    }
}
