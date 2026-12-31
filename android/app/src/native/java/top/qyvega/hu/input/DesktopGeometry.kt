package top.qyvega.hu.input

import top.qyvega.hu.SessionDisplay.Crop
import kotlin.math.min
import kotlin.math.round

/** Coordinates in physical view pixels. Only the local presentation changes
 * during zoom or keyboard animation. The Mac sees the original framebuffer. */
internal data class DesktopBounds(
    val left: Float, val top: Float, val width: Float, val height: Float,
    val viewWidth: Int, val viewHeight: Int, val pixelsWide: Int, val pixelsHigh: Int,
)

internal class DesktopGeometry {
    private var w = 0
    private var h = 0
    private var remoteW = 0
    private var remoteH = 0
    private var suspended: Crop? = null
    private var density = 1f
    private var zoom = 1f
    // Preferred center in desktop fractions. A narrow intermediate layout
    // may clamp an axis; do not turn that temporary limit into a user pan.
    private var centerX = .5f
    private var centerY = .5f
    private var left = 0f
    private var top = 0f
    private var width = 0f
    private var height = 0f
    private var inset = 0f
    private var pan = 0f
    private var x = .5f
    private var y = .5f
    var inside = true
        private set
    val remoteX get() = (x * remoteW).toInt().coerceIn(0, maxOf(0, remoteW - 1))
    val remoteY get() = (y * remoteH).toInt().coerceIn(0, maxOf(0, remoteH - 1))
    val localX get() = left + x * width
    val localY get() = top + y * height - pan
    val valid get() = width > 0 && height > 0
    var bounds: DesktopBounds? = null
        private set
    var present: (DesktopBounds) -> Unit = {}

    fun viewport(viewWidth: Int, viewHeight: Int, scale: Float) {
        if (w == viewWidth && h == viewHeight && density == scale) return
        w = viewWidth
        h = viewHeight
        density = scale
        layout()
    }

    fun crop(): Crop? = if (remoteW > 0 && remoteH > 0)
        Crop(remoteW, remoteH, zoom, centerX, centerY) else suspended

    fun restore(previous: Crop?) {
        check(remoteW == 0 && remoteH == 0)
        suspended = previous
    }

    /** No pixels or usable coordinates while the same session is redialing.
     * Keep only its local framing, including through a failed retry. */
    fun suspendRaster() {
        if (remoteW <= 0 || remoteH <= 0) return
        suspended = crop()
        remoteW = 0
        remoteH = 0
        layout()
    }

    fun raster(pixelsWide: Int, pixelsHigh: Int) {
        val previous = suspended
        if (previous == null && remoteW == pixelsWide && remoteH == pixelsHigh) return
        suspended = null
        remoteW = pixelsWide
        remoteH = pixelsHigh
        if (previous != null && previous.width == remoteW && previous.height == remoteH) {
            zoom = previous.zoom
            centerX = previous.centerX
            centerY = previous.centerY
            layout()
        } else resetZoom()
    }

    val zoomed get() = zoom > 1f

    fun toggleZoom() {
        if (!valid) return
        if (zoomed) resetZoom() else pinch(.5f, .5f, .5f, .5f, 2f)
    }

    private fun resetZoom() {
        zoom = 1f
        centerX = .5f
        centerY = .5f
        layout()
    }

    private fun layout() {
        pan = 0f
        if (w <= 0 || h <= 0 || remoteW <= 0 || remoteH <= 0) {
            bounds = null
            width = 0f
            height = 0f
            return
        }
        val scale = min(w.toFloat() / remoteW, h.toFloat() / remoteH) * zoom
        width = remoteW * scale
        height = remoteH * scale
        left = clampOffset(w * .5f - centerX * width, width, w)
        top = clampOffset(h * .5f - centerY * height, height, h)
        // A two-finger gesture can inspect a region away from the pointer.
        if (inset > 0f) reveal() else publish()
    }

    fun inset(fraction: Float) {
        if (!fraction.isFinite()) return
        val next = fraction.coerceIn(0f, .95f)
        if (inset == next) return
        inset = next
        if (valid) reveal()
    }

    private fun publish() {
        val next = DesktopBounds(left, top - pan, width, height, w, h, remoteW, remoteH)
        if (next == bounds) return
        bounds = next
        present(next)
    }

    private fun clampOffset(offset: Float, size: Float, viewport: Int) =
        if (size <= viewport) (viewport - size) / 2 else offset.coerceIn(viewport - size, 0f)

    private fun reveal() {
        if (zoom > 1f) {
            val margin = min(3f * density, min(w,h) / 2f)
            val cy = top + y * height
            left = clampOffset(left + localX.coerceIn(margin, w - margin) - localX, width, w)
            top = clampOffset(top + cy.coerceIn(margin, h - margin) - cy, height, h)
        }
        val covered = h * inset
        val visible = h - covered
        val margin = min(48f * density, visible * .18f)
        val cy = top + y * height
        val target = when {
            inset <= 0 -> 0f
            zoom == 1f && height <= visible -> top - (visible - height) / 2
            else -> {
                val follow = pan.coerceIn(cy - visible + margin, cy - margin)
                if (zoom == 1f) follow.coerceIn(top, top + (height - visible)) else follow
            }
        }
        pan = round(target.coerceIn(0f, covered))
        publish()
    }

    fun move(dx: Float, dy: Float, relative: Boolean) {
        if (!valid || !dx.isFinite() || !dy.isFinite()) return
        val px = (if (relative) x * width else -left) + dx * w
        val py = (if (relative) y * height else pan - top) + dy * h
        inside = relative || (px in 0f..width && py in 0f..height)
        // 1.0 is just outside the image. Keep the hotspot on the final
        // remote pixel even when panning up to the keyboard's top edge.
        x = (px / width).coerceIn(0f, 1f - .5f / remoteW)
        y = (py / height).coerceIn(0f, 1f - .5f / remoteH)
        if (relative && (zoom > 1f || inset > 0f)) {
            val beforeX = left
            val beforeY = top
            reveal()
            if (left != beforeX) centerX = (w * .5f - left) / width
            if (top != beforeY) centerY = (h * .5f - top) / height
        }
    }

    fun atPointer(ratio: Float) {
        if (valid) pinch(localX / w, localY / h, localX / w, localY / h, ratio)
    }

    fun pinch(x: Float, y: Float, nextX: Float, nextY: Float, ratio: Float) {
        if (!valid || !ratio.isFinite() || ratio <= 0f || !x.isFinite() || !y.isFinite() ||
            !nextX.isFinite() || !nextY.isFinite()) return
        val next = (zoom * ratio).coerceIn(1f, 6f)
        if (next == 1f) {
            if (zoom != 1f) resetZoom()
            return
        }
        val factor = next / zoom
        zoom = next
        width *= factor
        height *= factor
        left = clampOffset(nextX * w - (x * w - left) * factor, width, w)
        top = clampOffset(nextY * h + pan - (y * h + pan - top) * factor, height, h)
        centerX = (w * .5f - left) / width
        centerY = (h * .5f - top) / height
        publish()
    }
}
