package top.qyvega.hu

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.drawable.AdaptiveIconDrawable
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import kotlin.math.abs

@RunWith(AndroidJUnit4::class)
class LauncherIconAndroidTest {
    @Test fun visibleMarkHasRoomOnBothSidesInsideTheLauncherMask() {
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        val icon = context.getDrawable(context.applicationInfo.icon) as AdaptiveIconDrawable
        for (size in listOf(72, 144, 288)) {
            val image = Bitmap.createBitmap(size, size, Bitmap.Config.ARGB_8888)
            try {
                icon.setBounds(0, 0, size, size)
                icon.draw(Canvas(image))
                // Ignore transparent mask corners and white background.
                val columns = (0 until size).filter { x ->
                    (0 until size).any { y ->
                        val c = image.getPixel(x, y)
                        Color.alpha(c) > 128 && Color.blue(c) - Color.red(c) > 32
                    }
                }
                assertTrue("The launcher must render the blue mark", columns.isNotEmpty())
                val left = columns.first()
                val right = size - columns.last() - 1
                for (margin in listOf(left, right)) {
                    assertTrue("Unbalanced mark at $size px ($left, $right)", margin in size / 9..size / 5)
                }
                assertTrue(abs(left - right) <= 1 + size / 25)
            } finally {
                image.recycle()
            }
        }
    }
}
