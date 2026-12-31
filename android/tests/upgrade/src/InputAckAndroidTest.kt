package top.qyvega.hu

import android.graphics.Bitmap
import android.graphics.Rect
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import android.view.KeyEvent
import android.view.View
import android.view.Window
import androidx.test.core.app.ActivityScenario
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Test
import java.io.DataInputStream
import java.net.Socket
import kotlin.math.roundToInt

/**
 * Identical test source in isolated old/new APKs. A second loopback socket
 * acknowledges both validated ARD keyboard edges. In visual mode only the
 * test application's own synthetic window is read, never a device screenshot.
 */
class InputAckAndroidTest {
    private val instrument = InstrumentationRegistry.getInstrumentation()
    private val context = instrument.targetContext
    private val direct = Profile(id = "synthetic-key", label = "Loop", user = "fixture",
        host = "127.0.0.1", port = 15923, mode = "share", remember = false)
    private lateinit var window: Window
    private lateinit var view: Rect

    private fun marker(): Int? {
        check(Build.VERSION.SDK_INT >= 35)
        val frame = instrument.uiAutomation.takeScreenshot(window) ?: return null
        try {
            return readMarker(frame)
        } finally { frame.recycle() }
    }

    // Match numbered_motion in the host fixture. Reject torn, partial or
    // obscured markers, including both guard patterns and the inverted band.
    private fun readMarker(frame: Bitmap): Int? {
        val scale = minOf(view.width() / 960f, view.height() / 600f)
        fun cell(index: Int, offset: Int): Int? {
            val x = (view.exactCenterX() + (index * 16 - 120) * scale).roundToInt()
            val y = (view.exactCenterY() + offset * scale).roundToInt()
            if (x !in 0 until frame.width || y !in 0 until frame.height) return null
            val value = frame.getPixel(x, y)
            val red = value ushr 16 and 255
            val green = value ushr 8 and 255
            val blue = value and 255
            return when {
                maxOf(red, green, blue) <= 60 -> 0
                minOf(red, green, blue) >= 195 -> 1
                else -> null
            }
        }
        var count = 0
        for (index in 0..15) {
            val top = cell(index, -56) ?: return null
            if (cell(index, 56) != 1 - top) return null
            if (index in 2..8) count = count or (top shl (index - 2))
            else if (top != (if (index < 2) 1 - index else index % 2)) return null
        }
        return count
    }

    private fun selectSaved(scenario: ActivityScenario<MainActivity>): Long {
        val deadline = SystemClock.elapsedRealtime() + 5000
        var tap = 0L
        while (tap == 0L && SystemClock.elapsedRealtime() < deadline) {
            scenario.onActivity { activity ->
                val matches = arrayListOf<View>()
                activity.window.decorView.findViewsWithText(matches, direct.label, View.FIND_VIEWS_WITH_TEXT)
                val name = matches.singleOrNull { it.isShown && it.width > 0 }
                if (name != null && activity.hasWindowFocus()) {
                    var card: View = name
                    while (!card.isClickable) card = card.parent as View
                    tap = SystemClock.elapsedRealtimeNanos()
                    check(card.performClick())
                }
            }
            if (tap == 0L) SystemClock.sleep(16)
        }
        check(tap > 0)
        return tap
    }

    private fun waitForDesktop(scenario: ActivityScenario<MainActivity>, visual: Boolean, pollMs: Long) {
        val deadline = SystemClock.elapsedRealtime() + 15000
        while (SystemClock.elapsedRealtime() < deadline) {
            var ready = false
            scenario.onActivity { activity ->
                val session = activity.session
                val input = session?.web
                if (session?.ready == true && input != null && input.remoteInput && activity.hasWindowFocus()) {
                    val at = IntArray(2)
                    input.getLocationInWindow(at)
                    view = Rect(at[0], at[1], at[0] + input.width, at[1] + input.height)
                    window = activity.window
                    ready = !view.isEmpty
                }
            }
            if (ready && (!visual || marker() == 0)) return
            SystemClock.sleep(pollMs)
        }
        error("Synthetic desktop did not settle")
    }

    private fun key(scenario: ActivityScenario<MainActivity>): Long {
        var start = 0L
        scenario.onActivity { activity ->
            check(activity.session?.ready == true && activity.session?.web?.remoteInput == true)
            check(activity.window === window && activity.hasWindowFocus())
            val down = KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_F8)
            val up = KeyEvent(KeyEvent.ACTION_UP, KeyEvent.KEYCODE_F8)
            start = SystemClock.elapsedRealtimeNanos()
            check(activity.dispatchKeyEvent(down))
            check(activity.dispatchKeyEvent(up))
        }
        return start
    }

    private fun waitForResponse(sequence: Int): Pair<Long, Int> {
        val deadline = SystemClock.elapsedRealtime() + 2000
        var attempts = 0
        while (SystemClock.elapsedRealtime() < deadline) {
            attempts++
            val seen = marker()
            val now = SystemClock.elapsedRealtimeNanos()
            if (seen == sequence % 128) return now to attempts
            check(seen == null || seen == (sequence - 1) % 128)
            SystemClock.sleep(3)
        }
        error("No matching synthetic response")
    }

    @Test fun dispatchToVerifiedPeer() {
        check(BuildConfig.DEBUG && context.packageName == "top.qyvega.hu.nativeqa.upgrade.debug")
        check(Build.HARDWARE in listOf("ranchu", "goldfish") || Build.PRODUCT.startsWith("sdk_gphone"))
        val mode = InstrumentationRegistry.getArguments().getString("huKeyResponse")
        val launch = mode == "launch"
        val visual = mode == "window" || launch
        check(mode == "seed" || mode == "ack" || (visual && Build.VERSION.SDK_INT >= 35))
        val warm = if (launch) 0 else if (visual) 4 else 8
        val count = if (launch) 1 else if (visual) 32 else 128
        val prefs = Preferences(context)
        for (flag in listOf("discover", "sync", "reconnect", "autoKeyboard")) prefs.set(flag, false)
        if (mode == "seed") {
            // A separate instrumentation process seeds only the disposable package.
            val vault = Vault(context)
            check(vault.profiles().isEmpty())
            vault.save(direct.copy(remember = true), Login("fixture-pass"))
            check(context.getSharedPreferences("connections", 0).edit().commit())
            return
        }
        val samples = ArrayList<String>(count)
        Socket("127.0.0.1", 15924).use { socket ->
            socket.soTimeout = 2000
            val replies = DataInputStream(socket.getInputStream())
            check(replies.readInt() == 0x48554131)
            val origin = SystemClock.elapsedRealtimeNanos()
            ActivityScenario.launch(MainActivity::class.java).use { scenario ->
                val tap = if (launch) selectSaved(scenario) else {
                    scenario.onActivity { activity -> activity.open(direct, Login("fixture-pass")) }
                    0L
                }
                waitForDesktop(scenario, visual, if (launch) 16 else 75)
                for (sequence in 1..(warm + count)) {
                    val start = key(scenario)
                    check(replies.readUnsignedShort() == sequence)
                    val ack = SystemClock.elapsedRealtimeNanos()
                    val (visible, attempts) = if (visual) waitForResponse(sequence) else 0L to 0
                    if (launch) {
                        val milestones = listOf(tap, start, ack, visible).map { (it - origin) / 1000 }
                        samples.add(milestones.joinToString(",") + ",$attempts")
                    } else if (sequence > warm) {
                        val feedback = if (visual) (visible - start) / 1000 else 0
                        samples.add(listOf((ack - start) / 1000, feedback, attempts).joinToString(","))
                    }
                    val remaining = (if (visual) 150L else 50L) -
                        (SystemClock.elapsedRealtimeNanos() - start) / 1_000_000
                    if (remaining > 0) SystemClock.sleep(remaining)
                }
                scenario.onActivity { activity -> checkNotNull(activity.session).end() }
            }
        }
        check(samples.size == count)
        instrument.sendStatus(1, Bundle().apply { putString("huKeyV1", samples.joinToString("/")) })
    }
}
