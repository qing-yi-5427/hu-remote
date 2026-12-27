package top.qyvega.hu

import android.app.KeyguardManager
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.net.wifi.WifiManager
import android.os.PowerManager
import android.os.SystemClock
import android.util.Log
import android.view.ViewTreeObserver
import android.view.WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.runner.lifecycle.ActivityLifecycleMonitorRegistry
import androidx.test.runner.lifecycle.Stage
import org.junit.Test
import org.junit.runner.RunWith
import java.util.concurrent.TimeUnit

/** Opt-in preview instrumentation. The host starts the activity after READY and times its own probes. */
@RunWith(AndroidJUnit4::class)
class LinkWifiCheck {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val monitor = ActivityLifecycleMonitorRegistry.getInstance()

    private fun main(action: () -> Unit) {
        var failure: Throwable? = null
        instrumentation.runOnMainSync { failure = runCatching(action).exceptionOrNull() }
        failure?.let { throw it }
    }

    private fun foreground(): MainActivity? {
        val activity = monitor.getActivitiesInStage(Stage.RESUMED).singleOrNull() as? MainActivity ?: return null
        check(activity.session == null) { "Active session" }
        return activity.takeIf { it.canInteract && it.hasWindowFocus() }
    }

    private fun awaitHost(): MainActivity {
        val deadline = SystemClock.elapsedRealtime() + 30_000
        Log.i("HuLinkQA", "READY")
        while (SystemClock.elapsedRealtime() < deadline) {
            var host: MainActivity? = null
            main { host = foreground() }
            host?.let { return it }
            Thread.sleep(100)
        }
        error("No focused preview activity")
    }

    @Test fun hold() {
        val args = InstrumentationRegistry.getArguments()
        val order = requireNotNull(args.getString("huWifiTrial"))
        require(order == "abba" || order == "baab")
        val seconds = requireNotNull(args.getString("blockSeconds")?.toLongOrNull())
        require(seconds in 1L..180L)
        val app = instrumentation.targetContext.applicationContext
        check(app.packageName in setOf("top.qyvega.hu.preview", "top.qyvega.hu.linktest"))
        try {
            trial(order, TimeUnit.SECONDS.toNanos(seconds))
        } catch (failure: Throwable) {
            Log.i("HuLinkQA", "ABORT ${System.nanoTime()}")
            throw failure
        }
    }

    private fun trial(order: String, durationNs: Long) {
        val host = awaitHost()
        val app = host.applicationContext
        val power = checkNotNull(app.getSystemService(PowerManager::class.java))
        val keyguard = checkNotNull(app.getSystemService(KeyguardManager::class.java))
        val connectivity = checkNotNull(app.getSystemService(ConnectivityManager::class.java))
        val network = checkNotNull(connectivity.activeNetwork)
        val wifi = checkNotNull(app.getSystemService(WifiManager::class.java))
        // Use only the public API available in the already installed preview.
        // isHeld confirms our request, not the vendor driver's latency mode.
        val lock = wifi.createWifiLock(WifiManager.WIFI_MODE_FULL_LOW_LATENCY, "Hu:LinkQA")
        lock.setReferenceCounted(false)
        var lostFocus = false
        val focus = ViewTreeObserver.OnWindowFocusChangeListener { if (!it) lostFocus = true }
        var keepAwakeAdded = false
        var held = false
        fun validate() {
            main { check(!lostFocus && foreground() === host) { "Foreground changed" } }
            check(power.isInteractive && !keyguard.isKeyguardLocked) { "Screen unavailable" }
            check(connectivity.activeNetwork == network &&
                connectivity.getNetworkCapabilities(network)?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true
            ) { "Wi-Fi route changed" }
            check(lock.isHeld == held) { "Unexpected Wi-Fi lock state" }
        }
        val end: Long
        try {
            main {
                check(foreground() === host)
                host.window.decorView.viewTreeObserver.addOnWindowFocusChangeListener(focus)
                if (host.window.attributes.flags and FLAG_KEEP_SCREEN_ON == 0) {
                    host.window.addFlags(FLAG_KEEP_SCREEN_ON)
                    keepAwakeAdded = true
                }
            }
            for ((index, mode) in order.withIndex()) {
                validate()
                val next = mode == 'b'
                if (held != next) {
                    if (next) lock.acquire() else lock.release()
                    held = next
                    validate()
                }
                val start = System.nanoTime()
                Log.i("HuLinkQA", "BLOCK $index $held $start")
                // Framework Wi-Fi counters use elapsed realtime, including sleep.
                Log.i("HuLinkQA", "CLOCK $index $start ${SystemClock.elapsedRealtimeNanos()}")
                val deadline = start + durationNs
                while (true) {
                    val remaining = deadline - System.nanoTime()
                    if (remaining <= 0) break
                    TimeUnit.NANOSECONDS.sleep(minOf(remaining, 250_000_000L))
                    validate()
                }
            }
            end = System.nanoTime()
        } finally {
            try {
                if (lock.isHeld) lock.release()
                check(!lock.isHeld)
            } finally {
                main {
                    host.window.decorView.viewTreeObserver.takeIf { it.isAlive }?.removeOnWindowFocusChangeListener(focus)
                    if (keepAwakeAdded && host.session == null && !host.isDestroyed)
                        host.window.clearFlags(FLAG_KEEP_SCREEN_ON)
                }
            }
        }
        Log.i("HuLinkQA", "END $end")
    }
}
