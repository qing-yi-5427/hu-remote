package top.qyvega.hu

import android.os.SystemClock
import androidx.test.platform.app.InstrumentationRegistry
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Before
import org.junit.Test
import java.io.Closeable
import java.net.InetAddress
import java.net.ServerSocket
import java.net.Socket
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger

/** Disposable loopback proxy. Replacing a synthetic network connection must
 * exercise the actual TCP cancellation and credential retry paths. */
internal class FixtureLink(address: String = "127.0.0.1") : Closeable {
    private val listener = ServerSocket(0, 2, InetAddress.getByName(address))
    private val service = Executors.newCachedThreadPool()
    private val sockets = CopyOnWriteArrayList<Socket>()
    val count = AtomicInteger()
    val port = listener.localPort

    init {
        service.execute {
            runCatching {
                while (!listener.isClosed) {
                    val client = listener.accept().also { sockets.add(it) }
                    val peer = Socket("127.0.0.1", 15900).also { sockets.add(it) }
                    count.incrementAndGet()
                    fun send(from: Socket, to: Socket) = service.execute {
                        try { from.getInputStream().copyTo(to.getOutputStream()) }
                        catch (_: java.io.IOException) { }
                        finally { from.close(); to.close() }
                    }
                    send(client,peer)
                    send(peer,client)
                }
            }
        }
    }

    fun drop() { sockets.forEach { it.close() } }

    override fun close() {
        listener.close()
        drop()
        service.shutdownNow()
        assertTrue(service.awaitTermination(5,TimeUnit.SECONDS))
    }
}

class NativeSessionAndroidTest {
    private val context = InstrumentationRegistry.getInstrumentation().targetContext
    private val local = InetAddress.getByName("127.0.0.1")
    private val settings = JSONObject().put("user","fixture").put("auth","account")
        .put("mode","share").put("codec","h264").put("reduced",false)
        .put("readOnly",false).put("observing",false).toString()

    @Before fun verifyEnvironment() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("huMacFixture") == "true")
        assertTrue(BuildConfig.DEBUG && isTestEmulator())
    }

    private class Probe : NativeEvents {
        val first = CountDownLatch(1)
        val phases = CopyOnWriteArrayList<Int>()
        override fun frame() = first.countDown()
        override fun event(kind: Int, number: Long, text: String?, bytes: ByteArray?) {
            if (kind == 19 || kind == 1) phases.add(kind)
        }
        override fun media(generation: Long, kind: Int, first: Int, second: Int, third: Int, words: IntArray?) =
            error("Standard sessions cannot open a media channel")
    }

    @Test fun opaqueEpochIsolatesInputAndErasesSecret() {
        Relay.forget(context,"127.0.0.1",15900)
        val secret = "fixture-pass".toByteArray()
        val probe = Probe()
        val pool = Executors.newSingleThreadExecutor()
        val route = Relay.start(context,"127.0.0.1",15900)
        val id = route.handle
        try {
            val worker = pool.submit<Int> { SessionNative.run(id,7,settings,secret,probe) }
            assertTrue(probe.first.await(10,TimeUnit.SECONDS))
            assertEquals(listOf(19, 1), probe.phases)
            assertTrue(secret.all { it == 0.toByte() })
            assertTrue(SessionNative.isDesktop(id,7))
            assertFalse(SessionNative.isDesktop(id,6))
            assertEquals(0L, SessionNative.confirmTyping(id,6))
            assertFalse(SessionNative.confirmedText(id,6,1L,"x".toByteArray()))
            val edges = intArrayOf(97,-97)
            assertTrue(SessionNative.keys(id,7,edges))
            assertFalse(SessionNative.keys(id,6,edges))
            assertFalse(SessionNative.keys(id,8,edges))
            assertTrue(SessionNative.observe(id,7,true))
            assertFalse(SessionNative.keys(id,7,edges))
            assertTrue(SessionNative.observe(id,7,false))
            assertTrue(SessionNative.keys(id,7,edges))
            route.close()
            worker.get(5,TimeUnit.SECONDS)
            assertFalse(SessionNative.keys(id,7,edges))
        } finally {
            route.close()
            pool.shutdownNow()
        }
    }

    @Test fun noFallbackWhileAnAcceptedTcpPeerIsSilent() {
        ServerSocket(0,1,local).use { listener ->
            listener.soTimeout = 5000
            val pool = Executors.newSingleThreadExecutor()
            val route = Relay.start(context,"127.0.0.1",listener.localPort,allowSshFallback = true)
            try {
                val probe = Probe()
                val worker = pool.submit<Int> {
                    SessionNative.run(route.handle,1,settings,"fixture-pass".toByteArray(),probe)
                }
                listener.accept().use {
                    SystemClock.sleep(100)
                    assertFalse(route.claimSshFallback())
                    route.close()
                    worker.get(3,TimeUnit.SECONDS)
                    assertTrue(probe.phases.isEmpty())
                    assertFalse(route.claimSshFallback())
                }
            } finally {
                route.close()
                pool.shutdownNow()
            }
        }
    }

    @Test fun dialFailureEnablesExactlyOneTunnelClaim() {
        val free = ServerSocket(0,1,local).use { it.localPort }
        Relay.start(context,"127.0.0.1",free,allowSshFallback = true).use { route ->
            assertFalse(route.claimSshFallback())
            assertEquals(1,SessionNative.run(route.handle,1,settings,"fixture-pass".toByteArray(),Probe()))
            assertTrue(route.claimSshFallback())
            assertFalse(route.claimSshFallback())
        }
    }

    @Test fun encryptedIpv6LoopbackCannotAcquireAnSshFallback() {
        FixtureLink("::1").use { link ->
            Relay.forget(context,"::1",link.port)
            val pool = Executors.newSingleThreadExecutor()
            Relay.start(context,"::1",link.port,allowSshFallback = true).use { route ->
                try {
                    val probe = Probe()
                    val worker = pool.submit<Int> {
                        SessionNative.run(route.handle,2,settings,"fixture-pass".toByteArray(),probe)
                    }
                    assertTrue(probe.first.await(10,TimeUnit.SECONDS))
                    assertFalse(route.claimSshFallback())
                    link.drop()
                    worker.get(5,TimeUnit.SECONDS)
                    assertFalse(route.claimSshFallback())
                } finally { pool.shutdownNow() }
            }
            Relay.forget(context,"::1",link.port)
        }
    }
}
