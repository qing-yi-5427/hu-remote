package top.qyvega.hu

import androidx.test.platform.app.InstrumentationRegistry
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Before
import org.junit.Test
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.net.InetAddress
import java.net.ServerSocket
import java.net.SocketTimeoutException
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger

/** Check the actual JNI reader and encrypted wire against private synthetic content. */
class NativeTransferAndroidTest {
    private val context = InstrumentationRegistry.getInstrumentation().targetContext
    private val options get() = JSONObject().put("user","fixture").put("auth","account")
        .put("mode","share").put("codec","h264").put("reduced",false)
        .put("readOnly",false).put("observing",false)

    @Before fun verify() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("huMacFixture") == "true")
        assertTrue(BuildConfig.DEBUG && isTestEmulator())
    }

    private class Events : NativeEvents {
        val ready = CountDownLatch(1)
        val transfers = LinkedBlockingQueue<Pair<Int,Long>>()
        @Volatile var progressTicket = 0L
        override fun frame() = ready.countDown()
        override fun media(generation: Long, kind: Int, first: Int, second: Int, third: Int, words: IntArray?) =
            error("unexpected media")
        override fun event(kind: Int, number: Long, text: String?, bytes: ByteArray?) {
            if (kind == 10) progressTicket = if (bytes?.size == 8) java.nio.ByteBuffer.wrap(bytes).long else -1L
            if (kind in 11..13) transfers.add(kind to number)
        }

        fun take(kind: Int, seconds: Long = 10): Long {
            val reply = checkNotNull(transfers.poll(seconds,TimeUnit.SECONDS))
            assertEquals(kind,reply.first)
            return reply.second
        }
    }

    @Test fun unavailableExplicitHevcNeverSendsLoginOrOffersAvc() {
        val local = InetAddress.getByName("127.0.0.1")
        ServerSocket(0,1,local).use { listener ->
            listener.soTimeout = 400
            Relay.start(context,"127.0.0.1",listener.localPort).use { route ->
                val request = options.put("mode","highperf").put("codec","hevc").put("videoFormats",1)
                val secret = "fixture-pass".toByteArray()
                val pool = Executors.newSingleThreadExecutor()
                try {
                    val worker = pool.submit<Int> { SessionNative.run(route.handle,1,request.toString(),secret,Events()) }
                    assertEquals(7,worker.get(3,TimeUnit.SECONDS))
                    assertTrue(secret.all { it == 0.toByte() })
                    try { listener.accept().use { fail("connected before checking decoder") } }
                    catch (_: SocketTimeoutException) {}
                } finally { pool.shutdownNow() }
            }
        }
    }

    @Test fun partialReadsRoundTripAndChangedOrCancelledProvidersNeverFinish() {
        Relay.forget(context,"127.0.0.1",15900)
        val pool = Executors.newFixedThreadPool(2)
        val events = Events()
        val route = Relay.start(context,"127.0.0.1",15900)
        val id = route.handle
        val gate = CountDownLatch(1)
        fun send(size: Int, input: InputStream): Boolean {
            val ticket = SessionNative.invalidate(id,1,false)
            return input.use {
                val stage = if (size < 0) SessionNative.stage(context) else null
                SessionNative.source(id,1,false,ticket,"native.dat","/Users/fixture/Downloads",size.toLong(),it,stage)
                    .also { if (stage != null) assertFalse(File(stage).exists()) }
            }
        }
        fun receive(contents: ByteArray) {
            val path = "/Users/fixture/Downloads/native.dat"
            val stage = SessionNative.stage(context)
            val ticket = SessionNative.invalidate(id,1,false)
            assertFalse(SessionNative.download(id,1,ticket - 1,path,stage))
            assertFalse(File(stage).exists())
            assertTrue(SessionNative.download(id,1,ticket,path,stage))
            assertFalse(File(stage).exists())
            val file = events.take(12)
            val output = ByteArrayOutputStream()
            assertEquals(contents.size,file.toInt())
            val token = (file ushr 32).toInt()
            assertTrue(SessionNative.destination(id,1,token,output))
            assertFalse(SessionNative.destination(id,1,token,output))
            assertArrayEquals(contents,output.toByteArray())
        }
        try {
            val worker = pool.submit<Int> {
                SessionNative.run(id,1,options.toString(),"fixture-pass".toByteArray(),events)
            }
            assertTrue(events.ready.await(10,TimeUnit.SECONDS))
            val original = SessionNative.exchangePermit(id,1,0)
            assertTrue(original > 0)
            assertEquals(original,SessionNative.exchangePermit(id,1,original))
            assertEquals(0L,SessionNative.exchangePermit(id,2,original))
            if (InstrumentationRegistry.getArguments().getString("huLargeExchange") == "true") {
                largeExchange(context, id, ::send) { events.take(it, 90) }
                route.close()
                worker.get(5,TimeUnit.SECONDS)
                return
            }
            // Block an unknown-size provider before admission. Returning to
            // control in the same connection must not restore the old read.
            val requested = CountDownLatch(1)
            val resume = CountDownLatch(1)
            val revoked = pool.submit<Boolean> {
                send(-1,object : ByteArrayInputStream(byteArrayOf(3,2,1)) {
                    override fun read(bytes: ByteArray, offset: Int, length: Int): Int {
                        requested.countDown()
                        check(resume.await(5,TimeUnit.SECONDS))
                        return super.read(bytes,offset,length)
                    }
                })
            }
            try {
                assertTrue(requested.await(3,TimeUnit.SECONDS))
                assertTrue(SessionNative.observe(id,1,true))
                assertEquals(0L,SessionNative.exchangePermit(id,1,original))
                assertTrue(SessionNative.observe(id,1,false))
                assertEquals(0L,SessionNative.exchangePermit(id,1,original))
            } finally { resume.countDown() }
            assertFalse(revoked.get(3,TimeUnit.SECONDS))
            val replacementPermit = SessionNative.exchangePermit(id,1,0)
            assertTrue(replacementPermit > original)
            assertEquals(0L,SessionNative.exchangePermit(id,1,-1))
            assertEquals(0L,SessionNative.exchangePermit(id,1,replacementPermit))
            assertTrue(SessionNative.exchangePermit(id,1,0) > replacementPermit)
            assertTrue(events.transfers.isEmpty())

            val contents = ByteArray(1024 * 1024 + 37) { ((it * 31 + it / 73) and 255).toByte() }
            val reads = AtomicInteger()
            val partial = object : ByteArrayInputStream(contents) {
                override fun read(bytes: ByteArray, offset: Int, length: Int): Int {
                    reads.incrementAndGet()
                    check(length <= 131072)
                    return super.read(bytes,offset,minOf(length,16381))
                }
            }
            assertTrue(send(contents.size,partial))
            assertTrue(reads.get() > 64)
            events.take(11)
            receive(contents)
            for (bytes in listOf(contents, ByteArray(0))) {
                assertTrue(send(-1,ByteArrayInputStream(bytes)))
                events.take(11)
                receive(bytes)
            }
            assertTrue(send(0,ByteArrayInputStream(ByteArray(0))))
            events.take(11)
            receive(ByteArray(0))
            val existing = File.createTempFile("hu-guard-", ".tmp", context.cacheDir)
            try {
                existing.writeText("keep")
                val ticket = SessionNative.invalidate(id,1,false)
                assertFalse(SessionNative.download(id,1,ticket,"/tmp/remote",existing.absolutePath))
                assertEquals("keep",existing.readText())
            } finally {
                assertTrue(existing.delete())
            }

            for (length in listOf(13,15)) {
                assertFalse(send(14,ByteArrayInputStream(ByteArray(length))))
                events.take(13)
            }
            assertFalse(send(10,object : InputStream() {
                override fun read(): Int = throw IOException("synthetic")
            }))
            events.take(13)

            val opened = CountDownLatch(1)
            val pending = pool.submit<Boolean> {
                send(10,object : InputStream() {
                    override fun read(): Int {
                        opened.countDown()
                        check(gate.await(6,TimeUnit.SECONDS))
                        return -1
                    }
                })
            }
            assertTrue(opened.await(3,TimeUnit.SECONDS))
            SessionNative.invalidate(id,1,false)
            // Admit another upload while the cancelled provider is still
            // blocked. Its untagged terminal must not close this new batch.
            val replacement = SessionNative.invalidate(id,1,false)
            val fresh = ByteArray(257) { (it xor 0x33).toByte() }
            ByteArrayInputStream(fresh).use {
                assertTrue(SessionNative.source(id,1,false,replacement,"native.dat",
                    "/Users/fixture/Downloads",fresh.size.toLong(),it,null))
            }
            assertFalse(pending.get(2,TimeUnit.SECONDS))
            assertEquals(replacement,events.take(11,3))
            assertEquals(replacement,events.progressTicket)
            gate.countDown()
            receive(fresh)
            assertTrue(events.transfers.isEmpty())
            route.close()
            worker.get(5,TimeUnit.SECONDS)
        } finally {
            gate.countDown()
            route.close()
            pool.shutdownNow()
            Relay.forget(context,"127.0.0.1",15900)
        }
    }
}
