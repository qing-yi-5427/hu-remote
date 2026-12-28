package top.qyvega.hu.media

import org.junit.Assert.assertEquals
import org.junit.Test

class DirectRatesTest {
    @Test fun stockVotesAt60EvenWhenThePanelIsFaster() {
        val rates = DirectRates(false)
        rates.vote(119.88f) { assertEquals(60f, it, 0f) }
        repeat(3) { rates.read(119.88f, 59.94f) }
        assertEquals(1, rates.voteCount)
        assertEquals(0, rates.voteErrors)
        assertEquals(60_000, rates.requested)
        assertEquals(119_880, rates.mode)
        assertEquals(59_940, rates.app)
        assertEquals(3, rates.reads)
        assertEquals(0, rates.changes)
    }

    @Test fun aHintDoesNotProveTheSystemGrantedTheRate() {
        val rates = DirectRates(true)
        rates.vote(120f) { assertEquals(120f, it, 0f) }
        rates.read(120f, 60f)
        assertEquals(120_000, rates.requested)
        assertEquals(60_000, rates.app)
        rates.read(120f, 120f)
        rates.read(60f, 60f)
        assertEquals(2, rates.changes)
    }

    @Test fun unconfirmedRequestsRemainObservable() {
        val rates = DirectRates(true)
        rates.vote(null) { error("surface lost") }
        rates.read(null, Float.NaN)
        assertEquals(0, rates.mode)
        assertEquals(0, rates.app)
        assertEquals(1, rates.voteErrors)
        rates.vote(360f) { assertEquals(60f, it, 0f) }
        assertEquals(2, rates.voteCount)
        assertEquals(1, rates.voteErrors)
        rates.read(144f, 144f)
        assertEquals(1, rates.changes)
    }
}
