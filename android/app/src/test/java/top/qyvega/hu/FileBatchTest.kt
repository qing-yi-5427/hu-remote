package top.qyvega.hu

import org.junit.Assert.*
import org.junit.Test

class FileBatchTest {
    @Test fun pickerAndFinderKeepDifferentLimits() {
        assertEquals(32, MAX_PICKED_FILES)
        assertEquals(16, MAX_RECEIVED_FILES)
    }

    @Test fun aCancelledWriterCannotConsumeItsSuccessorsName() {
        val first = FileBatch(listOf("/a/same.dat"))
        first.cancel()
        val next = FileBatch(listOf("/b/same.dat"))
        assertFalse(first.accept("same.dat"))
        assertTrue(next.accept("same.dat"))
        assertFalse(next.accept("same.dat"))
    }

    @Test fun aPreparedNameIsNotACommitPermit() {
        val first = FileBatch(listOf("/a/prepared", "/a/second"))
        assertTrue(first.accept("prepared"))
        first.cancel()
        assertFalse(first.active)
        assertFalse(first.accept("second"))
        assertFalse(FileBatch().accept("unrequested"))
    }

    @Test fun normalizedNamesRemainOrderedAndCaseSensitive() {
        val nfc = FileBatch(listOf("/a/é.dat", "/a/x.BIN"))
        assertTrue(nfc.accept("e\u0301.dat"))
        assertFalse(nfc.accept("x.bin"))
        assertFalse(FileBatch(listOf("/d/first", "/d/second")).accept("second"))
        assertFalse(FileBatch(listOf("/d/name")).accept("/d/name"))
    }
}
