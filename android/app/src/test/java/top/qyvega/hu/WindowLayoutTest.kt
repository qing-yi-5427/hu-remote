package top.qyvega.hu

import org.junit.Assert.*
import org.junit.Test

class WindowLayoutTest {
    @Test fun settingsShareAScrollPaneOnlyWhenBothColumnsFit() {
        assertTrue(WindowLayout(1180,780).splitSettings(1f))
        assertTrue(WindowLayout(1344,840).splitSettings(1.3f))
        assertFalse(WindowLayout(1180,780).splitSettings(1.3f))
        assertFalse(WindowLayout(950,482).splitSettings(1f))
        assertFalse(WindowLayout(600,960).splitSettings(.85f))
    }

    @Test fun smallPortraitUsesBottomTabsAndOneFormColumn() {
        for (width in listOf(320,360,393,412)) {
            val screen = WindowLayout(width,560)
            assertFalse(screen.rail)
            assertFalse(screen.splitForm)
            assertFalse(screen.heroRow)
            assertEquals(1,screen.savedColumns)
        }
    }

    @Test fun shortWindowsHaveNavigationIconsAndFullWidthEditing() {
        for (width in listOf(480,568,653,654,680,873,960)) {
            val screen = WindowLayout(width,320)
            assertTrue(screen.compactLandscape && screen.rail && screen.iconRail && screen.heroRow)
            assertFalse(screen.editorRail)
            assertEquals(width >= 654,screen.splitForm)
        }
    }

    @Test fun tabletAndSplitScreenFollowUsableWidth() {
        val tablet = WindowLayout(1180,780)
        assertTrue(tablet.rail && tablet.editorRail && tablet.splitForm)
        assertFalse(tablet.iconRail)
        assertEquals(3,tablet.savedColumns)
        val split = WindowLayout(550,780)
        assertFalse(split.rail || split.splitForm)
        assertTrue(split.heroRow)
        assertTrue(WindowLayout(720,780).iconRail)
        assertTrue(WindowLayout(720,780).splitForm)
    }

    @Test fun squareSplitPaneKeepsActionsAboveTheFoldAfterSystemInsets() {
        val small = WindowLayout(320,272)
        assertTrue(small.rail && small.iconRail)
        assertFalse(small.editorRail || small.splitForm)
        assertEquals(1,small.savedColumns)
    }
}
