package top.qyvega.hu

import org.junit.Assert.*
import org.junit.Test

class HpEndTest {
    @Test fun startupAndPlaybackRemainDistinctBeforeTheFirstPicture() {
        assertEquals(HpEnd.STARTUP, HpEnd.fromWire(1))
        assertEquals(HpEnd.TIMED_OUT, HpEnd.fromWire(4))
        assertEquals(listOf(HpEnd.RETRY_HP, HpEnd.RETRY_STANDARD), HpEnd.entries.filter { it.hpConnected })
    }

    @Test fun onlyAnExplicitStandardResultCanSelectTheSilentDesktop() {
        assertEquals(HpEnd.RETRY_HP, HpEnd.fromWire(2))
        assertEquals(HpEnd.RETRY_STANDARD, HpEnd.fromWire(3))
        assertEquals(HpEnd.HEVC, HpEnd.fromWire(6))
        assertEquals(HpEnd.MEDIA, HpEnd.fromWire(7))
        assertEquals(HpEnd.DECODER, HpEnd.fromWire(8))
        for (unknown in listOf(0L, 5L, -1L, Long.MAX_VALUE)) assertEquals(HpEnd.REJECTED, HpEnd.fromWire(unknown))
    }
}
