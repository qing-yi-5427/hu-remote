package top.qyvega.hu

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.graphics.Color
import android.os.SystemClock
import android.view.PixelCopy
import androidx.test.core.app.ActivityScenario
import androidx.test.platform.app.InstrumentationRegistry
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

class ViewerAndroidTest : ViewerCases() {
    override fun pointerTest(web: top.qyvega.hu.input.RemoteInputView) {
        web.evaluateJavascript("window.huInput('move',0.3,0.2,false);window.huInput('button',4);window.huInput('button',0);window.huInput('wheel',1,2)",null)
    }
    override fun checkRemoteMode(web: top.qyvega.hu.input.RemoteInputView, reply: (String) -> Unit) {
        web.evaluateJavascript("document.getElementById('noVNC_setting_view_only').checked", reply)
    }

    // Only for the local motion fixture. No clipboard or synthetic input.
    override fun standardProfile(variant: String) {
        assertTrue(BuildConfig.DEBUG && isTestEmulator())
        require(variant == "A" || variant == "B")
        val seconds = (args.getString("huStandardSeconds") ?: "120").toInt()
        require(seconds in 10..120)
        val file = app.filesDir.resolve("standard-profile.json")
        if (file.exists()) check(file.delete())
        val prefs = Preferences(app)
        val sync = prefs.flag("sync", true)
        val nativeRaw = prefs.flag("nativeRaw", true)
        Relay.forget(app, host.host, host.port)
        try {
            prefs.set("sync", false)
            prefs.set("nativeRaw", false)
            ActivityScenario.launch(MainActivity::class.java).use { scenario ->
                fun evaluate(script: String): String {
                    val done = CountDownLatch(1)
                    var result = ""
                    scenario.onActivity {
                        check(it.session?.ready == true && it.hasWindowFocus())
                        it.session!!.web!!.evaluateJavascript(script) { value ->
                            result = value
                            done.countDown()
                        }
                    }
                    check(done.await(5, TimeUnit.SECONDS))
                    return result
                }
                scenario.onActivity { it.open(host, Login("fixture-pass")) }
                waitUntil {
                    var ready = false
                    scenario.onActivity { ready = it.session?.ready == true && it.hasWindowFocus() }
                    ready
                }
                evaluate("""
                    void Promise.all(['noVNC/app/ui.js', 'standard-profile.js'].map(path =>
                        import(new URL(path, location.href).href)))
                        .then(([ui,p]) => {
                            window.huProfileFailed = -2;
                            window.huProfile = p.profile(ui.default.rfb, '$variant');
                            window.huProfileFailed = 0;
                        })
                        .catch(() => { window.huProfileFailed ||= -1; })
                """.trimIndent())
                waitUntil(5000) {
                    val state = evaluate("window.huProfileFailed || (window.huProfile ? 1 : 0)")
                    check(state != "-1") { "WebView profile modules unavailable" }
                    check(state != "-2") { "Expected encrypted standard WebView fixture" }
                    state == "1"
                }
                SystemClock.sleep(5000)
                if (args.getString("huStandardAuto") == "true") {
                    // Let the independent host sampler start just before JS timing,
                    // so sorting the JS histograms stays outside its SF window.
                    file.writeText(JSONObject().put("armed", variant).toString())
                    SystemClock.sleep(1200)
                }
                assertEquals("true", evaluate("window.huProfile.start()"))
                SystemClock.sleep(seconds * 1000L)
                val report = JSONObject(evaluate("window.huProfile.stop()"))
                assertEquals(variant, report.getString("variant"))
                assertFalse(report.getBoolean("overflow"))
                assertTrue(report.getInt("frames") > 1)
                assertTrue(if (variant == "A") report.getInt("direct") == 0 else report.getInt("direct") > 0)
                file.writeText(report.toString())
                scenario.onActivity { it.session!!.end() }
            }
        } finally {
            prefs.set("sync", sync)
            prefs.set("nativeRaw", nativeRaw)
        }
    }

    @Test fun mediaThroughProductionWebView() {
        assumeTrue(args.getString("huMedia")=="true")
        val report=app.filesDir.resolve("benchmark.json")
        report.delete()
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            val query=android.net.Uri.Builder().path("media-test.html")
            if (args.getString("huWeb")=="true") query.appendQueryParameter("mode","web")
            args.getString("huSize")?.let { query.appendQueryParameter("size",it) }
            scenario.onActivity { it.open(host,Login(),query.build().toString()) }
            waitUntil(65000) { report.isFile && report.length()>10 }
            val json=JSONObject(report.readText())
            assertFalse(json.has("error"))
            val trials=json.getJSONArray("video")
            assertEquals(3,trials.length())
            for (i in 0 until trials.length()) {
                val trial=trials.getJSONObject(i)
                assertFalse(trial.optString("failure"),trial.has("failure"))
                assertTrue(trial.getDouble("sampleMs")>=5000)
                assertTrue(trial.getInt("commits")>0)
            }
            assertTrue(json.getJSONObject("audio").getInt("decoded")>0)
            scenario.onActivity { it.session?.end() }
        }
    }
}
