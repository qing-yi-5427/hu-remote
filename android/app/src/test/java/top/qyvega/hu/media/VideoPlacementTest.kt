package top.qyvega.hu.media

import org.junit.Test

class VideoPlacementTest {
    @Test fun latePictureCannotSkipTheNextLayoutOrLeaveItPaused() {
        val gate = VideoPlacement()
        check(gate.request(1))
        check(gate.commit(1))
        check(gate.beginReveal(false) == 0)
        check(!gate.cancel()) // Hide while the first render callback is in flight.
        check(gate.request(3))
        check(gate.beginReveal(true) == 0)
        check(!gate.commit(1))
        check(gate.commit(3))
        val handoff = gate.beginReveal(true)
        check(handoff == 3)
        check(gate.takeVisible(handoff) == 3)
        check(gate.takeVisible(handoff) == 0)
    }

    @Test fun panDoesNotStarveEitherCommitAndAcknowledgesOnlyTheLatestLayout() {
        val gate = VideoPlacement()
        check(gate.request(4))
        check(!gate.request(5)) // A second viewport arrived before the first frame commit.
        check(!gate.commit(5))
        check(gate.commit(4))
        check(!gate.commit(4))
        check(gate.beginReveal(false) == 0)
        check(!gate.request(6))
        check(gate.takeVisible(4) == 0)
        val handoff = gate.beginReveal(true)
        check(handoff == 4)
        for (serial in 7..180) {
            check(!gate.request(serial))
            check(gate.beginReveal(true) == 0)
        }
        check(gate.takeVisible(handoff) == 180)
        check(gate.takeVisible(handoff) == 0)
        check(gate.request(181))
        check(gate.commit(181))
        check(gate.takeVisible(gate.beginReveal(true)) == 181)
    }

    @Test fun interruptedSwitchRestoresThePredecessorOnceAndRejectsLateCallbacks() {
        val gate = VideoPlacement()
        check(gate.request(1))
        check(gate.commit(1))
        val old = gate.beginReveal(true)
        check(old == 1)
        check(gate.cancel()) // Loss, hide or close before the layer order is committed.
        check(!gate.cancel())
        check(gate.takeVisible(old) == 0)
        check(gate.beginReveal(true) == 0)
        check(gate.request(3))
        check(gate.commit(3))
        val next = gate.beginReveal(true)
        check(gate.takeVisible(old) == 0)
        check(gate.takeVisible(next) == 3)
        check(!gate.cancel())
    }

    @Test fun cancellationBeforeLayoutCannotReleaseAFrameOrAcknowledge() {
        val gate = VideoPlacement()
        check(gate.request(1))
        check(!gate.request(2))
        check(!gate.cancel())
        check(!gate.commit(1))
        check(!gate.commit(2))
        check(gate.beginReveal(true) == 0)
        check(gate.takeVisible(1) == 0)
    }
}
