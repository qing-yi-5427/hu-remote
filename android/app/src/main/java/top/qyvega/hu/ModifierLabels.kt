package top.qyvega.hu

import android.graphics.Canvas
import android.graphics.Paint
import android.text.SpannableString
import android.text.Spanned
import android.text.style.ReplacementSpan
import android.text.style.TtsSpan
import top.qyvega.hu.input.ModifierLayout
import kotlin.math.ceil

/** The four separate rings mark the physical Meta key. ⌘ always denotes Mac Command. */
internal class ModifierLabels(private val t: (String) -> String) {
    private val meta = t("四叶键")
    val position = t("小米键盘盖上的四叶键（Meta）位于 Fn 与 Alt 之间。")
    val legend = "Mac   ⌃ Control   ⌘ Command   ⌥ Option"

    fun examples(layout: ModifierLayout): String {
        val key = if (layout.commandKey == "Meta") meta else layout.commandKey
        return t("复制") + " " + key + "+C     " + t("粘贴") + " " + key + "+V"
    }

    fun summary(layout: ModifierLayout): SpannableString {
        // Keep each source → destination together when a narrow row wraps.
        val line = layout.summary.replace("Meta", meta).replace(" → ", "\u00a0→\u00a0")
        return spokenModifiers(line).apply {
            val start = line.indexOf(meta)
            setSpan(FourRings(meta), start, start + meta.length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        }
    }

    fun macResult(chord: String) = spokenModifiers("Mac   $chord")

    private fun spokenModifiers(line: String) = SpannableString(line).apply {
        for ((glyph, name) in listOf('⌃' to "Control", '⌘' to "Command", '⌥' to "Option", '⇧' to "Shift")) {
            val at = line.indexOf(glyph)
            if (at >= 0) setSpan(TtsSpan.TextBuilder(name).build(), at, at + 1, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        }
    }
}

private class FourRings(label: String) : ReplacementSpan() {
    init { setContentDescription(label) }
    private val stroke = Paint(Paint.ANTI_ALIAS_FLAG).apply { style = Paint.Style.STROKE }

    override fun getSize(paint: Paint, text: CharSequence, start: Int, end: Int, fm: Paint.FontMetricsInt?) =
        ceil(paint.textSize * 1.25f + paint.measureText(text, start, end)).toInt()

    override fun draw(canvas: Canvas, text: CharSequence, start: Int, end: Int, x: Float, top: Int,
                      y: Int, bottom: Int, paint: Paint) {
        val em = paint.textSize
        val center = y + (paint.ascent() + paint.descent()) * .5f
        stroke.color = paint.color
        stroke.strokeWidth = em * .09f
        for (i in 0..1) for (j in 0..1) {
            canvas.drawCircle(x + (.24f + i * .52f) * em, center + (j - .5f) * .52f * em, em * .165f, stroke)
        }
        canvas.drawText(text, start, end, x + em * 1.25f, y.toFloat(), paint)
    }
}
