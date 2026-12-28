package top.qyvega.hu.media

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class OutputTimingTest {
    private data class Event(val kind: Int, val token: Int, val at: Long)
    private val events = mutableListOf<Event>()
    private val timing = OutputTiming(panelVote = false) { kind, token, at -> events.add(Event(kind, token, at)) }
    private val frame = ByteArray(PcmClock.HEADER + PcmClock.BYTES)
    private val now = 4_000_000_000L

    @Test fun disabledTimingNeverTouchesDecodedPackets() {
        timing.tag(frame, -1)
        timing.video(1000, now, now)
        timing.accepted(frame, PcmClock.BYTES, 0)
        timing.audio(320, now, 480, now, false)
        timing.reset()
        assertTrue(frame.all { it == 0.toByte() })
        assertTrue(events.isEmpty())
    }

    @Test fun independentHardwareAndHeadSamplesAccountForPositionWithinBlock() {
        timing.enabled = true
        timing.tag(frame, -456_711)
        assertTrue(frame.drop(PcmClock.HEADER).all { it == 0.toByte() })
        timing.accepted(frame, PcmClock.BYTES, 960)
        timing.audio(1200, now, 1920, now, false)
        timing.audio(1320, now, 1920, now, true)
        timing.audio(1440, now, 1920, now, false)
        assertEquals(listOf(Event(16, -456_711, now - 5_000_000L),
            Event(17, -456_711, now - 7_500_000L)), events)
    }

    @Test fun headWrapUsesAcceptedFramesFromTheCurrentTrackOnly() {
        timing.enabled = true
        timing.tag(frame, -17)
        val wrap = 1L shl 32
        timing.accepted(frame, PcmClock.BYTES, wrap - 240L)
        timing.audio(0, now, wrap + 240L, now, true)
        timing.reset()
        timing.audio(0, now + 100L, wrap + 240L, now + 100L, false)
        assertEquals(listOf(Event(17, -17, now - 5_000_000L), Event(18, 0, 0)), events)
    }

    @Test fun unmatchedConcealedCorrectedStaleAndFuturePositionsAreNotCounted() {
        timing.enabled = true
        timing.accepted(frame, PcmClock.BYTES, 0)
        timing.tag(frame, -7)
        timing.accepted(frame, 2 * PcmClock.BYTES, 480)
        timing.audio(480, now, 1440, now, true)
        timing.audio(960, now, 1440, now, true)
        timing.accepted(frame, PcmClock.BYTES, 1440)
        timing.audio(1550, now - 500_000_001L, 1920, now, false)
        timing.audio(1550, now + 1L, 1920, now, false)
        timing.audio(1550, now, 1500, now, false)
        timing.audio(1440, now, 1920, now, true)
        assertTrue(events.isEmpty())
    }

    @Test fun onlyCredibleMonotonicRenderedTimestampsArePaired() {
        timing.enabled = true
        timing.video(1000, now + 1L, now)
        timing.video(2000, now - 500_000_001L, now)
        timing.video(2001, now, now)
        timing.video(4_000_000, now, now) // codec echo of presentation timestamp
        timing.video(3000, now, now)
        timing.video(4000, now + 15_000_000L, now + 15_000_000L)
        timing.video(5000, now + 45_000_000L, now + 45_000_000L)
        assertEquals(listOf(Event(16, 3, now), Event(16, 5, now + 45_000_000L)), events)
    }

    @Test fun boundedRingDoesNotResurrectWrappedAudioSlots() {
        timing.enabled = true
        for (i in 0..127) {
            timing.tag(frame, -(i + 1))
            timing.accepted(frame, PcmClock.BYTES, i * 480L)
        }
        timing.audio(63 * 480L, now, 128 * 480L, now, true)
        timing.audio(128 * 480L, now, 128 * 480L, now, false)
        assertEquals(listOf(Event(16, -128, now - 10_000_000L)), events)
    }
}
