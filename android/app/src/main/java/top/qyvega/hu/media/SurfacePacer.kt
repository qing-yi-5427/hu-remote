package top.qyvega.hu.media

import java.util.ArrayDeque
import kotlin.math.roundToLong

/**
 * Bounded, single-stripe presentation on the decoder thread. Ordinary input
 * can go straight through. A burst can otherwise put two releases in the
 * same display refresh, in which case only the last picture is visible.
 */
internal class SurfacePacer {
    class Slot(val index: Int, val submittedNs: Long) {
        var serial = 0
        var committedNs = 0L
        var predictedNs = 0L
        var releaseAfterNs = 0L
        var wakeByNs = Long.MAX_VALUE
    }

    private val pending = ArrayDeque<Slot>(3)
    private var period = DEFAULT_PERIOD
    private var lastRelease = 0L
    private var nextRelease = 0L
    private var lastPulse = 0L
    private var latestInput = 0L
    private var earlierInput = 0L
    private var expectedInput = 0L
    private var latestPulse = 0L
    private var assignedPulse = 0L
    private var decodeToCommit = 0L
    private var recoveryAt = 0L
    private var recoveryEnd = 0L
    private var groupedUntil = 0L
    private var pairedUntil = 0L
    var awaitingRefresh = false
        private set
    val hasPending get() = pending.isNotEmpty()

    // A 120 or 144 Hz panel can accept another picture sooner. Do not
    // increase buffering on a slow display or on an invalid mode report.
    fun displayRate(hz: Float): Boolean {
        val target = if (hz in 60f..240f) (1e9 / hz).roundToLong() else DEFAULT_PERIOD
        if (target == period) return false
        period = target
        // Keep any committed slots in FIFO order. Their old clock and
        // arrival history are no longer valid on the new display.
        reset()
        return true
    }

    // Measure the arrival of compressed pictures. A codec delivering
    // callbacks in a cluster must not activate the larger input budget.
    fun submitted(now: Long) {
        // A late group is different from a normal fast LAN burst. Confirm
        // three compressed pictures inside 23 ms after a short outage. An
        // idle desktop, a single input response or clustered codec callbacks
        // alone cannot move this stream into recovery.
        if (lastRelease != 0L && latestInput != 0L && now - latestInput in GAP_MIN until GAP_MAX) {
            recoveryAt = now
            recoveryEnd = 0L
        } else if (recoveryAt != 0L && recoveryEnd == 0L && earlierInput >= recoveryAt &&
            now >= latestInput && now - recoveryAt in 0L until RECOVERY_GROUP) {
            recoveryEnd = recoveryAt + RECOVERY_WINDOW
        }
        if (latestInput != 0L && now - latestInput in 0L until minOf(PAIR_WINDOW, period)) {
            pairedUntil = now + 240 * MS
        }
        if (earlierInput != 0L && now - earlierInput in 0L until minOf(16 * MS, period)) {
            groupedUntil = now + 120 * MS
        }
        earlierInput = latestInput
        latestInput = now
    }

    fun enqueue(slot: Slot, serial: Int, committedNs: Long) {
        // The WebView cannot have more than three commits outstanding.
        require(pending.size < 3)
        slot.serial = serial
        slot.committedNs = committedNs
        // Estimate the phase only for a continuous run near the screen rate.
        // Smooth small arrival jitter, but never extrapolate across idle
        // time, skipped pictures or a switch to a different input cadence.
        val error = slot.submittedNs - expectedInput
        if (expectedInput != 0L && error in (-period / 2)..(period / 2)) {
            slot.predictedNs = expectedInput + error / 8
            expectedInput = slot.predictedNs + period
        } else {
            expectedInput = slot.submittedNs + period
        }
        slot.releaseAfterNs = steadyRelease(slot)
        pending.addLast(slot)
    }

    // A timestamp hint alone cannot stop two buffers from reaching a
    // compositor in the same refresh. Estimate when the next commit will be
    // ready, then move releases near that boundary just past it. This is
    // only for a steady run on a 60 Hz surface. Faster panels can show the
    // second picture sooner and retain their existing scheduling.
    private fun steadyRelease(slot: Slot): Long {
        val previous = assignedPulse
        assignedPulse = 0L
        if (period < 16 * MS || slot.predictedNs == 0L ||
            slot.submittedNs <= pairedUntil || slot.submittedNs <= groupedUntil) {
            decodeToCommit = 0L
            return 0L
        }
        val sample = (slot.committedNs - slot.predictedNs).coerceIn(0L, NORMAL_AGE)
        decodeToCommit = if (decodeToCommit == 0L) sample else decodeToCommit + (sample - decodeToCommit) / 8
        if (latestPulse == 0L || slot.committedNs - latestPulse !in 0L..(period * 2 + 5 * MS)) return 0L

        val ready = slot.predictedNs + decodeToCommit
        val edge = ready + STEADY_GUARD
        val pulse = edge - Math.floorMod(edge - latestPulse, period)
        // If the estimate moves back a little, do not reuse the preceding
        // picture's refresh. A larger change is a new phase, not more debt.
        assignedPulse = if (previous != 0L && pulse - previous < period / 2 &&
            pulse + period - edge in 0L..PHASE_GUARD) pulse + period else pulse
        return assignedPulse + STEADY_OFFSET
    }

    // Never extend this deadline for later inputs. All buffers still leave
    // in commit order, with normal acknowledgements and codec ownership.
    private fun recovering(slot: Slot) =
        slot.submittedNs >= recoveryAt && slot.submittedNs < recoveryEnd

    fun waitNs(now: Long): Long {
        // A third unacknowledged commit requires immediate progress.
        if (pending.size == 3) return 0
        val slot = pending.peekFirst() ?: return 0
        if (recovering(slot)) return 0
        val grouped = slot.submittedNs <= groupedUntil
        val paired = grouped || slot.submittedNs <= pairedUntil
        val steady = !paired && pending.size == 1 && slot.releaseAfterNs != 0L
        val elapsed = now - lastRelease
        if (paired) {
            if (elapsed >= minOf(CUTOFF, period + 2 * MS) || now >= nextRelease) return 0
        } else if (!steady && (!awaitingRefresh || elapsed >= minOf(10 * MS, period))) return 0
        // No compound delay when decoding or bridge traffic already used the
        // budget. At most two early pictures need to cross a refresh.
        val fromInput = when {
            grouped -> TRIPLE_AGE
            paired -> PAIR_AGE
            else -> NORMAL_AGE
        }
        val fromCommit = when {
            grouped -> TRIPLE_LIMIT
            paired -> PAIR_LIMIT
            else -> NORMAL_LIMIT
        }
        // A new burst can arrive while the head is waiting. It may
        // shorten the wait, never extend the original wake-up deadline.
        val deadline = minOf(slot.wakeByNs, slot.submittedNs + fromInput, slot.committedNs + fromCommit)
        slot.wakeByNs = when {
            paired -> minOf(deadline, nextRelease)
            steady -> minOf(deadline, slot.releaseAfterNs)
            else -> deadline
        }
        val delay = slot.wakeByNs - now
        return if (delay >= 500_000L) delay else 0
    }

    fun take(): Slot = pending.removeFirst()

    @Volatile var spreadCount = 0
        private set
    @Volatile var spreadMaxUs = 0
        private set

    // Let SurfaceView place steady pictures on the timeline without
    // blocking the codec thread. Use the same age limits as waitNs, so
    // the hint cannot add another budget after a slow decode or commit.
    fun presentationHint(slot: Slot, now: Long = slot.committedNs, spread: Boolean = false): Long {
        if (recovering(slot) || lastRelease == 0L) return 0L
        // An old cluster has already consumed its input deadline. Release
        // it immediately and only hint a display time to the compositor.
        // Never extend a queue wait or accumulate more than one refresh.
        if (spread && awaitingRefresh && now - slot.submittedNs in TRIPLE_AGE until GAP_MAX &&
            now - slot.committedNs in 0L until NORMAL_LIMIT && pending.size < 2) {
            val spacing = minOf(period, MAX_SPREAD)
            val target = minOf(lastRelease + spacing, now + spacing)
            if (target > now) {
                spreadCount++
                spreadMaxUs = maxOf(spreadMaxUs, ((target - now) / 1000).toInt())
                return target
            }
        }
        if (slot.predictedNs == 0L || pending.isNotEmpty() ||
            slot.submittedNs <= pairedUntil || slot.submittedNs <= groupedUntil) return 0L
        return minOf(
            slot.predictedNs + 10 * MS,
            slot.submittedNs + NORMAL_AGE,
            slot.committedNs + NORMAL_LIMIT,
        )
    }

    fun released(now: Long) {
        lastRelease = now
        // Pick a time inside the next refresh, away from the latch boundary.
        // A delayed callback cannot extend the existing deadline. Without a
        // recent clock sample, retain only a small timer rounding correction.
        nextRelease = if (lastPulse != 0L && now - lastPulse in 0L..(period * 2 + 5 * MS)) {
            val guard = minOf(PHASE_GUARD, period / 6)
            val periods = (now - lastPulse + period - guard) / period
            lastPulse + periods * period + minOf(PHASE_OFFSET, period / 3)
        } else {
            val target = if (nextRelease == 0L) now else nextRelease.coerceIn(now - 2 * MS, now + 800_000L)
            target + period
        }
        requested()
    }

    fun requested() { awaitingRefresh = true }

    fun refresh(frameTimeNs: Long): Boolean {
        // A callback that predates a release still describes the physical
        // refresh phase. It must not acknowledge that release.
        if (frameTimeNs > latestPulse) latestPulse = frameTimeNs
        // A timeout could just have presented a newer picture while this
        // callback was stuck behind other work on the decoder thread.
        if (frameTimeNs <= lastRelease) return false
        awaitingRefresh = false
        lastPulse = frameTimeNs
        return true
    }

    fun reset() {
        recoveryAt = 0L
        recoveryEnd = 0L
        awaitingRefresh = false
        latestInput = 0L
        earlierInput = 0L
        expectedInput = 0L
        latestPulse = 0L
        assignedPulse = 0L
        decodeToCommit = 0L
        for (slot in pending) {
            slot.predictedNs = 0L
            slot.releaseAfterNs = 0L
            slot.wakeByNs = Long.MAX_VALUE
        }
        lastRelease = 0L
        lastPulse = 0L
        nextRelease = 0L
        pairedUntil = 0L
        groupedUntil = 0L
    }

    fun clear() {
        reset()
        pending.clear()
    }

    private companion object {
        const val MS = 1_000_000L
        const val DEFAULT_PERIOD = 16_666_667L
        const val STEADY_GUARD = 4 * MS
        const val STEADY_OFFSET = 3 * MS
        const val NORMAL_LIMIT = 12 * MS
        const val NORMAL_AGE = 22 * MS
        const val MAX_SPREAD = 8_333_333L
        const val GAP_MIN = 80 * MS
        const val GAP_MAX = 200 * MS
        const val RECOVERY_GROUP = 23 * MS
        const val RECOVERY_WINDOW = 120 * MS
        const val PAIR_WINDOW = 11 * MS
        const val PAIR_LIMIT = 26 * MS
        const val PAIR_AGE = 39 * MS
        const val TRIPLE_LIMIT = 36 * MS
        const val TRIPLE_AGE = 48 * MS
        const val CUTOFF = 16 * MS
        const val PHASE_GUARD = 2 * MS
        const val PHASE_OFFSET = 4 * MS
    }
}
