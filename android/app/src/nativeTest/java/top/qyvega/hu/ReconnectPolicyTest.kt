package top.qyvega.hu

import org.junit.Assert.*
import org.junit.Test

class ReconnectPolicyTest {
    @Test fun initialFailureAndPostAuthenticationLossAreDistinct() {
        val direct = ReconnectPolicy(false)
        assertNull(direct.next(1_000,0,true,false))
        assertNull(direct.next(1_000,0,false,false))
        assertEquals(500L,direct.next(2_000,1_200,false,false))
        assertNull(direct.next(3_999,3_000,false,false))
        assertEquals(1000L,direct.next(4_000,0,true,false))
        assertEquals(2000L,direct.next(5_000,0,true,false))
        assertEquals(500L,direct.next(75_100,15_100,false,false))
    }

    @Test fun virtualRetirementAndRetryBudgetAreBounded() {
        val virtual = ReconnectPolicy(true)
        assertEquals(6000L,virtual.next(1_000,0,false,true))
        assertNull(virtual.next(7_000,0,false,true))
        for (retry in 2..10) {
            assertEquals(if (retry <= 4) 6000L else 10000L,
                virtual.next(retry*10_000L,0,true,false))
        }
        assertNull(virtual.next(110_000,0,true,false))
    }
}
