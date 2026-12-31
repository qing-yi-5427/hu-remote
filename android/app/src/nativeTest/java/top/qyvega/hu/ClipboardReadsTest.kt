package top.qyvega.hu

import org.junit.Assert.*
import org.junit.Test
import top.qyvega.hu.ClipboardReads.Purpose

class ClipboardReadsTest {
    private class Session {
        var now = 1_000L
        var foreground = true
        var focusVersion = 0L
        var serial = 1L
        var allowed = true
        var admit = true
        var sent = 0
        val pending = ArrayDeque<() -> Unit>()
        val reads = ClipboardReads(
            { now }, { allowed && it.serial == serial }, { if (foreground) focusVersion else null },
            { if (admit) sent++; admit }, { pending.addLast(it) },
        )

        fun send(purpose: Purpose = Purpose.MANUAL, deadline: Long = now + 1800L) =
            reads.request(purpose, serial, deadline)

        fun runDelay() {
            now += 160
            pending.removeFirst().invoke()
        }
    }

    @Test fun anAmbiguousNoticeDoesNotPopOrDeliverAndDoesNotExtendTheWindow() {
        for (purpose in Purpose.values()) with(Session()) {
            assertTrue(send(purpose))
            repeat(3) { reads.ambiguous() }
            assertTrue(reads.pending(serial, purpose))
            assertEquals(1, pending.size)
            assertEquals(1, sent)
            runDelay()
            assertEquals(2, sent)
            reads.ambiguous()
            assertTrue(pending.isEmpty())
            val answer = checkNotNull(reads.take(true))
            assertEquals(purpose, answer.purpose)
            assertEquals(2800L, answer.deadline)
            assertEquals(serial, answer.serial)
            assertFalse(reads.pending(serial))
            assertNull(reads.take(true))
            assertEquals(2, sent)
        }
    }

    @Test fun aReplyInTheQuietPeriodSuppressesTheRepeat() = with(Session()) {
        assertTrue(send())
        reads.ambiguous()
        assertNotNull(reads.take(true))
        runDelay()
        assertEquals(1, sent)
        assertFalse(reads.pending(serial))
    }

    @Test fun vetoRecheckedAtSendAndNoBackgroundRead() {
        for (state in 0..6) with(Session()) {
            assertTrue(send())
            reads.ambiguous()
            when (state) {
                0 -> foreground = false
                1 -> allowed = false
                2 -> serial++
                3 -> now += 1640L
                4 -> reads.clear()
                5 -> admit = false
                6 -> focusVersion++
            }
            runDelay()
            assertEquals(1, sent)
        }
        with(Session()) {
            assertTrue(send())
            foreground = false
            reads.ambiguous()
            assertTrue(pending.isEmpty())
        }
    }

    @Test fun aNewFocusWindowCannotResubmitAnOlderRead() = with(Session()) {
        assertTrue(send(Purpose.COPY))
        focusVersion++
        reads.ambiguous()
        assertTrue(pending.isEmpty())
        assertEquals(1, sent)
    }

    @Test fun aRepeatedReplyCannotBecomeTheNextFinderResult() = with(Session()) {
        assertTrue(send(Purpose.AUTO))
        reads.ambiguous()
        runDelay()
        assertEquals(Purpose.AUTO, reads.take(true)?.purpose)
        serial++
        assertTrue(send(Purpose.FINDER))
        assertNull(reads.take(true))
        assertEquals(1, pending.size)
        assertTrue(reads.pending(serial, Purpose.FINDER))
        assertEquals(Purpose.FINDER, reads.take(true)?.purpose)
        runDelay()
        assertEquals(3, sent)
    }

    @Test fun aMissingOriginalReplyCanLeaveTheCopyInTheExpiredSlot() = with(Session()) {
        assertTrue(send(Purpose.COPY))
        reads.ambiguous()
        runDelay()
        assertEquals(Purpose.COPY, reads.take(true)?.purpose)
        serial++
        assertTrue(send(Purpose.MANUAL))
        // The actual manual response falls in the now retired copy slot.
        assertNull(reads.take(true))
        runDelay()
        assertEquals(4, sent)
        assertEquals(Purpose.MANUAL, reads.take(true)?.purpose)
        assertFalse(reads.pending(serial))
        assertNull(reads.take(true))
    }

    @Test fun aLocalVetoOrExpiredWindowDoesNotPopOtherReads() = with(Session()) {
        assertTrue(send(Purpose.AUTO, 1100L))
        now = 1100
        assertFalse(reads.pending(serial))
        assertTrue(send(Purpose.AUTO))
        assertNull(reads.take(true))
        runDelay()
        assertEquals(3, sent)
        serial++
        assertNull(reads.take(true))
        assertNull(reads.take(true))
        assertTrue(pending.isEmpty())
    }

    @Test fun noTrafficForSilenceOrPermissionRevocation() = with(Session()) {
        assertTrue(send(Purpose.AUTO))
        serial++
        assertTrue(send(Purpose.COPY))
        assertNull(reads.take(false))
        assertTrue(pending.isEmpty())
        assertTrue(reads.pending(serial))
        assertEquals(2, sent)
        reads.clear()
        reads.ambiguous()
        assertTrue(pending.isEmpty())
    }

    @Test fun queuesAndAdmissionStayBounded() = with(Session()) {
        admit = false
        assertFalse(send())
        assertFalse(reads.pending(serial))
        admit = true
        repeat(48) { assertTrue(send()) }
        assertFalse(send())
        reads.ambiguous()
        runDelay()
        assertEquals(48, sent)
        repeat(48) { assertNotNull(reads.take(true)) }
        assertNull(reads.take(true))
        assertFalse(send(deadline = now))
        assertTrue(send())
    }
}
