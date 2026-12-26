package top.qyvega.hu

import java.net.Inet6Address
import java.net.InetAddress
import org.junit.Assert.*
import org.junit.Test

class DiscoveryAddressTest {
    private fun pick(vararg values: String) =
        preferredServiceAddress(values.map { InetAddress.getByName(it) })

    @Test fun prefersReachableIpv4OverLinkLocalOrIpv6() {
        assertEquals("192.0.2.8",pick("fe80::1","2001:db8::1","192.0.2.8","192.0.2.9"))
        assertEquals(InetAddress.getByName("2001:db8::1").hostAddress,pick("fe80::1","2001:db8::1"))
    }

    @Test fun rejectsLoopbackUnspecifiedMulticastAndMissingInterface() {
        assertNull(pick("127.0.0.1","::1","0.0.0.0","::","224.0.0.251","ff02::fb","fe80::2"))
        assertNull(preferredServiceAddress(emptyList()))
    }

    @Test fun retainsScopeOnIpv6OnlyLink() {
        val local=Inet6Address.getByAddress(null,InetAddress.getByName("fe80::1234").address,8)
        assertEquals(local.hostAddress,preferredServiceAddress(listOf(local)))
    }
}
