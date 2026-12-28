package top.qyvega.hu

import android.graphics.Bitmap
import android.os.SystemClock
import org.json.JSONObject
import kotlin.math.ceil
import androidx.test.core.app.ActivityScenario
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.*
import top.qyvega.hu.input.RemoteInputView

class ViewerAndroidTest : ViewerCases() {
    override fun pointerTest(web: RemoteInputView) {
        web.pipe.move(.3f, .2f, false)
        web.pipe.button(4)
        web.pipe.button(0)
        web.pipe.wheel(1f, 2f)
    }

    override fun checkRemoteMode(web: RemoteInputView, reply: (String) -> Unit) {
        val owner = checkNotNull(web.pipe.target as? Viewer)
        reply((!owner.writable).toString())
    }

    // PixelCopy of the window alone omits the independent SurfaceView plane.
    override fun desktop(scenario: ActivityScenario<MainActivity>): Bitmap {
        check(isTestEmulator())
        val bitmap = checkNotNull(InstrumentationRegistry.getInstrumentation().uiAutomation.takeScreenshot())
        app.filesDir.resolve("loopback.png").outputStream().use { bitmap.compress(Bitmap.CompressFormat.PNG,100,it) }
        return bitmap
    }

    override fun standardProfile(variant: String) {
        check(variant == "N" && BuildConfig.DEBUG && isTestEmulator())
        val seconds = args.getString("huStandardSeconds", "120").toInt()
        require(seconds in 10..120)
        val file = app.filesDir.resolve("standard-profile.json")
        if (file.exists()) check(file.delete())
        val prefs = Preferences(app)
        val sync = prefs.flag("sync", true)
        Relay.forget(app, host.host, host.port)
        try {
            prefs.set("sync", false)
            ActivityScenario.launch(MainActivity::class.java).use { scenario ->
                scenario.onActivity { it.open(host, Login("fixture-pass")) }
                waitUntil {
                    var ready = false
                    scenario.onActivity { ready = it.session?.ready == true && it.hasWindowFocus() }
                    ready
                }
                SystemClock.sleep(5000)
                if (args.getString("huStandardAuto") == "true") {
                    file.writeText(JSONObject().put("armed", variant).toString())
                    SystemClock.sleep(1200)
                }
                val upload = LongArray(65536)
                val submit = LongArray(65536)
                val intervals = LongArray(65536)
                var previous = 0L
                var total = 0
                var begin = 0L
                var elapsed = 0L
                fun MainActivity.owner() = checkNotNull(session?.web?.pipe?.target as? Viewer)
                scenario.onActivity {
                    begin = System.nanoTime()
                    it.owner().measureStandard { start, uploaded, done ->
                        synchronized(upload) {
                            if (total < upload.size) {
                                upload[total] = uploaded - start
                                submit[total] = done - start
                                if (total > 0) intervals[total - 1] = done - previous
                            }
                            previous = done
                            total++
                        }
                    }
                }
                SystemClock.sleep(seconds * 1000L)
                scenario.onActivity {
                    it.owner().measureStandard(null)
                    elapsed = System.nanoTime() - begin
                    it.session!!.end()
                }
                synchronized(upload) {
                    check(total in 2..upload.size)
                    fun summary(values: LongArray, n: Int = total): JSONObject {
                        values.sort(0, n)
                        return JSONObject().apply {
                            for (percentile in listOf(50, 95, 99, 100)) {
                                put("p$percentile", values[ceil(n * percentile / 100.0).toInt() - 1] / 1e6)
                            }
                        }
                    }
                    val report = JSONObject().put("variant", variant).put("ms", elapsed / 1e6)
                        .put("frames", total).put("overflow", false).put("direct", total)
                        .put("uploadMs", summary(upload)).put("submitMs", summary(submit))
                        .put("submitGapMs", summary(intervals, total - 1))
                    file.writeText(report.toString())
                }
            }
        } finally {
            prefs.set("sync", sync)
        }
    }
}
