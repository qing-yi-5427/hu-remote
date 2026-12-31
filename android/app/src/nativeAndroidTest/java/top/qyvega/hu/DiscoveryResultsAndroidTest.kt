package top.qyvega.hu

import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.os.Build
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.*
import org.junit.Test
import java.net.InetAddress
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit

@Suppress("DEPRECATION")
class DiscoveryResultsAndroidTest {
    @Test fun transientFailureDoesNotBlockOtherMacsOrRestoreAnOldAddress() {
        val requests = LinkedBlockingQueue<Pair<NsdServiceInfo, NsdManager.ResolveListener>>()
        val updates = LinkedBlockingQueue<List<Nearby>>()
        val scan = DiscoveryResults({ updates.add(it) }, { error("unexpected failure") }) { info, reply ->
            requests.add(info to reply)
        }
        fun mac(name: String, ip: String) = NsdServiceInfo().apply {
            serviceName = name
            port = 5900
            val address = InetAddress.getByName(ip)
            if (Build.VERSION.SDK_INT >= 34) hostAddresses = listOf(address) else host = address
        }
        fun next() = checkNotNull(requests.poll(4, TimeUnit.SECONDS))
        val first = mac("Desk", "192.0.2.1")
        val old = mac("Mini", "192.0.2.2")
        val current = mac("Mini", "192.0.2.3")
        try {
            scan.onServiceFound(first)
            scan.onServiceFound(old)
            next().second.onResolveFailed(first, NsdManager.FAILURE_INTERNAL_ERROR)
            val (info, reply) = next()
            assertSame(old, info)
            scan.onServiceLost(old)
            scan.onServiceFound(current)
            reply.onServiceResolved(old)
            val expected = mutableSetOf(first, current)
            repeat(2) {
                val (request, callback) = next()
                assertTrue(expected.remove(request))
                callback.onServiceResolved(request)
            }
            assertTrue(checkNotNull(updates.poll(4, TimeUnit.SECONDS)).none { it.ip == "192.0.2.2" })
            assertEquals(listOf(Nearby("Desk","192.0.2.1",5900), Nearby("Mini","192.0.2.3",5900)),
                updates.poll(4, TimeUnit.SECONDS))
        } finally {
            InstrumentationRegistry.getInstrumentation().runOnMainSync { scan.close() }
        }
    }
}
