package top.qyvega.hu.media

import org.junit.Test

class PcmWriterTest {
    @Test fun focusLossInterruptsBackpressureEvenIfGainArrivesBeforeTheWorkerWakes() {
        val epochs = PcmEpoch()
        val packet = epochs.current
        val focus = epochs.focusId
        var writes = 0
        PcmWriter.drain(1920, { packet != epochs.current }, { 0L }, { ms ->
            check(ms == 5L)
            check(epochs.acceptFocus(focus, lost = true))
            check(epochs.acceptFocus(focus, lost = false))
        }, { false }, { _, _ -> }) { _, _ ->
            check(++writes == 1)
            0
        }
        check(writes == 1 && epochs.current == packet + 1)
    }

    @Test fun flushKeepsFocusButMuteInvalidatesOldListenerBeforeReacquisition() {
        val epochs = PcmEpoch()
        val original = epochs.focusId
        epochs.invalidate() // flush keeps the request
        check(epochs.acceptFocus(original, lost = false))
        val flushed = epochs.current
        check(epochs.acceptFocus(original, lost = true) && epochs.current == flushed + 1)
        epochs.invalidate(abandonFocus = true)
        epochs.invalidate() // unmute
        val replacement = epochs.current
        check(!epochs.acceptFocus(original, lost = true))
        check(!epochs.acceptFocus(original, lost = false))
        check(epochs.acceptFocus(epochs.focusId, lost = false))
        check(epochs.current == replacement)
    }

    @Test fun partialWritesAndBackpressureKeepStereoFrameBoundaries() {
        val returns = ArrayDeque(listOf(576, 0, 384, 0, 956, 0, 4))
        val offsets = mutableListOf<Int>()
        val waits = mutableListOf<Long>()
        var frames = 0
        PcmWriter.drain(1920, { false }, { waits.sum() }, { waits.add(it) }, { false },
            { n, short ->
                frames += n
                check(short == (frames < 480))
            }) { offset, size ->
            check(offset + size == 1920)
            offsets.add(offset)
            returns.removeFirst()
        }
        check(offsets == listOf(0, 576, 576, 960, 960, 1916, 1916))
        check(waits == listOf(5L, 5L, 1L) && frames == 480)
    }

    @Test fun closeAndEpochChangeInterruptRetries() {
        for (close in listOf(true, false)) {
            var epoch = 4
            var closed = false
            var calls = 0
            var time = 0L
            PcmWriter.drain(1920, { closed || epoch != 4 }, { time }, { ms ->
                time += ms
                if (close) closed = true else epoch++
            }, { false }, { _, _ -> }) { _, _ -> if (++calls == 1) 384 else 0 }
            check(time == 5L && calls == 2)
        }
    }

    @Test fun invalidationDuringWriteCannotStartPlaybackOrReopen() {
        for (result in listOf(0, 384, -6)) {
            var cancelled = false
            PcmWriter.drain(1920, { cancelled }, { 0L }, { error("wait") }, { error("reopen") },
                { _, _ -> error("play") }) { _, _ ->
                cancelled = true
                result
            }
        }
    }

    @Test fun closeDuringReopenDoesNotWriteToReplacementTrack() {
        var closed = false
        var writes = 0
        PcmWriter.drain(1920, { closed }, { 0L }, { error("wait") }, {
            closed = true
            true
        }, { _, _ -> error("play") }) { _, _ ->
            writes++
            -6
        }
        check(writes == 1)
    }

    @Test fun routeChangeResumesOnlyUnwrittenTailOfAdjustedBlock() {
        var frames = 0
        val offsets = mutableListOf<Int>()
        val returns = ArrayDeque(listOf(960, -6, 1920, 1920))
        PcmWriter.drain(4800, { false }, { 0L }, { error("wait") }, { error ->
            check(error == -6 && frames == 240)
            frames = 0
            true
        }, { n, _ -> frames += n }) { offset, size ->
            check(offset + size == 4800)
            offsets.add(offset)
            returns.removeFirst()
        }
        check(frames == 960 && offsets == listOf(0, 960, 960, 2880))
    }

    @Test fun invalidWritesAndRepeatedDeviceLossAreFatal() {
        for (result in listOf(3, 1924, -2, -6)) {
            var attempts = 0
            val failure = runCatching {
                PcmWriter.drain(1920, { false }, { 0L }, { error("wait") }, { it == -6 },
                    { _, _ -> throw AssertionError("invalid write accepted") }) { _, _ ->
                    attempts++
                    result
                }
            }.exceptionOrNull()
            check(failure is IllegalStateException)
            check(attempts == if (result == -6) 2 else 1)
        }
    }

    @Test fun stallHasBoundedDeadlineWhichRestartsOnlyOnProgress() {
        var time = 0L
        val failure = runCatching {
            PcmWriter.drain(1920, { false }, { time }, { time += it },
                { false }, { _, _ -> }) { offset, _ ->
                if (time == 1495L && offset == 0) 960 else 0
            }
        }.exceptionOrNull()
        check(failure is IllegalStateException && time == 2995L)
    }
}
