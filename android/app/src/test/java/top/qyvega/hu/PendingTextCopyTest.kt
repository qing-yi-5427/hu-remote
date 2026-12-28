package top.qyvega.hu

import org.junit.Assert.*
import org.junit.Test

class PendingTextCopyTest {
    private val p=PendingTextCopy()

    private fun confirmed(id:Long,stamp:Long,now:Long) {
        p.begin(id,stamp,now)
        p.confirm(id,now)
    }

    @Test fun onlyAnOnTimeResultWithAKnownBaselineCanWaitForSlowAppSwitches() {
        confirmed(1,60,100)
        assertTrue(p.reply(1,"ready",350,waitForFocus=true))
        assertFalse(p.reply(1,"duplicate",2900,waitForFocus=true))
        assertEquals(8100L-3000L,p.remaining(3000))
        assertEquals("ready",p.take(60,4800))
        confirmed(2,60,5000)
        assertFalse(p.reply(2,"late",6800,waitForFocus=true))
        assertNull(p.take(60,6850))
        confirmed(3,-1,7000)
        assertFalse(p.reply(3,"unknown",7200,waitForFocus=true))
        assertNull(p.take(-1,7300))
        assertNull(p.take(-1,9000))
    }

    @Test fun aNewLocalSendWaitsForTheCorrectKeyButNeverAcceptsItsStaleReply() {
        p.begin(7, 100, 0)
        p.discard()
        p.confirm(6, 410)
        assertTrue(p.awaitingDispatch(460))
        p.confirm(7, 500)
        assertFalse(p.awaitingDispatch(501))
        assertFalse(p.reply(7, "old", 550))
        p.begin(8, 101, 600)
        p.discard()
        assertTrue(p.awaitingDispatch(2399))
        assertFalse(p.awaitingDispatch(2400))
        p.begin(9, 102, 3000)
        p.discard()
        p.cancel(9)
        assertFalse(p.awaitingDispatch(3001))
    }

    @Test fun emptyClipboardRequiresUninterruptedFocus() {
        p.begin(1,-1,100)
        p.focusLost(false)
        p.confirm(1,150)
        assertFalse(p.reply(1,"late acknowledgement",200))
        confirmed(2,-1,300)
        p.focusLost(false)
        assertFalse(p.reply(2,"after return",400))
        confirmed(3,-1,500)
        assertTrue(p.reply(3,"before switch",600))
        p.focusLost(false)
        assertNull(p.take(-1,700))
        assertFalse(p.awaitingTextWrite)
        confirmed(4,-1,800)
        assertTrue(p.reply(4,"still foreground",900))
        assertEquals("still foreground",p.take(-1,950))
    }

    @Test fun focusChangesNeverRearmAnOldResultOrExtendItsDeadline() {
        confirmed(1,40,100)
        p.focusLost(false)
        assertTrue(p.reply(1,"copy",350,waitForFocus=true))
        p.focusLost(false)
        assertEquals(7600L,p.remaining(500))
        p.focusLost(true)
        assertNull(p.take(40,600))
        p.confirm(1,650)
        assertFalse(p.reply(1,"locked",700))
        assertTrue(p.active(1899))
        assertFalse(p.active(1900))
    }

    @Test fun changedLocalClipOnRetryWinsAndBlocksStaleAutomaticReplies() {
        confirmed(1,40,100)
        assertTrue(p.reply(1,"old",300,waitForFocus=true))
        assertNull(p.take(-1,400))
        assertNull(p.take(41,480))
        assertFalse(p.awaitingTextWrite)
        assertTrue(p.active(500))
        assertFalse(p.active(1900))
        assertNull(p.take(40,550))
    }

    @Test fun failedNewBaselineReadCannotLeaveAnOlderReplyArmed() {
        confirmed(1,40,100)
        assertTrue(p.reply(1,"old",300))
        p.discard()
        assertNull(p.take(40,400))
        p.confirm(1,450)
        assertFalse(p.reply(1,"duplicate",500))
    }

    @Test fun deferredTextCannotOverwriteNewLocalDataOrOutliveItsSession() {
        confirmed(1,60,100)
        p.reply(1,"old",350,waitForFocus=true)
        assertNull(p.take(61,5100))
        confirmed(2,70,6000)
        p.reply(2,"old",6300,waitForFocus=true)
        assertNull(p.take(70,14000))
        confirmed(3,80,15000)
        p.reply(3,"old",15300,waitForFocus=true)
        p.cancel()
        assertNull(p.take(80,17500))
    }

    @Test fun automaticRepliesStayBlockedOnlyDuringTheOriginalWindow() {
        assertFalse(p.active(0))
        p.begin(5,60,100)
        assertTrue(p.active(100))
        p.confirm(5,500)
        p.reply(5,"new",1400)
        assertTrue(p.active(1899))
        assertFalse(p.active(1900))
        p.begin(6,60,2000)
        p.cancel(6)
        assertFalse(p.active(2001))
    }

    @Test fun acknowledgementNeverCreatesOrRevivesACopy() {
        p.confirm(1,100)
        p.reply(1,"unsolicited",150)
        assertNull(p.take(7,160))
        p.begin(4,7,200)
        p.reply(4,"unconfirmed",300)
        assertNull(p.take(7,400))
        p.cancel(4)
        p.confirm(4,500)
        p.reply(4,"late",550)
        assertNull(p.take(7,600))
    }

    @Test fun rendererDelayDoesNotMoveTheBaselineOrDeadline() {
        p.begin(5,60,100)
        p.confirm(5,1850)
        p.reply(5,"stale",1870)
        assertNull(p.take(63,1880))
        p.begin(6,60,2000)
        p.confirm(6,3750)
        p.reply(6,"stale",3790)
        assertNull(p.take(60,3800))
    }

    @Test fun missingDescriptionAfterFocusCannotOverwriteOrLoseAnUnchangedClipboard() {
        confirmed(4,55,100)
        p.reply(4,"copied",300)
        assertNull(p.take(-1,400))
        assertTrue(p.awaitingTextWrite)
        assertEquals("copied",p.take(55,500))
        confirmed(5,55,600)
        p.reply(5,"old",700)
        assertNull(p.take(-1,800))
        assertNull(p.take(56,1000))
        assertFalse(p.awaitingTextWrite)
    }

    @Test fun clearingTheClipboardDoesNotGrantPermissionToOverwriteIt() {
        confirmed(1,55,100)
        p.reply(1,"older",200)
        assertNull(p.take(-1,300))
        assertNull(p.take(-1,1900))
        assertFalse(p.awaitingTextWrite)
        confirmed(2,-1,2000)
        p.reply(2,"explicit from empty",2300)
        assertEquals("explicit from empty",p.take(-1,2400))
    }

    @Test fun returnFromAnotherWindow() {
        confirmed(5,60,100)
        p.reply(5,"互",300)
        assertEquals("互",p.take(60,1600))
        assertNull(p.take(60,1601))
    }
    @Test fun neverReplaceMoreRecentLocalCopy() {
        confirmed(5,60,100)
        p.reply(5,"旧",300)
        assertNull(p.take(63,350))
        assertNull(p.take(60,400))
    }
    @Test fun doNotGuessWhenAndroidWithholdsTimestamp() {
        confirmed(1,Long.MIN_VALUE,100)
        p.reply(1,"旧",300)
        assertNull(p.take(-1,400))
    }
    @Test fun lateResponseCannotLeakIntoAnotherRequest() {
        confirmed(5,60,100)
        confirmed(7,60,200)
        p.reply(5,"旧",300)
        p.cancel(5)
        assertNull(p.take(60,400))
        p.reply(7,"新",500)
        assertEquals("新",p.take(60,600))
    }
    @Test fun expiryAndCancellation() {
        confirmed(1,10,100)
        p.reply(1,"value",500)
        assertNull(p.take(10,1900))
        confirmed(2,10,2000)
        p.cancel()
        p.reply(2,"value",2200)
        assertNull(p.take(10,2300))
    }
    @Test fun rejectMalformedAndOversizeText() {
        confirmed(2,10,100)
        p.reply(2,"a\u0000b",200)
        p.reply(2,"x".repeat(262145),300)
        assertNull(p.take(10,500))
    }
}
