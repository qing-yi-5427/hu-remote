package top.qyvega.hu.media

import org.junit.Test

class SurfacePacerTest {
    private val queue = SurfacePacer()
    private fun enqueue(index: Int, submittedMs: Long, commandMs: Long) {
        queue.enqueue(SurfacePacer.Slot(index, submittedMs * MS), index + 1, commandMs * MS)
    }

    @Test fun noDelayForFirstOrdinaryOrIdleFramesEvenWithMissingRefresh() {
        enqueue(0, 10, 14)
        check(queue.waitNs(14 * MS) == 0L)
        check(queue.take().index == 0)
        queue.released(14 * MS)
        enqueue(1, 25, 29)
        check(queue.waitNs(29 * MS) == 0L)
        queue.take()
        queue.released(29 * MS)
        enqueue(2, 100, 104)
        check(queue.waitNs(104 * MS) == 0L)
    }

    @Test fun clusteredCodecCallbacksAloneCanUseOnlyOneSmallBudget() {
        queue.released(50 * MS)
        enqueue(2, 45, 51)
        check(queue.waitNs(53 * MS) == 10 * MS)
        check(queue.refresh(54 * MS))
        check(queue.waitNs(54 * MS) == 0L)
        check(queue.take().serial == 3)
        check(!queue.hasPending)
        queue.released(54 * MS)
        enqueue(3, 37, 55)
        check(queue.waitNs(55 * MS) == 4 * MS)
        check(queue.waitNs(59 * MS) == 0L)
    }

    @Test fun queuedRefreshFromBeforeDeadlineReleaseCannotFreeAnotherSlot() {
        queue.released(15 * MS)
        enqueue(0, 13, 17)
        queue.take()
        queue.released(20 * MS)
        enqueue(1, 19, 21)
        for (ms in 16L..20L) check(!queue.refresh(ms * MS))
        check(queue.awaitingRefresh && queue.waitNs(22 * MS) > 0)
        check(queue.refresh(23 * MS))
        check(!queue.awaitingRefresh && queue.waitNs(23 * MS) == 0L)
    }

    @Test fun noExtraWaitForDecodeOrHandlerBacklog() {
        queue.released(100 * MS)
        enqueue(0, 70, 101)
        check(queue.waitNs(101 * MS) == 0L)
        queue.take()
        enqueue(1, 85, 90)
        check(queue.waitNs(102 * MS) == 0L)
        queue.take()
        for (ms in 41L..43L) queue.submitted(ms * MS)
        enqueue(2, 43, 103)
        check(queue.waitNs(103 * MS) == 0L)
    }

    @Test fun threeCommitsKeepOriginalOrderAndHaveAFiniteDeadline() {
        queue.released(20 * MS)
        enqueue(0, 18, 21)
        enqueue(1, 19, 22)
        enqueue(2, 20, 23)
        val wait = queue.waitNs(23 * MS)
        check(wait in 0L..(10 * MS))
        check(queue.waitNs(23 * MS + wait) == 0L)
        check(queue.take().index == 0)
        check(queue.take().serial == 2)
        check(queue.take().index == 2)
        check(!queue.hasPending)
    }

    @Test fun cancellingAStreamForgetsCommitAndPulse() {
        queue.released(10 * MS)
        enqueue(4, 8, 11)
        queue.clear()
        check(!queue.hasPending && !queue.awaitingRefresh)
        enqueue(5, 10, 12)
        check(queue.waitNs(12 * MS) == 0L)
    }

    @Test fun burstCreditExpiresAfterOrdinaryPicturesResume() {
        for (ms in listOf(10L, 14L, 21L)) queue.submitted(ms * MS)
        queue.released(36 * MS)
        enqueue(0, 21, 26)
        val remaining = queue.waitNs(37 * MS)
        check(remaining in 10 * MS..18 * MS)
        check(queue.waitNs(37 * MS + remaining) == 0L)
        queue.take()
        for (ms in listOf(305L, 322L, 339L)) queue.submitted(ms * MS)
        enqueue(1, 339, 346)
        queue.released(351 * MS)
        check(queue.waitNs(352 * MS) == 6 * MS)
    }

    @Test fun aPauseCannotCarryBurstCreditIntoTheNextVisibleFrame() {
        for (ms in 100L..102L) queue.submitted(ms * MS)
        queue.reset()
        queue.submitted(110 * MS)
        enqueue(0, 110, 120)
        queue.released(126 * MS)
        check(queue.waitNs(127 * MS) == 5 * MS)
    }

    @Test fun compressedPairWaitsAtMostOneSlotWhenRefreshIsLate() {
        queue.submitted(80 * MS)
        queue.submitted(82 * MS)
        queue.released(90 * MS)
        enqueue(1, 82, 92)
        val wait = queue.waitNs(92 * MS)
        check(wait in 10 * MS..16 * MS)
        check(queue.waitNs(92 * MS + wait) == 0L)
        check(queue.waitNs(150 * MS) == 0L)
    }

    @Test fun highRefreshPanelsUseTheirOwnPeriodAndNeverExtendADeadline() {
        fun delay(refresh: Float): Long {
            queue.clear()
            queue.displayRate(refresh)
            queue.submitted(80 * MS)
            queue.submitted(82 * MS)
            queue.released(90 * MS)
            enqueue(1, 82, 92)
            return queue.waitNs(92 * MS)
        }
        val normal = delay(60f)
        check(delay(120f) in 5 * MS..7 * MS)
        check(delay(144f) in 4 * MS..5 * MS)
        check(delay(90f) in 8 * MS..10 * MS)
        for (v in listOf(0f, Float.NaN, Float.POSITIVE_INFINITY, 30f)) check(delay(v) == normal)
    }

    @Test fun changingDisplayModeReleasesOldPhaseBudget() {
        queue.submitted(77 * MS)
        queue.submitted(79 * MS)
        queue.released(85 * MS)
        check(queue.refresh(86 * MS))
        enqueue(0, 79, 88)
        check(queue.waitNs(89 * MS) > 0)
        queue.displayRate(120f)
        check(queue.waitNs(89 * MS) == 0L)
    }

    @Test fun steadyPresentationUsesTheEstimatedCadenceAndOneCombinedBudget() {
        enqueue(0, 100, 103)
        check(queue.presentationHint(queue.take()) == 0L)
        queue.released(103 * MS)
        enqueue(1, 118, 121)
        val hint = queue.presentationHint(queue.take())
        check(hint in (116 + 10) * MS..(117 + 10) * MS)
        queue.released(hint)
        enqueue(2, 131, 132)
        val early = queue.presentationHint(queue.take())
        check(early > 132 * MS && early <= 144 * MS)
        queue.released(early)
        enqueue(3, 149, 177)
        check(queue.presentationHint(queue.take()) <= 177 * MS)
        queue.released(177 * MS)
        enqueue(4, 400, 403)
        check(queue.presentationHint(queue.take()) == 0L)
    }

    @Test fun steadyHintsCannotDelayBacklogsCompressedPairsOrModeChanges() {
        enqueue(0, 100, 102)
        queue.take()
        queue.released(103 * MS)
        enqueue(1, 116, 118)
        enqueue(2, 133, 135)
        check(queue.presentationHint(queue.take()) == 0L)
        queue.submitted(133 * MS)
        queue.submitted(134 * MS)
        check(queue.presentationHint(queue.take()) == 0L)
        enqueue(3, 150, 153)
        queue.displayRate(144f)
        check(queue.presentationHint(queue.take()) == 0L)
        queue.released(154 * MS)
        enqueue(4, 167, 170)
        check(queue.presentationHint(queue.take()) == 0L)
    }

    @Test fun switchingModeClearsAnOutstandingPulseAndPreservesTheCommit() {
        queue.submitted(80 * MS)
        queue.submitted(82 * MS)
        queue.released(90 * MS)
        enqueue(1, 82, 92)
        val original = queue.waitNs(92 * MS)
        check(original > 6 * MS && queue.awaitingRefresh)
        check(!queue.displayRate(60f))
        check(queue.waitNs(92 * MS) == original && queue.awaitingRefresh)
        check(queue.displayRate(144f))
        check(!queue.awaitingRefresh)
        check(queue.waitNs(98 * MS) == 0L)
        check(queue.take().serial == 2 && !queue.hasPending)
    }

    @Test fun fastPanelsCannotRoundAnEarlyPairDownToImmediateRelease() {
        for (hz in listOf(120f, 144f, 165f, 240f)) {
            queue.clear()
            queue.displayRate(hz)
            queue.submitted(98 * MS)
            queue.submitted(99 * MS)
            check(queue.refresh(100 * MS))
            queue.released(101_900_000L)
            enqueue(1, 99, 102)
            val wait = queue.waitNs(102 * MS)
            check(wait in 500_000L..(1e9 / hz + 2 * MS).toLong())
            check(queue.waitNs(102 * MS + wait) == 0L)
        }
    }

    @Test fun pulseKeepsThePairAwayFromTheRefreshBoundaryAndDoesNotRenewItsWait() {
        queue.released(90 * MS)
        check(queue.refresh(100 * MS))
        queue.submitted(100 * MS)
        queue.submitted(101 * MS)
        queue.released(104 * MS)
        enqueue(0, 101, 106)
        val wait = queue.waitNs(106 * MS)
        check(wait in 13 * MS..16 * MS)
        val deadline = 106 * MS + wait
        check(queue.refresh(116 * MS))
        check(queue.waitNs(117 * MS) == deadline - 117 * MS)
        check(queue.waitNs(deadline) == 0L)
        check(queue.take().serial == 1)
    }

    @Test fun secondSlotCannotDelayAThirdCommitOrStealItsAcknowledgement() {
        for (ms in 100L..102L) queue.submitted(ms * MS)
        queue.released(110 * MS)
        enqueue(1, 100, 111)
        enqueue(2, 101, 112)
        check(queue.waitNs(112 * MS) > 0)
        enqueue(3, 102, 113)
        check(queue.waitNs(113 * MS) == 0L)
        for (index in 1..3) {
            val slot = queue.take()
            check(slot.index == index && slot.serial == index + 1)
        }
        check(!queue.hasPending)
    }

    @Test fun alternatingCommitTimesStraddlingRefreshStillProduceSeparateFrames() {
        val period = 16_666_667L
        var last = 0L
        repeat(120) { i ->
            val input = 100 * MS + i * period
            val pulse = input + 8 * MS
            val commit = pulse + if (i % 2 == 0) -MS else MS
            if (i > 0) queue.refresh(pulse - period)
            queue.submitted(input)
            queue.enqueue(SurfacePacer.Slot(i, input), i + 1, commit)
            val due = commit + queue.waitNs(commit)
            if (i == 0) check(due == commit) else {
                check(due in (pulse + 2 * MS)..(pulse + 4 * MS))
                check(queue.waitNs(due) == 0L)
            }
            val slot = queue.take()
            check(slot.index == i)
            val release = maxOf(due, queue.presentationHint(slot))
            if (i > 1) check(release - last == period)
            queue.released(release)
            last = release
        }
    }

    @Test fun lateRefreshCanInformThePhaseWithoutReleasingAnotherPicture() {
        enqueue(0, 100, 106)
        queue.take()
        queue.released(106 * MS)
        check(!queue.refresh(105 * MS) && queue.awaitingRefresh)
        enqueue(1, 117, 122)
        val delay = queue.waitNs(122 * MS)
        check(delay in 2 * MS..3 * MS)
        check(queue.refresh(122 * MS))
        check(queue.waitNs(123 * MS) == delay - MS)
        check(queue.waitNs(122 * MS + delay) == 0L)
    }

    @Test fun steadyReleaseRespectsTheOriginalAgeAndResetsOnModeChanges() {
        enqueue(0, 100, 106)
        queue.take()
        queue.released(106 * MS)
        check(queue.refresh(122 * MS))
        enqueue(1, 117, 137)
        check(queue.waitNs(137 * MS) == 2 * MS)
        check(queue.waitNs(139 * MS) == 0L)
        check(queue.displayRate(120f))
        check(queue.waitNs(139 * MS) == 0L)
        check(queue.presentationHint(queue.take()) == 0L)
        queue.released(140 * MS)
        check(queue.refresh(141 * MS))
        enqueue(2, 142, 144)
        queue.take()
        queue.released(144 * MS)
        check(queue.refresh(149 * MS))
        enqueue(3, 150, 151)
        check(queue.waitNs(151 * MS) == 0L)
    }

    @Test fun oldOrMissingPulseAndIdleResumeNeverAddASteadyWait() {
        check(queue.refresh(50 * MS))
        enqueue(0, 100, 106)
        queue.take()
        queue.released(106 * MS)
        enqueue(1, 117, 123)
        check(queue.waitNs(123 * MS) == 0L)
        queue.take()
        queue.released(123 * MS)
        check(queue.refresh(215 * MS))
        enqueue(2, 226, 232)
        check(queue.waitNs(232 * MS) == 0L)
    }

    @Test fun anExpiredSteadySlotNeverRenewsTheWaitForAnOlderPicture() {
        enqueue(0, 100, 106)
        queue.take()
        queue.released(106 * MS)
        check(queue.refresh(117 * MS))
        // A prior burst used most of this frame's buffering budget.
        queue.released(122 * MS)
        enqueue(1, 117, 125)
        check(queue.awaitingRefresh)
        check(queue.waitNs(125 * MS) == 0L)
    }

    @Test fun laterBurstCannotPostponeAnAlreadyScheduledFrame() {
        queue.submitted(100 * MS)
        enqueue(0, 100, 116)
        queue.take()
        queue.released(116 * MS)
        val input = 116_667_000L
        queue.submitted(input)
        check(queue.refresh(117 * MS))
        val commit = 117_200_000L
        queue.enqueue(SurfacePacer.Slot(1, input), 2, commit)
        val due = commit + queue.waitNs(commit)
        check(due == 120 * MS)

        // A burst arrives while the first callback is in the handler queue.
        queue.submitted(119 * MS)
        check(queue.waitNs(119 * MS) == MS)
        enqueue(2, 119, 119)
        check(queue.waitNs(due) == 0L)
        check(queue.take().serial == 2)
        queue.released(due)
        check(queue.waitNs(due) > 0L)
        check(queue.take().serial == 3)
    }

    private fun afterInterruption(gap: Long, third: Long?, visible: Boolean = true): Long {
        queue.clear()
        queue.submitted(20 * MS)
        if (visible) queue.released(25 * MS)
        val start = (20 + gap) * MS
        queue.submitted(start)
        queue.submitted(start + MS)
        if (third != null) queue.submitted(start + third * MS)
        return start
    }

    @Test fun onlyShortGapsWithThreeEarlyPicturesDisablePacing() {
        for (gap in listOf(79L, 80L, 119L, 199L, 200L, 1000L)) {
            for (third in listOf(null, 2L, 22L, 23L, 35L)) {
                val start = afterInterruption(gap, third)
                val at = start + (third ?: 1L) * MS
                queue.released(at + MS)
                queue.enqueue(SurfacePacer.Slot(1, at), 7, at + 2 * MS)
                val bypass = gap in 80L..199L && third != null && third < 23L
                check((queue.waitNs(at + 3 * MS) == 0L) == bypass)
                check(queue.take().serial == 7)
            }
        }
    }

    @Test fun recoveryNeverArmsDuringStartupOrFromDecoderOutputAlone() {
        val start = afterInterruption(100, 2, visible = false)
        queue.released(start + 3 * MS)
        enqueue(0, 122, 125)
        check(queue.waitNs(126 * MS) > 0L)
        afterInterruption(100, null)
        queue.released(123 * MS)
        enqueue(0, 121, 125)
        enqueue(1, 121, 126)
        check(queue.waitNs(126 * MS) > 0L)
    }

    @Test fun recoveringDropsOnlyTheWaitAndHintAndNeverReordersCommits() {
        afterInterruption(100, 5)
        queue.released(126 * MS)
        enqueue(0, 121, 127)
        enqueue(1, 125, 128)
        for (i in 0..1) {
            check(queue.waitNs(128 * MS) == 0L)
            val slot = queue.take()
            check(slot.index == i && slot.serial == i + 1)
            slot.predictedNs = 135 * MS
            check(queue.presentationHint(slot) == 0L)
            queue.released(128 * MS)
        }
        check(!queue.hasPending)
    }

    @Test fun recoveryCannotSlidePastTheOriginalWindowOrSurviveReset() {
        for (hz in listOf(60f, 120f)) {
            queue.displayRate(hz)
            val start = afterInterruption(100, 4)
            for (ms in 20L..116L step 16) queue.submitted(start + ms * MS)
            for (ms in listOf(119L, 120L)) {
                val at = start + ms * MS
                queue.submitted(at)
                queue.released(at + MS)
                queue.enqueue(SurfacePacer.Slot(1, at), 7, at + 2 * MS)
                check((queue.waitNs(at + 3 * MS) == 0L) == (ms == 119L))
                queue.take()
            }
            afterInterruption(100, 5)
            queue.reset()
            queue.released(131 * MS)
            enqueue(0, 130, 133)
            check(queue.waitNs(134 * MS) > 0L)
        }
    }

    @Test fun staleDecodeClusterOnlyGetsOneBoundedCompositorHint() {
        for (hz in listOf(60f, 90f, 120f, 144f, 240f)) {
            queue.clear()
            queue.displayRate(hz)
            queue.released(100 * MS)
            for (n in 1..9) {
                val now = (100L + n) * MS
                enqueue(n, n.toLong(), 100L + n)
                check(queue.waitNs(now) == 0L)
                val slot = queue.take()
                check(queue.presentationHint(slot, now, false) <= now)
                val hint = queue.presentationHint(slot, now, true)
                check(hint - now in 1..minOf(8_333_333L, (1e9 / hz + .5).toLong()))
                queue.released(hint)
            }
            check(queue.spreadMaxUs in 1..8333)
        }
    }

    @Test fun noStaleHintAcrossRefreshIdleHandlerDelayOrRecovery() {
        queue.released(105 * MS)
        check(queue.refresh(106 * MS))
        enqueue(1, 8, 106)
        check(queue.presentationHint(queue.take(), 106 * MS, true) <= 106 * MS)
        queue.released(300 * MS)
        enqueue(2, 80, 300)
        check(queue.presentationHint(queue.take(), 301 * MS, true) <= 301 * MS)
        queue.released(320 * MS)
        enqueue(3, 220, 301)
        check(queue.presentationHint(queue.take(), 321 * MS, true) <= 321 * MS)
        afterInterruption(100, 5)
        queue.released(181 * MS)
        enqueue(4, 121, 182)
        check(queue.presentationHint(queue.take(), 182 * MS, true) == 0L)
        check(queue.spreadCount == 0)
    }

    companion object { private const val MS = 1_000_000L }
}
