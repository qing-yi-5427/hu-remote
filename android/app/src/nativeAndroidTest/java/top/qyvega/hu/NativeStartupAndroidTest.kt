package top.qyvega.hu

import android.os.SystemClock
import android.view.View
import androidx.test.core.app.ActivityScenario
import androidx.test.platform.app.InstrumentationRegistry
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Assume.assumeTrue
import org.junit.Before
import org.junit.Test

/** Matched by native_startup.py. The fixture intentionally supplies ordinary
 * pixels before the HP negotiation has made any terminal decision. */
class NativeStartupAndroidTest {
    private val context = InstrumentationRegistry.getInstrumentation().targetContext

    @Before fun offlineEmulator() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("huStartupFixture") == "true")
        assertTrue(BuildConfig.DEBUG && isTestEmulator())
    }

    private fun exercise(port: Int, codec: String, minimum: Long, error: String?,
                         retry: Boolean = true, expectedStage: String = "virtual_display") {
        val profile = Profile(host = "127.0.0.1", port = port, mode = "highperf", codec = codec,
            resolution = "1920x1080@1", user = "fixture", muteOnConnect = true)
        val json = profile.toJson()
        assertEquals(profile, Profile.fromJson(json))
        json.remove("muteOnConnect")
        val old = Profile.fromJson(json)
        assertFalse(old.muteOnConnect)
        assertEquals(old.binding(), profile.binding())
        val prefs = Preferences(context)
        val sync = prefs.flag("sync", true)
        val reconnect = prefs.flag("reconnect", true)
        Relay.forget(context, profile.host, port)
        try {
            prefs.set("sync", false)
            prefs.set("reconnect", retry)
            ActivityScenario.launch(MainActivity::class.java).use { scenario ->
                val start = SystemClock.elapsedRealtime()
                scenario.onActivity { a ->
                    a.support.saveStats(JSONObject().put("codec", "h264").put("width", 1234))
                    a.open(profile, Login("fixture-pass"))
                    assertTrue(JSONObject(a.support.report()).getJSONObject("video").length() == 0)
                    assertTrue(checkNotNull(a.session).playbackMuted)
                }
                var complete = false
                while (!complete) {
                    scenario.onActivity { a ->
                        val elapsed = SystemClock.elapsedRealtime() - start
                        val session = a.session
                        if (session == null) {
                            val message = a.t(checkNotNull(error))
                            val views = arrayListOf<View>()
                            a.dialogs.filter { it.isShowing }.forEach {
                                it.window?.decorView?.findViewsWithText(views, message, View.FIND_VIEWS_WITH_TEXT)
                            }
                            assertTrue("Unexpected terminal state", views.isNotEmpty())
                            val report = JSONObject(a.support.report())
                            assertTrue(report.getJSONObject("video").length() == 0)
                            val stage = report.getJSONObject("failure").getString("stage")
                            assertEquals(expectedStage, stage)
                            assertFalse(report.toString().contains("fixture"))
                            assertFalse(report.toString().contains(message))
                            complete = true
                        } else if (session.ready) {
                            assertTrue("Premature framebuffer or input", error == null)
                            complete = true
                        } else {
                            assertFalse(session.web?.remoteInput == true)
                        }
                        if (complete) assertTrue("Expired before the expected wait", elapsed >= minimum)
                        assertTrue("Missing session outcome", elapsed < minimum + 8_000L)
                    }
                    if (!complete) SystemClock.sleep(30)
                }
                scenario.onActivity { it.session?.end() }
            }
        } finally {
            prefs.set("sync", sync)
            prefs.set("reconnect", reconnect)
            Relay.forget(context, profile.host, port)
        }
    }

    @Test fun explicitHevcUsesOneGraceRetryAndNeverShowsRfb() =
        exercise(15913, "hevc", 26_000, "等待 Mac 启动高性能会话超时。请重试。")

    @Test fun pendingVirtualWithRetryDisabledStillWaitsForTheFullGrace() =
        exercise(15914, "auto", 10_000, "等待 Mac 启动高性能会话超时。请重试。", retry = false)

    @Test fun ungrantedConsoleNeverGetsControlOrStandardPixels() =
        exercise(15915, "h264", 5_000, "Mac 未提供可用的虚拟屏幕。请重试。")

    @Test fun explicitHevcDoesNotUseTheOrdinaryLoginOnFailure() =
        exercise(15916, "hevc", 5_000, "HEVC 4:4:4 连接失败。请重试。", expectedStage = "media")

    @Test fun automaticModeCanResumeAnAuthorizedStandardVirtualScreenInPlace() =
        exercise(15917, "auto", 5_000, null)

    @Test fun earlyNetworkBreakRequiresAnotherVirtualLoginForStandardMode() =
        exercise(15918, "h264", 6_500, null)
}
