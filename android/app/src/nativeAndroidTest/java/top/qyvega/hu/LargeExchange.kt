package top.qyvega.hu

import android.content.Context
import android.os.Bundle
import android.os.Debug
import android.os.SystemClock
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.*
import java.io.File
import java.io.InputStream
import java.io.OutputStream
import java.security.MessageDigest

private const val LIMIT = 128 * 1024 * 1024
private const val BLOCK = 32 * 1024

/** Non-seekable, ordered blocks. The host checks every byte independently. */
private class SyntheticDocument : InputStream() {
    private val block = ByteArray(BLOCK) { ((it * 31 + it / 73) and 255).toByte() }
    val hash = MessageDigest.getInstance("SHA-256")
    var sent = 0
        private set

    override fun read(): Int = error("unexpected byte-at-a-time provider read")
    override fun read(bytes: ByteArray, offset: Int, length: Int): Int {
        check(length in 0..131072)
        if (length == 0) return 0
        if (sent == LIMIT) return -1
        val position = sent % BLOCK
        if (position == 0) {
            val index = sent / BLOCK
            for (i in 0..3) block[i] = (index ushr (i * 8)).toByte()
        }
        // A provider need not fill a full read. Split blocks across JNI calls.
        val count = minOf(length, BLOCK - position, 23457)
        block.copyInto(bytes, offset, position, position + count)
        hash.update(block, position, count)
        sent += count
        return count
    }
}

private class VerifiedSink : OutputStream() {
    val hash = MessageDigest.getInstance("SHA-256")
    var received = 0
        private set

    override fun write(value: Int) = error("unexpected byte-at-a-time provider write")
    override fun write(bytes: ByteArray, offset: Int, length: Int) {
        check(length in 0..131072 && length <= LIMIT - received)
        hash.update(bytes, offset, length)
        received += length
    }
}

private fun memory(): List<Long> {
    val fields = File("/proc/self/status").useLines { lines ->
        lines.filter { it.startsWith("VmRSS:") || it.startsWith("VmHWM:") }
            .associate { it.substringBefore(':') to it.substringAfter(':').trim().substringBefore(' ').toLong() }
    }
    return listOf(fields.getValue("VmRSS"), fields.getValue("VmHWM"), Debug.getPss(),
        Debug.getNativeHeapAllocatedSize() / 1024L)
}

/** Opt-in instrumentation. Neither endpoint holds a 128 MiB payload in memory. */
internal fun largeExchange(
    context: Context,
    id: Long,
    send: (Int, InputStream) -> Boolean,
    take: (Int) -> Long,
) {
    assertTrue(context.cacheDir.usableSpace > LIMIT + 16L * 1024L * 1024L)
    val rejected = SyntheticDocument()
    assertFalse(send(LIMIT + 1, rejected))
    assertEquals(0, rejected.sent)
    val source = SyntheticDocument()
    val sink = VerifiedSink()
    val before = memory()
    val start = SystemClock.elapsedRealtime()
    assertTrue(send(LIMIT, source))
    assertEquals(LIMIT, source.sent)
    take(11)
    val sent = SystemClock.elapsedRealtime()
    val uploaded = memory()
    val stage = SessionNative.stage(context)
    val ticket = SessionNative.invalidate(id, 1, false)
    val requested = SystemClock.elapsedRealtime()
    assertTrue(SessionNative.download(id, 1, ticket, "/Users/fixture/Downloads/native.dat", stage))
    assertFalse(File(stage).exists())
    val receipt = take(12)
    assertEquals(LIMIT, receipt.toInt())
    val ready = SystemClock.elapsedRealtime()
    val downloaded = memory()
    val token = (receipt ushr 32).toInt()
    val saving = SystemClock.elapsedRealtime()
    assertTrue(SessionNative.destination(id, 1, token, sink))
    val saved = SystemClock.elapsedRealtime()
    assertFalse(SessionNative.destination(id, 1, token, sink))
    assertEquals(LIMIT, sink.received)
    assertArrayEquals(source.hash.digest(), sink.hash.digest())
    val timings = listOf(sent - start, ready - requested, saved - saving)
    val metrics = timings + before + uploaded + downloaded + memory()
    InstrumentationRegistry.getInstrumentation().sendStatus(1, Bundle().apply {
        putString("huExchangeV1", metrics.joinToString("/"))
    })
}
