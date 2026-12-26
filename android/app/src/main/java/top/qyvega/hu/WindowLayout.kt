package top.qyvega.hu

import android.view.WindowInsets
import kotlin.math.roundToInt

/** The current app window may occupy only one pane of a tablet or folding phone. */
internal data class WindowLayout(val width: Int, val height: Int) {
    val compactLandscape get() = height < 520 && width > height && width >= 320
    val small get() = width < 360
    val iconRail get() = compactLandscape || (width in 680..819 && height >= 520)
    val rail get() = iconRail || width >= 820
    // In a short window editing takes over the full width. Retain full navigation on
    // large tablets only when two complete field groups still fit alongside it.
    val editorRail get() = !iconRail && width >= 990 && height >= 520
    val contentWidth get() = width - when {
        iconRail -> 119
        rail -> 370
        small -> 34
        else -> 52
    }
    val splitForm get() = width - (if (editorRail) 366 else 48) >= 606
    fun splitSettings(fontScale: Float) = height >= 520 && contentWidth >= 720 * fontScale.coerceAtLeast(1f)
    val heroRow get() = compactLandscape || contentWidth >= 450
    val savedColumns get() = when {
        contentWidth >= 740 -> 3
        contentWidth >= 464 -> 2
        else -> 1
    }
}

internal val MainActivity.layoutSize: WindowLayout get() {
    val metrics = windowManager.currentWindowMetrics
    val bounds = metrics.bounds
    val bars = metrics.windowInsets.getInsetsIgnoringVisibility(
        WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout(),
    )
    val density = resources.displayMetrics.density
    return WindowLayout(
        ((bounds.width() - bars.left - bars.right) / density).roundToInt(),
        ((bounds.height() - bars.top - bars.bottom) / density).roundToInt(),
    )
}

internal val MainActivity.compactLandscape get() = layoutSize.compactLandscape
internal val MainActivity.rail get() = layoutSize.rail
internal val MainActivity.splitForm get() = layoutSize.splitForm
