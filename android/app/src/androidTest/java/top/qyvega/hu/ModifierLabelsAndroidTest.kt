package top.qyvega.hu

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.text.style.ReplacementSpan
import android.text.style.TtsSpan
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import top.qyvega.hu.input.ModifierLayout

@RunWith(AndroidJUnit4::class)
class ModifierLabelsAndroidTest {
    @Test fun physicalMetaLabelAndExamplesFollowTheLayoutInEveryLanguage() {
        val assets = InstrumentationRegistry.getInstrumentation().targetContext.assets
        val phrases = assets.open("strings.tsv").bufferedReader().useLines { lines ->
            lines.map { it.split('\t') }.associateBy { it.first() }
        }
        for (column in 0..7) {
            val labels = ModifierLabels { phrases.getValue(it)[column] }
            val meta = listOf("四叶键", "四葉鍵").getOrNull(column) ?: "Meta"
            for (key in listOf("Meta", "Fn", "Alt")) assertTrue(labels.position.contains(key))
            for (layout in ModifierLayout.entries) {
                val text = labels.summary(layout)
                val span = text.getSpans(0, text.length, ReplacementSpan::class.java).single()
                assertEquals(meta, span.contentDescription)
                assertEquals(meta, text.toString().substring(text.getSpanStart(span), text.getSpanEnd(span)))
                assertEquals(3, text.getSpans(0, text.length, TtsSpan::class.java).size)
                val command = listOf("Ctrl", meta, "Alt")[layout.code.indexOf('m')]
                assertTrue(labels.examples(layout).contains("$command+C"))
                assertTrue(labels.examples(layout).contains("$command+V"))
            }
        }
    }

    @Test fun fourSeparateHollowRingsPrecedeTheNameWithoutACommandCrossbar() {
        val text = ModifierLabels { "Meta" }.summary(ModifierLayout.DEFAULT)
        val span = text.getSpans(0, text.length, ReplacementSpan::class.java).single()
        val paint = Paint().apply { textSize = 100f; color = Color.WHITE }
        val image = Bitmap.createBitmap(100, 120, Bitmap.Config.ARGB_8888)
        try {
            val baseline = (60 - (paint.ascent() + paint.descent()) / 2).toInt()
            span.draw(Canvas(image), text, text.getSpanStart(span), text.getSpanEnd(span), 0f, 0, baseline, 120, paint)
            for (y in listOf(34, 86)) {
                for (x in listOf(24, 76)) {
                    assertEquals(0, Color.alpha(image.getPixel(x, y)))
                    assertTrue(Color.alpha(image.getPixel(x + 16, y)) > 0)
                }
                assertEquals(0, Color.alpha(image.getPixel(50, y)))
            }
        } finally {
            image.recycle()
        }
    }
}
