package top.qyvega.hu.input

import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.view.View
import androidx.core.graphics.PathParser
import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.min

/** Keyboard, accessibility and gestures above either native display plane. */
open class PlatformInputView(context: Context) : View(context) {
    internal fun createInputPipe(testing: () -> Boolean) = InputPipe(testing)
    internal fun prepareDiagnostic() = Unit
    internal fun disposeDiagnostic() = Unit
    internal val remoteCursor = RemoteCursor(this)

    override fun onDraw(canvas: Canvas) {
        super.onDraw(canvas)
        remoteCursor.draw(canvas)
    }
}

/** Small cursor-only view updates never trigger a framebuffer upload. */
internal class RemoteCursor(private val view: View) {
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG or Paint.FILTER_BITMAP_FLAG).apply {
        strokeCap = Paint.Cap.ROUND
        strokeJoin = Paint.Join.ROUND
    }
    private val dpi = view.resources.displayMetrics.density
    private var x = 0f
    private var y = 0f
    var visible = false
        set(value) { field = value; view.invalidate() }
    var text = false
        private set
    private var bitmap: Bitmap? = null
    private var hotspotX = 0
    private var hotspotY = 0
    private var shape = POINTERS[0]
    private var path = PathParser.createPathFromPathData(shape.path)

    fun system(id: Int) {
        text = id == 1
        bitmap = null
        val pointer = POINTERS.getOrNull(id) ?: POINTERS[0]
        if (shape != pointer) {
            shape = pointer
            path = PathParser.createPathFromPathData(pointer.path)
        }
        view.invalidate()
    }

    fun custom(width: Int, height: Int, hotX: Int, hotY: Int, bytes: ByteArray) {
        if (width !in 1..256 || height !in 1..256 || bytes.size != width * height * 4)
            return system(0)
        val pixels = IntArray(width * height) { i ->
            val p = 4 * i
            Color.argb(bytes[p + 3].toInt() and 255, bytes[p + 2].toInt() and 255,
                bytes[p + 1].toInt() and 255, bytes[p].toInt() and 255)
        }
        if (pixels.none { Color.alpha(it) > 48 }) return system(0)
        hotspotX = hotX
        hotspotY = hotY
        text = textCursor(width, height, hotX, hotY, pixels)
        bitmap = Bitmap.createBitmap(pixels, width, height, Bitmap.Config.ARGB_8888)
        view.invalidate()
    }

    fun move(desktop: DesktopGeometry) {
        x = desktop.localX
        y = desktop.localY
        view.invalidate()
    }

    fun draw(canvas: Canvas) {
        if (!visible) return
        val picture = bitmap
        val save = canvas.save()
        canvas.translate(x, y)
        if (picture != null) {
            val factor = dpi * min(1f, 30f / maxOf(picture.width, picture.height))
            canvas.scale(factor, factor)
            canvas.drawBitmap(picture, -hotspotX.toFloat(), -hotspotY.toFloat(), paint)
        } else {
            canvas.scale(dpi, dpi)
            canvas.translate(-shape.x.toFloat(), -shape.y.toFloat())
            paint.style = Paint.Style.STROKE
            paint.color = Color.WHITE
            paint.strokeWidth = if (shape.filled) 2.8f else 3.6f
            canvas.drawPath(path, paint)
            paint.color = Color.rgb(17, 17, 17)
            paint.strokeWidth = 1.35f
            paint.style = if (shape.filled) Paint.Style.FILL_AND_STROKE else Paint.Style.STROKE
            canvas.drawPath(path, paint)
        }
        canvas.restoreToCount(save)
    }

    // Restrict I-beam detection to the cursor alpha plane. Never inspect
    // desktop pixels or the contents of the remote document.
    private fun textCursor(w: Int, h: Int, hx: Int, hy: Int, pixels: IntArray): Boolean {
        if (w !in 3..128 || h !in 9..128) return false
        val spans = IntArray(h)
        var top = h
        var bottom = -1
        var left = w
        var right = -1
        for (y in 0 until h) {
            var first = w
            var last = -1
            for (x in 0 until w) {
                if (Color.alpha(pixels[y * w + x]) < 128) continue
                first = min(first, x)
                last = x
            }
            if (last < 0) continue
            spans[y] = last - first + 1
            top = min(top, y)
            bottom = y
            left = min(left, first)
            right = maxOf(right, last)
        }
        val width = right - left + 1
        val height = bottom - top + 1
        if (width < 3 || height < 9 || height < width * 1.45 ||
            abs(hx - (left + right) * .5) > width * .3 || abs(hy - (top + bottom) * .5) > height * .28) return false
        val edge = ceil(height * .24).toInt()
        var head = 0
        var foot = 0
        for (y in top..bottom) {
            val span = spans[y]
            if (span == 0) return false
            if (y < top + edge) head = maxOf(head, span)
            else if (y > bottom - edge) foot = maxOf(foot, span)
            else if (span > width * .65) return false
        }
        return min(head, foot) >= width * .7
    }
}

private class Shape(val x: Int, val y: Int, val path: String) {
    val filled = path.endsWith('Z')
}

// The same twelve ARD cursor shapes and hotspots as android/viewer/input.js.
private val POINTERS = arrayOf(
    Shape(2, 2, "M2 2L2 19L6.4 15L10 22L13.5 20.2L10 13.5L16.5 13.2Z"),
    Shape(12, 12, "M9 3H15 M12 3V21 M9 21H15"),
    Shape(12, 12, "M2 12H22 M12 2V22"),
    Shape(12, 12, "M5 11V8Q5 5 8 6Q9 3 12 5Q15 3 16 6Q19 5 20 9V15L17 20H8L3 13Q2 10 5 11Z"),
    Shape(12, 12, "M6 12L4 6Q4 4 6 4L9 9V3Q10 1 12 3L13 9L15 4Q17 2 18 5L17 10L20 8Q22 8 21 11L18 19L15 21H9L3 15Q1 12 4 11Z"),
    Shape(9, 3, "M8 13V4Q8 1 11 3L12 10Q14 8 16 10Q19 9 20 12V16L17 21H9L3 14Q2 11 5 11Z"),
    Shape(12, 12, "M5 3H19 M5 21H19 M7 3V7L17 17V21 M17 3V7L7 17V21"),
    Shape(12, 12, "M7 8C7 1 18 1 18 8Q18 11 14 13Q12 14 12 16 M12 20V21"),
    Shape(12, 12, "M21 12A9 9 0 1 0 3 12A9 9 0 1 0 21 12 M6 6L18 18"),
    Shape(12, 12, "M2 12H22 M12 2V22 M9 5L12 2L15 5 M9 19L12 22L15 19 M5 9L2 12L5 15 M19 9L22 12L19 15"),
    Shape(12, 12, "M12 3V21 M8 7L12 3L16 7 M8 17L12 21L16 17"),
    Shape(12, 12, "M3 12H21 M7 8L3 12L7 16 M17 8L21 12L17 16"),
)
