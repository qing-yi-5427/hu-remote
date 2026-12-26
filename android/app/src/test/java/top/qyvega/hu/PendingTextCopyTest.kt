package top.qyvega.hu

import org.junit.Assert.*
import org.junit.Test

class PendingTextCopyTest {
    private val p=PendingTextCopy()

    @Test fun returnFromAnotherWindow() {
        p.begin(5,60,100)
        p.reply(5,"互",300)
        assertEquals("互",p.take(60,1600))
        assertNull(p.take(60,1601))
    }
    @Test fun neverReplaceMoreRecentLocalCopy() {
        p.begin(5,60,100)
        p.reply(5,"旧",300)
        assertNull(p.take(63,350))
        assertNull(p.take(60,400))
    }
    @Test fun doNotGuessWhenAndroidWithholdsTimestamp() {
        p.begin(1,Long.MIN_VALUE,100)
        p.reply(1,"旧",300)
        assertNull(p.take(-1,400))
    }
    @Test fun lateResponseCannotLeakIntoAnotherRequest() {
        p.begin(5,60,100)
        p.begin(7,60,200)
        p.reply(5,"旧",300)
        p.cancel(5)
        assertNull(p.take(60,400))
        p.reply(7,"新",500)
        assertEquals("新",p.take(60,600))
    }
    @Test fun expiryAndCancellation() {
        p.begin(1,10,100)
        p.reply(1,"value",500)
        assertNull(p.take(10,1900))
        p.begin(2,10,2000)
        p.cancel()
        p.reply(2,"value",2200)
        assertNull(p.take(10,2300))
    }
    @Test fun rejectMalformedAndOversizeText() {
        p.begin(2,10,100)
        p.reply(2,"a\u0000b",200)
        p.reply(2,"x".repeat(262145),300)
        assertNull(p.take(10,500))
    }
}
