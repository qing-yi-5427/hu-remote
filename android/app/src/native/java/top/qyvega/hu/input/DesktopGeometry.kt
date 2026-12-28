package top.qyvega.hu.input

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
    private var density = 1f
    private var zoom = 1f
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
        resetZoom()
    }

    fun raster(pixelsWide: Int, pixelsHigh: Int) {
        if (remoteW == pixelsWide && remoteH == pixelsHigh) return
        remoteW = pixelsWide
        remoteH = pixelsHigh
        resetZoom()
    }

    private fun resetZoom() {
        zoom = 1f
        pan = 0f
        if (w <= 0 || h <= 0 || remoteW <= 0 || remoteH <= 0) {
            bounds = null
            width = 0f
            height = 0f
            return
        }
        val scale = min(w.toFloat() / remoteW, h.toFloat() / remoteH)
        width = remoteW * scale
        height = remoteH * scale
        left = (w - width) / 2
        top = (h - height) / 2
        reveal()
    }

    fun inset(fraction: Float) {
        if (!fraction.isFinite()) return
        inset = fraction.coerceIn(0f, .95f)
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
        x = (px / width).coerceIn(0f, 1f)
        y = (py / height).coerceIn(0f, 1f)
        if (relative && (zoom > 1f || inset > 0f)) reveal()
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
        publish()
    }
}
