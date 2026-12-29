package top.qyvega.hu

import android.os.SystemClock
import android.view.KeyEvent
import android.view.View
import androidx.lifecycle.Lifecycle
import androidx.test.core.app.ActivityScenario
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test
import java.net.Socket

/** A second, synthetic channel gates the banner, approval and final
 * disconnect. No passwords or accounts participate in the seven scenarios. */
class NativeApprovalAndroidTest {
    private val instrument = InstrumentationRegistry.getInstrumentation()
    private val context = instrument.targetContext

    private fun ActivityScenario<MainActivity>.until(stage: String, check: (MainActivity) -> Boolean) {
        val until = SystemClock.elapsedRealtime() + 6000
        while (SystemClock.elapsedRealtime() < until) {
            var done = false
            onActivity { done = check(it) }
            if (done) return
            SystemClock.sleep(30)
        }
        fail("Missing approval state $stage")
    }

    private fun View.shows(label: String): Boolean {
        val matches = arrayListOf<View>()
        findViewsWithText(matches, label, View.FIND_VIEWS_WITH_TEXT)
        return matches.any { it.isShown }
    }

    private fun exercise(index: Int, case: String) {
        val approve = case in listOf("observe", "control", "control-readonly", "control-disconnect")
        val profile = Profile(
            host = "127.0.0.1", port = 15928, label = "Hu Guest", user = "Hu 访客 🖱",
            auth = case.substringBefore('-'), readOnly = case == "control-readonly",
        )
        assertEquals("share", profile.session)
        Socket("127.0.0.1", 15929).use { witness ->
            witness.soTimeout = 10000
            fun send(value: Int) { witness.getOutputStream().write(value) }
            fun expect(value: Int) { assertEquals(case, value, witness.getInputStream().read()) }
            send(index)
            ActivityScenario.launch(MainActivity::class.java).use { scenario ->
                scenario.onActivity { a ->
                    a.open(profile, Login())
                    assertNotNull(a.session)
                }
                // Wait until the application has reached a silent server.
                expect(1)
                scenario.until("banner") { a ->
                    val session = checkNotNull(a.session)
                    assertFalse(session.ready || session.web?.remoteInput == true)
                    assertFalse(a.window.decorView.shows(a.t("等待 Mac 允许")))
                    a.window.decorView.shows(a.t("正在连接"))
                }
                send(1)
                if (case != "control-unsupported") {
                    expect(2)
                    scenario.until("pending") { a ->
                        val session = checkNotNull(a.session)
                        assertFalse(session.ready || session.web?.remoteInput == true)
                        a.window.decorView.shows(a.t("等待 Mac 允许"))
                    }
                    send(2)
                }
                if (approve) {
                    scenario.until("desktop") { a ->
                        val session = checkNotNull(a.session)
                        val view = session.web ?: return@until false
                        if (!session.ready || !a.hasWindowFocus()) return@until false
                        assertEquals(profile.observe, session.observing)
                        assertEquals(!profile.observe, view.remoteInput)
                        assertFalse(session.observe(!profile.observe))
                        assertEquals(profile.observe, session.observing)
                        view.acceptsInput == !profile.observe && view.acceptsPointer == !profile.observe
                    }
                    scenario.onActivity { a ->
                        val view = checkNotNull(a.session?.web)
                        if (case == "control" || profile.observe) {
                            for (edge in listOf(KeyEvent.ACTION_DOWN, KeyEvent.ACTION_UP)) {
                                val sent = view.handleRemoteKey(KeyEvent(edge, KeyEvent.KEYCODE_F8))
                                assertEquals(!profile.observe, sent)
                            }
                        }
                    }
                    if (case == "control-disconnect") scenario.moveToState(Lifecycle.State.CREATED)
                    send(3)
                    expect(3)
                    if (case == "control-disconnect") {
                        scenario.until("closed in background") { a ->
                            assertFalse(a.foreground || a.dialogs.any { it.isShowing })
                            a.session == null
                        }
                        scenario.moveToState(Lifecycle.State.RESUMED)
                    }
                }
                if (case == "observe-cancel" || approve && case != "control-disconnect") {
                    scenario.onActivity { a -> checkNotNull(a.session).end() }
                    scenario.until("closed") { a -> a.session == null && a.dialogs.none { it.isShowing } }
                } else {
                    val message = if (case == "control-disconnect") "连接已断开，请检查网络和屏幕共享设置"
                        else "登录失败，请检查账户、密码或共享权限"
                    scenario.until("failure") { a ->
                        if (!approve) assertFalse(a.session?.ready == true)
                        a.session == null && a.dialogs.any {
                            it.isShowing && it.window?.decorView?.shows(a.t(message)) == true
                        }
                    }
                }
                if (case == "control-disconnect") {
                    scenario.onActivity { it.dialogs.single { d -> d.isShowing }.dismiss() }
                    scenario.moveToState(Lifecycle.State.CREATED).moveToState(Lifecycle.State.RESUMED)
                    scenario.onActivity { assertTrue(it.dialogs.none { d -> d.isShowing }) }
                }
                send(4)
                expect(4)
            }
        }
    }

    @Test fun requestsWaitForConsentAndRespectTheGrant() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("huGuestFixture") == "true")
        assertTrue(BuildConfig.DEBUG && isTestEmulator())
        val prefs = Preferences(context)
        val sync = prefs.flag("sync", true)
        val reconnect = prefs.flag("reconnect", true)
        val timeout = prefs.value("timeout", "10")
        val discover = prefs.flag("discover", false)
        try {
            prefs.set("discover", false)
            prefs.set("sync", false)
            prefs.set("reconnect", true)
            prefs.set("timeout", "10")
            listOf("observe", "control", "control-readonly", "control-disconnect",
                "observe-denied", "control-unsupported", "observe-cancel").forEachIndexed(::exercise)
        } finally {
            prefs.set("sync", sync)
            prefs.set("reconnect", reconnect)
            prefs.set("timeout", timeout)
            prefs.set("discover", discover)
        }
    }
}
