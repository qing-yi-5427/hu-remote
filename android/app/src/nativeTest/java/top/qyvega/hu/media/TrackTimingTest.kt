package top.qyvega.hu.media

import org.junit.Assert.*
import org.junit.Test

class TrackTimingTest {
    private val track = TrackTiming()
    private val ns = 2_000_000_000L

    @Test fun signedOffsetCompensatesTimestampAgeAndWrapsRawHeads() {
        val wrap = 1L shl 32
        // The timestamp points 100 ms behind the head and was taken 30 ms ago.
        track.observe(1200, ns, wrap - 3600, ns - 30_000_000, wrap + 2000, ns + 1000)
        assertArrayEquals(intArrayOf(70_000, 70_000, 70_000), track.report().deltaUs)
        // The next timestamp is 5 ms ahead of the reported head, sampled at the same time.
        track.observe(3600, ns + 50_000_000, 3840, ns + 50_000_000, wrap + 4000, ns + 50_000_000)
        assertArrayEquals(intArrayOf(-5_000, 70_000, 70_000), track.report().deltaUs)
    }

    @Test fun sameOrOlderReportNeverDoublesCoverage() {
        track.observe(480, ns, 240, ns, 960, ns)
        track.observe(720, ns + 1, 240, ns, 960, ns + 1)
        track.observe(960, ns + 2, 200, ns + 2, 960, ns + 2)
        track.observe(960, ns + 2, 300, ns - 1, 960, ns + 2)
        val report = track.report()
        assertEquals(1, report.samples)
        assertEquals(1, report.repeated)
        assertEquals(2, report.skipped)
        assertEquals(5_000, report.deltaUs[0])
    }

    @Test fun rejectStaleFutureAndUnsubmittedFrames() {
        track.observe(480, ns, 240, ns - 500_000_001, 960, ns)
        track.observe(480, ns + 1, 240, ns, 960, ns)
        track.observe(480, ns, 240, ns + 1, 960, ns)
        track.observe(480, ns, 961, ns, 960, ns)
        track.observe(961, ns, 480, ns, 960, ns)
        track.observe(480, ns, 240, ns, 50_000, ns)
        assertEquals(6, track.report().skipped)
        assertTrue(track.report().deltaUs.isEmpty())
    }

    @Test fun capacityAndModeChangesSurviveUntilThePlaybackGenerationEnds() {
        val timing = OutputTiming(panelVote = false) { _, _, _ -> }.apply { enabled = true }
        val first = TrackTiming.Settings(48_000, 1, 9600, 4800, 2880)
        timing.track.configured(first)
        timing.track.configured(null)
        timing.track.configured(first)
        val mixer = first.copy(mode = 0, buffer = 5760)
        timing.track.configured(mixer)
        timing.track.observe(480, ns, 240, ns, 960, ns)
        val report = timing.track.report()
        assertEquals(mixer, report.settings)
        assertEquals(1, report.changes)
        assertEquals(1, report.unavailable)
        assertEquals(3, report.reads)
        timing.reset()
        val reset = timing.track.report()
        assertNull(reset.settings)
        assertEquals(0, reset.reads + reset.changes + reset.samples + reset.unavailable)
        assertTrue(reset.deltaUs.isEmpty())
    }

    @Test fun useOnlyLatestSixHundredFreshTimestampsForPercentiles() {
        for (i in 1..601) {
            val head = 48_000L * i
            val at = ns + i * 1_000_000_000L
            track.observe(head, at, head - 48 * i, at, head, at)
        }
        assertEquals(601, track.report().samples)
        assertArrayEquals(intArrayOf(301_000, 571_000, 595_000), track.report().deltaUs)
    }
}
