package top.qyvega.hu.input

import org.junit.Assert.*
import org.junit.Test

class ImeEditsTest {
    @Test fun utf16AndCodePointCountsDifferForSupplementaryCharacters() {
        val value = "A😀B"
        assertEquals(ImeEdits.Deletion(1,3,3,3), ImeEdits.deletion(value,3,3,2,0,false))
        assertEquals(ImeEdits.Deletion(1,3,3,3), ImeEdits.deletion(value,3,3,1,0,false))
        assertEquals(ImeEdits.Deletion(0,3,3,3), ImeEdits.deletion(value,3,3,2,0,true))
        assertEquals(ImeEdits.Deletion(1,1,1,3), ImeEdits.deletion(value,1,1,0,1,false))
        assertEquals(ImeEdits.Deletion(1,1,1,4), ImeEdits.deletion(value,1,1,0,2,true))
    }

    @Test fun deletionHonorsAReversedSelectionAndClipsToKnownText() {
        assertEquals(ImeEdits.Deletion(0,1,4,6),ImeEdits.deletion("abcdef",4,1,25,25,true))
        assertNull(ImeEdits.deletion("😀",1,1,1,0,true))
        assertNull(ImeEdits.deletion("abc",-1,-1,1,0,false))
        assertNull(ImeEdits.deletion("abc",1,4,1,0,false))
    }

    @Test fun substitutionsOnlyOperateOnTheCurrentComposition() {
        assertEquals("互",ImeEdits.replacement("hu",0,2,"互"))
        assertEquals("a互b",ImeEdits.replacement("ahub",3,1,"互"))
        assertEquals("🙂",ImeEdits.replacement("",0,0,"🙂"))
        assertNull(ImeEdits.replacement("😀",0,1,"x"))
        assertNull(ImeEdits.replacement("",0,4,"stale"))
    }
}
