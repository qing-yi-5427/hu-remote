package top.qyvega.hu.media

import org.junit.Assert.*
import org.junit.Test

class AudioIntervalsTest {
    private val timing = OutputTiming(panelVote = false) { _, _, _ -> }.apply { enabled = true }
    private val packet = ByteArray(PcmClock.HEADER + PcmClock.BYTES)

    @Test fun lowMicrosecondWordWrapAndFramePositionBothContribute() {
        val wrap = (1L shl 32) * 1000
        timing.tag(packet, -1, wrap - 5_000_000)
        timing.accepted(packet, PcmClock.BYTES, 0, wrap + 7_000_000)
        val whenHeard = wrap + 80_000_000
        timing.audio(240, whenHeard, 480, whenHeard, false)
        val stats = timing.intervals.report()
        assertEquals(1, stats.samples)
        assertEquals(0, stats.excluded)
        assertEquals(12_000, stats.queueUs[0])
        assertEquals(68_000, stats.deviceUs[0])
        assertEquals(80_000, stats.totalUs[0])
        assertTrue(packet.drop(PcmClock.HEADER).all { it == 0.toByte() })
    }

    @Test fun neitherHeadEstimatesNorCrossingTheWriteBoundaryBecomeLatencyEvidence() {
        timing.tag(packet, -2, 1_000_000_000)
        timing.accepted(packet, PcmClock.BYTES, 0, 1_060_000_000)
        timing.audio(240, 1_065_000_000, 480, 1_065_000_000, true)
        assertEquals(0, timing.intervals.report().samples)
        timing.audio(240, 1_064_000_000, 480, 1_065_000_000, false)
        assertEquals(0, timing.intervals.report().samples)
        assertEquals(1, timing.intervals.report().excluded)
        timing.reset()
        assertEquals(0, timing.intervals.report().excluded)
    }

    @Test fun percentilesAreComputedFromIndividualTotalsAndOnlyCurrentSamples() {
        val intervals = timing.intervals
        for (i in 0 until 600) {
            val q = if (i % 2 == 0) 200L else 800L
            intervals.observe(0, q, 1000)
        }
        val first = intervals.report()
        assertArrayEquals(intArrayOf(200, 800, 800), first.queueUs)
        assertArrayEquals(intArrayOf(200, 800, 800), first.deviceUs)
        assertArrayEquals(intArrayOf(1000, 1000, 1000), first.totalUs)
        repeat(600) { intervals.observe(50, 250, 550) }
        val latest = intervals.report()
        assertEquals(1200, latest.samples)
        assertArrayEquals(intArrayOf(500, 500, 500), latest.totalUs)
        intervals.reset()
        assertTrue(intervals.report().queueUs.isEmpty())
    }

    @Test fun staleOrReversedTimesCannotCountTowardMeasuredIntervals() {
        val intervals = timing.intervals
        intervals.observe(-1, 10, 100)
        intervals.observe(100, 10, 100)
        intervals.observe(0, 100, 99)
        intervals.observe(0, 1_000_001, 1_000_002)
        intervals.observe(0, 1, 1_000_002)
        assertEquals(5, intervals.report().excluded)
        assertEquals(0, intervals.report().samples)
    }

    @Test fun earlierThresholdCanStartSoonerWithoutTrimmingExtraPcmOnBursts() {
        for (ms in intArrayOf(40, 60, 80, 100)) {
            val clock = PcmClock(ms)
            assertEquals(ms, clock.targetMs)
            repeat(ms / 10 - 1) { assertEquals(-1L, clock.buffer(packet, ms * 48, it * 10L)) }
            assertEquals(0L, clock.buffer(packet, ms * 48, ms - 10L))
            assertEquals(0L, clock.trimmed)
            clock.reset()
            val incoming = List(16) { ByteArray(PcmClock.HEADER + PcmClock.BYTES) }
            for (block in incoming) clock.buffer(block, ms * 48, 0)
            assertEquals(10, clock.buffered)
            assertEquals(6 * PcmClock.SAMPLES.toLong(), clock.trimmed)
            for (block in incoming.takeLast(10)) assertSame(block, clock.take())
        }
    }

    @Test fun lowerTargetStillProtectsGapsAndUnderrunsAndResetsOnFlush() {
        val clock = PcmClock(40)
        clock.arrived(0)
        clock.arrived(90)
        assertEquals(120, clock.targetMs)
        clock.underrun(200)
        assertEquals(130, clock.targetMs)
        clock.arrived(300)
        assertEquals(130, clock.targetMs)
        for (i in 0..15) clock.arrived(60_300L + i * 10_000L)
        // Long observation gaps count as gaps, even in a test profile.
        assertTrue(clock.targetMs >= 120)
        for (i in 1..15_000) clock.arrived(210_300L + 10L * i)
        assertEquals(40, clock.targetMs)
        clock.reset()
        assertEquals(40, clock.targetMs)
        assertEquals(100, PcmClock().targetMs)
        for (invalid in intArrayOf(0, 20, 50, 120)) {
            assertThrows(IllegalArgumentException::class.java) { PcmClock(invalid) }
        }
    }
}
