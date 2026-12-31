package top.qyvega.hu

import android.os.Build
import android.os.SystemClock
import androidx.core.content.FileProvider
import androidx.test.core.app.ActivityScenario
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test
import java.io.File
import java.util.UUID

/** The identical picker callback and content URI inputs compile against the
 * frozen v0.3.5 app and the native implementation in offline QA packages. */
class PickedBatchAndroidTest {
    private val context = InstrumentationRegistry.getInstrumentation().targetContext
    private val peer = Profile(host = "127.0.0.1", port = 15936, mode = "share", user = "fixture")

    private fun ActivityScenario<MainActivity>.waitFor(complete: Boolean) {
        val deadline = SystemClock.elapsedRealtime() + 30_000
        while (SystemClock.elapsedRealtime() < deadline) {
            var ok = false
            onActivity { activity ->
                val session = activity.session
                ok = session?.ready == true && activity.hasWindowFocus() &&
                    session.web?.remoteInput == true && (!complete || !session.exchange.transferring)
            }
            if (ok) return
            SystemClock.sleep(40)
        }
        fail("Timed out awaiting the synthetic file session")
    }

    @Test fun uploadAllPickedItems() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("huMacFixture") == "true")
        check(BuildConfig.DEBUG && context.packageName in listOf(
            "top.qyvega.hu.nativeqa.debug", "top.qyvega.hu.nativeqa.upgrade.debug",
        ))
        check(Build.HARDWARE in listOf("ranchu","goldfish") || Build.PRODUCT.startsWith("sdk_gphone"))
        val prefs = Preferences(context)
        val sync = prefs.flag("sync",true)
        val reconnect = prefs.flag("reconnect",true)
        val discover = prefs.flag("discover",false)
        val directory = File(context.cacheDir, "reports/" + UUID.randomUUID())
        check(directory.mkdirs())
        val files = List(32) { File(directory, "part-$it.dat") }
        try {
            for (flag in listOf("sync","reconnect","discover")) prefs.set(flag,false)
            Relay.forget(context,peer.host,peer.port)
            ActivityScenario.launch(MainActivity::class.java).use { scenario ->
                scenario.onActivity { it.open(peer, Login("fixture-pass")) }
                scenario.waitFor(false)
                val items = files.mapIndexed { i, file ->
                    file.writeBytes(ByteArray(4096 + i) { (it + i).toByte() })
                    FileProvider.getUriForFile(context, context.packageName + ".share", file)
                }
                scenario.onActivity { activity ->
                    val exchange = checkNotNull(activity.session).exchange
                    exchange.send(items, "/Users/fixture/Downloads")
                    assertTrue(exchange.transferring)
                }
                scenario.waitFor(true)
                // The peer independently checks names and every byte.
                scenario.onActivity { it.session?.end() }
            }
        } finally {
            prefs.set("sync",sync)
            prefs.set("reconnect",reconnect)
            prefs.set("discover",discover)
            Relay.forget(context,peer.host,peer.port)
            files.forEach { it.delete() }
            assertTrue(directory.delete())
        }
    }
}
