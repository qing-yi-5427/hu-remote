package top.qyvega.hu

import org.junit.Assert.*
import org.junit.Test

class HpEndTest {
    @Test fun startupAndPlaybackUseTheExistingVirtualRetryBudget() {
        val startup = HpEnd.fromWire(1)
        assertEquals(HpEnd.STARTUP, startup)
        assertFalse(startup.hpConnected)
        assertEquals(HpEnd.TIMED_OUT, HpEnd.fromWire(4))
        val policy = ReconnectPolicy(true)
        assertEquals(6000L, policy.next(1_000, 0, false, true))
        assertNull(policy.next(16_000, 0, false, true))
        for (end in listOf(HpEnd.fromWire(2), HpEnd.fromWire(3))) {
            assertEquals(6000L, policy.next(20_000L + end.ordinal * 8_000L, 0, false, false, end.hpConnected))
        }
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
