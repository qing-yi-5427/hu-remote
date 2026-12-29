package top.qyvega.hu

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test
import top.qyvega.hu.HpAttempt.End

class HpAttemptTest {
    private fun decision(
        reason: Int, granted: Boolean = false, shown: Boolean = false,
        explicit: Boolean = false, duration: Long? = null, allow: Boolean = true,
    ): End {
        val attempt = HpAttempt(explicit, allow)
        if (duration != null) attempt.streaming(3_000)
        val flags = reason + (if (granted) 8 else 0) + (if (shown || granted) 16 else 0)
        attempt.disconnected(flags.toLong(), 3_000L + (duration ?: 0L))
        return attempt.end
    }

    @Test fun startupGraceRestartsOnceWithTheSameCodecAndFullVirtualBackoff() {
        for (hevc in listOf(false, true)) for (grant in listOf(false, true)) {
            assertEquals(End.STARTUP, decision(1, granted = grant, explicit = hevc))
            val policy = ReconnectPolicy(true)
            assertEquals(6_000L, policy.next(10_000, 0, false, true))
            assertNull(policy.next(26_000, 0, false, true))
        }
    }

    @Test fun noStartupRetryAfterStreamingOrAfterAnyPreviousRetry() {
        assertEquals(End.REJECTED, decision(1, granted = true, duration = 0))
        val policy = ReconnectPolicy(true)
        assertNull(policy.next(20_000, 1, false, true))
        assertEquals(6_000L, policy.next(20_000, 1, false, false))
        assertNull(policy.next(36_000, 0, false, true))
    }

    @Test fun explicitHevcNeverChangesFormatOrRetriesAsStandard() {
        for (reason in listOf(0, 2, 3, 4, 5)) for (grant in listOf(false, true)) {
            val expected = when (reason) {
                4 -> End.REJECTED
                5 -> End.DECODER
                else -> End.HEVC
            }
            assertEquals(expected, decision(reason, granted = grant, explicit = true))
        }
    }

    @Test fun explicitHevcMayOnlyRedialAfterConfirmedStreamingTransportLoss() {
        for (allow in listOf(false, true)) {
            assertEquals(End.HEVC, decision(0, shown = true, explicit = true, allow = allow))
            assertEquals(End.HEVC, decision(0, explicit = true, duration = 100, allow = allow))
            for (granted in listOf(false, true)) {
                assertEquals(End.NETWORK, decision(0, granted, true, true, 100, allow))
                assertEquals(End.HEVC, decision(3, granted, true, true, 100, allow))
                assertEquals(End.DECODER, decision(5, granted, true, true, 100, allow))
            }
        }
    }

    @Test fun disabledFallbackDistinguishesMediaFailureFromEarlyNetworkLoss() {
        assertEquals(End.STARTUP, decision(1, granted = true, allow = false))
        assertEquals(End.MEDIA, decision(2, granted = true, allow = false))
        assertEquals(End.MEDIA, decision(3, granted = true, duration = 5, allow = false))
        assertEquals(End.DECODER, decision(5, granted = true, allow = false))
        assertEquals(End.REJECTED, decision(4, granted = true, allow = false))
        assertEquals(End.REJECTED, decision(0, allow = false))
        assertEquals(End.NETWORK, decision(0, shown = true, allow = false))
        assertEquals(End.NETWORK, decision(0, granted = true, duration = 60_000, allow = false))
        val early = decision(0, granted = true, allow = false)
        assertEquals(End.RETRY_HP, early)
        assertEquals(false, early.standard)
        val policy = ReconnectPolicy(true)
        assertEquals(6_000L, policy.next(1_000, 0, false, false, early.hpConnected))
        assertNull(policy.next(17_000, 0, false, true))
    }

    @Test fun pendingVirtualRouteAndRejectedRouteCannotExposeTheConsole() {
        for (reason in listOf(0, 2, 3, 4)) {
            assertEquals(End.REJECTED, decision(reason))
        }
        assertEquals(End.REJECTED, decision(4, granted = true))
        assertEquals(End.REJECTED, decision(4, shown = true, duration = 60_000))
    }

    @Test fun confirmedMediaWithoutLoginMayOnlyReconnectAsHighPerformance() {
        for (elapsed in listOf(0L, 59_999L, 60_000L)) {
            assertEquals(End.NETWORK, decision(0, shown = true, duration = elapsed))
            assertEquals(End.REJECTED, decision(3, shown = true, duration = elapsed))
            assertEquals(End.DECODER, decision(5, shown = true, duration = elapsed))
        }
    }

    @Test fun grantedRouteUsesLastStreamingTimestampAndRetainsTheOrdinaryRetryBudget() {
        assertEquals(End.STANDARD_ACTIVE, decision(2, granted = true))
        assertEquals(End.RETRY_STANDARD, decision(0, granted = true))
        assertEquals(End.RETRY_STANDARD, decision(0, granted = true, duration = 59_999))
        assertEquals(End.NETWORK, decision(0, granted = true, duration = 60_000))
        assertEquals(End.RETRY_STANDARD, decision(3, granted = true, duration = 60_000))
        val resumed = HpAttempt(false)
        resumed.streaming(3_000)
        resumed.streaming(65_000)
        resumed.disconnected(24L, 65_890)
        assertEquals(End.RETRY_STANDARD, resumed.end)
        val policy = ReconnectPolicy(true)
        assertEquals(6_000L, policy.next(1_000, 0, false, false, hpConnected = true))
        assertNull(policy.next(7_000, 0, false, false))
    }
}
