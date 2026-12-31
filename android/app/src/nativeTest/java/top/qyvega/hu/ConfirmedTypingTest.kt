package top.qyvega.hu

import org.junit.Assert.*
import org.junit.Test

class ConfirmedTypingTest {
    @Test fun unicodeAndByteLimitMatchLoginAndTemporaryBytesAreErased() {
        val sample = "Aé界😀\r\n\t" + ".".repeat(50)
        lateinit var captured: ByteArray
        val send = ConfirmedTyping(17, { true }) { serial, bytes ->
            assertEquals(17L, serial)
            assertEquals(63, bytes.size)
            assertEquals(sample, bytes.decodeToString())
            captured = bytes
            true
        }
        assertTrue(send(sample))
        assertTrue(captured.all { it == 0.toByte() })
        assertFalse(send(sample))
        for (value in listOf("", "\u0000", sample + "x", "界".repeat(22), "\ud800", "x\udfff")) {
            assertFalse(ConfirmedTyping(1, { true }) { _, _ -> error("Unexpected submission") }(value))
        }
    }

    @Test fun lostFocusOrMissingPermitCannotBeRetried() {
        var visible = false
        fun capture(serial: Long) = ConfirmedTyping(serial, { visible }) { _, _ -> error("Unexpected submission") }
        val send = capture(4)
        assertFalse(send("x"))
        visible = true
        assertFalse(send("x"))
        assertFalse(capture(0)("x"))
    }

    @Test fun staleOrThrowingWriterConsumesTheApprovalAndClearsTheBuffer() {
        for (exception in listOf(true, false)) {
            lateinit var captured: ByteArray
            val send = ConfirmedTyping(7, { true }) { _, bytes ->
                captured = bytes
                if (exception) error("Simulated writer failure")
                false
            }
            if (exception) assertTrue(runCatching { send("y") }.isFailure) else assertFalse(send("y"))
            assertTrue(captured.all { it == 0.toByte() })
            assertFalse(send("z"))
        }
    }
}
