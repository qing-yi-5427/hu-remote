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

/** Explicit loopback arguments only, neither discovery nor a real Mac is involved. */
class ViewerAndroidTest {
    private val app = InstrumentationRegistry.getInstrumentation().targetContext
    private val args = InstrumentationRegistry.getArguments()
    private val host = Profile(host="127.0.0.1",port=15900,user="fixture",mode="share",label="Hu Loopback")

    private fun waitUntil(ms:Long=15000,condition:()->Boolean) {
        val deadline = SystemClock.elapsedRealtime()+ms
        do {
            if (condition()) return
            SystemClock.sleep(100)
        } while (SystemClock.elapsedRealtime()<deadline)
        fail("Timed out after $ms ms")
    }

    private fun ActivityScenario<MainActivity>.capture(name: String): Bitmap {
        val done=CountDownLatch(1)
        lateinit var image: Bitmap
        var status=-1
        onActivity {
            image=Bitmap.createBitmap(it.root.width,it.root.height,Bitmap.Config.ARGB_8888)
            PixelCopy.request(it.window,image,{ result -> status=result; done.countDown() },it.main)
        }
        assertTrue(done.await(5, TimeUnit.SECONDS))
        assertEquals(PixelCopy.SUCCESS,status)
        app.filesDir.resolve("$name.png").outputStream().use { image.compress(Bitmap.CompressFormat.PNG,100,it) }
        return image
    }

    @Test fun diagnosticDraftIncludesOnlyApprovedStatsAndUserText() {
        assumeTrue(args.getString("huUi")=="true")
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            scenario.onActivity {
                val safe=JSONObject().put("width",1920).put("audioUnderruns",1).put("codec","h264")
                for (field in listOf("host","user","password","clipboard","screen","title","decoder"))
                    safe.put(field,"private-field")
                it.support.saveStats(safe)
                val payload=it.support.report()
                assertFalse(payload.contains("private-field"))
                assertTrue(payload.contains("audioUnderruns"))
                val note="滚动 + ↔ / ?x=1&title=other #line"
                val uri=it.support.issueUri(payload,note)
                assertEquals("https",uri.scheme)
                assertEquals("github.com",uri.host)
                assertEquals("/qing-yi-5427/hu-remote/issues/new",uri.path)
                assertEquals(1,uri.getQueryParameters("title").size)
                assertTrue(uri.getQueryParameter("body")!!.startsWith(note))
                assertTrue(uri.getQueryParameter("body")!!.contains(payload))
                assertNull(uri.fragment)
            }
        }
    }

    @Test fun vaultBindsCredentialsToDestination() {
        val v=Vault(app)
        val p=host.copy(remember=true,ssh=true)
        val login=Login("dummy-secret",byteArrayOf(1,2,3),"fake phrase")
        try {
            v.save(p,login)
            assertEquals(login.password,v.load(p).password)
            assertArrayEquals(login.privateKey,v.load(p).privateKey)
            assertEquals(login.passphrase,v.load(p).passphrase)
            for (changed in listOf(p.copy(host="localhost"),p.copy(port=5999),p.copy(user="other"),
                p.copy(fallback="other.local"),p.copy(ssh=false))) {
                assertTrue(runCatching { v.load(changed) }.isFailure)
            }
            v.save(p.copy(remember=false),login)
            assertEquals("",v.load(p).password)
        } finally { v.delete(p.id) }
    }

    @Test fun homeAndEditor() {
        assumeTrue(args.getString("huUi")=="true")
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            scenario.onActivity { it.prefs.set("language","zh-CN"); it.home() }
            SystemClock.sleep(650)
            scenario.capture("home").recycle()
            for (page in listOf("input","settings","edit")) {
                scenario.onActivity { if (page=="edit") it.edit() else it.home(page) }
                SystemClock.sleep(400)
                scenario.capture(page).recycle()
            }
            scenario.onActivity { it.prefs.set("language","") }
        }
    }

    @Test fun discoveryCanBeEnabledRefreshedAndDisabled() {
        assumeTrue(args.getString("huDiscoveryUi")=="true")
        assertTrue(isTestEmulator())
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            scenario.onActivity { a ->
                val previous=a.discoveryEnabled
                fun click(label:String) {
                    val matches=ArrayList<android.view.View>()
                    a.root.findViewsWithText(matches,a.t(label),android.view.View.FIND_VIEWS_WITH_TEXT or
                        android.view.View.FIND_VIEWS_WITH_CONTENT_DESCRIPTION)
                    var v=matches.first { it.isShown }
                    while(!v.isClickable) v=v.parent as android.view.View
                    assertTrue(v.performClick())
                }
                try {
                    a.prefs.set("discover",false)
                    a.home("home")
                    click("自动发现已关闭")
                    assertTrue(a.discoveryEnabled)
                    click("重新查找")
                    a.home("settings")
                    click("自动发现局域网设备")
                    assertFalse(a.discoveryEnabled)
                    a.home("home")
                    assertFalse(a.discoveryEnabled)
                } finally {
                    a.prefs.set("discover",previous)
                    a.home("home")
                }
            }
        }
    }

    @Test fun pictureInPicturePausesInputAndKeepsConnection() {
        assumeTrue(args.getString("huPip")=="true" && args.getString("huMacFixture")=="true")
        assertTrue(isTestEmulator())
        assumeTrue(app.packageManager.hasSystemFeature(PackageManager.FEATURE_PICTURE_IN_PICTURE))
        Relay.forget(app,host.host,host.port)
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            scenario.onActivity { it.prefs.set("sync",false); it.open(host,Login("fixture-pass")) }
            fun await(test:(MainActivity)->Boolean) {
                var ok=false
                waitUntil(11000) { scenario.onActivity { ok=test(it) }; ok }
            }
            await { it.session?.ready==true && it.hasWindowFocus() && it.session!!.web!!.inputForeground }
            lateinit var session:RemoteSession
            scenario.onActivity { session=it.session!!; session.pip() }
            await { it.isInPictureInPictureMode && !session.web!!.inputForeground }
            SystemClock.sleep(900)
            scenario.onActivity {
                assertTrue(session.ready)
                assertFalse(session.web!!.shortcut("Cmd+A"))
                it.startActivity(Intent(it,MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_REORDER_TO_FRONT))
            }
            await { !it.isInPictureInPictureMode && it.hasWindowFocus() && session.web?.inputForeground==true }
            scenario.onActivity {
                assertSame(session,it.session)
                assertTrue(session.ready)
                session.end()
                it.prefs.set("sync",true)
            }
        }
    }

    // Only for the local motion fixture. No clipboard or synthetic input.
    private fun standardProfile(variant: String) {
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

    @Test fun encryptedDesktop() {
        assumeTrue(args.getString("huMacFixture")=="true")
        args.getString("huStandardProfile")?.let {
            standardProfile(it)
            return
        }
        val testClipboard = args.getString("huSyntheticClipboard")=="true"
        if (testClipboard) assertTrue("Synthetic clipboard tests are emulator only", isTestEmulator())
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            val p=host.copy(mode=args.getString("huMode") ?: "share")
            Relay.forget(app,p.host,p.port)
            scenario.onActivity {
                it.prefs.set("sync",testClipboard)
                it.open(p,Login("fixture-pass"))
            }
            var ready=false
            waitUntil {
                scenario.onActivity { ready=it.session?.ready==true && it.hasWindowFocus() }
                ready
            }
            SystemClock.sleep(1100)
            val bmp=scenario.capture("loopback")
            val expected=listOf(Color.rgb(239,76,89),Color.rgb(40,184,134),Color.rgb(64,130,234),Color.rgb(249,192,63))
            for ((i,rgb) in expected.withIndex()) {
                val sample=bmp.getPixel(bmp.width*(if(i%2==0) 3 else 5)/8,bmp.height*(if(i<2) 3 else 5)/8)
                assertTrue("Incorrect quadrant $i: ${sample.toUInt().toString(16)}",listOf(Color::red,Color::green,Color::blue)
                    .all { kotlin.math.abs(it(rgb)-it(sample))<18 })
            }
            bmp.recycle()
            scenario.onActivity {
                val web=it.session!!.web!!
                assertTrue(web.remoteInput)
                assertTrue(web.shortcut("Cmd+Tab"))
                web.typeText("互🎹")
                web.evaluateJavascript("window.huInput('move',0.3,0.2,false);window.huInput('button',4);window.huInput('button',0);window.huInput('wheel',1,2)",null)
            }
            SystemClock.sleep(350)
            if (testClipboard) {
                scenario.onActivity { it.session!!.command("remote") }
                var got=false
                waitUntil(3000) {
                    scenario.onActivity {
                        got=it.getSystemService(ClipboardManager::class.java).primaryClip?.getItemAt(0)?.text?.toString()=="Hu·回环 📋"
                    }
                    got
                }
                scenario.onActivity {
                    it.getSystemService(ClipboardManager::class.java).setPrimaryClip(ClipData.newPlainText("fixture","Hu→Mac"))
                }
                SystemClock.sleep(600)
            }
            scenario.onActivity { it.session!!.end(); it.prefs.set("sync",true) }
        }
    }

    @Test fun viewingCanPauseButNeverPromoteAccess() {
        assumeTrue(args.getString("huMacFixture")=="true")
        assertTrue(isTestEmulator())
        Relay.forget(app,host.host,host.port)
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            var ready=false
            fun checkViewer(expected:Boolean) {
                val latch=CountDownLatch(1)
                var result:String?=null
                scenario.onActivity { a ->
                    val session=a.session!!
                    assertEquals(expected,session.observing)
                    assertEquals(!expected,session.web!!.remoteInput)
                    session.web!!.evaluateJavascript(
                        "document.getElementById('noVNC_setting_view_only').checked"
                    ) { result=it; latch.countDown() }
                }
                assertTrue(latch.await(5,TimeUnit.SECONDS))
                assertEquals(expected.toString(),result)
            }
            for (permanent in listOf(false,true)) {
                scenario.onActivity { a ->
                    a.prefs.set("sync",false)
                    a.open(host.copy(readOnly=permanent),Login("fixture-pass"))
                }
                waitUntil {
                    scenario.onActivity { ready=it.session?.ready==true && it.hasWindowFocus() }
                    ready
                }
                if (!permanent) scenario.onActivity { a ->
                    val session=a.session!!
                    session.web!!.modifier("Shift",true)
                    assertTrue(session.observe(true))
                }
                checkViewer(true)
                scenario.onActivity { a ->
                    val session=a.session!!
                    assertFalse(session.web!!.shortcut("Cmd+Tab"))
                    session.web!!.typeText("blocked")
                    session.web!!.setKeyboard(true)
                    assertFalse(session.web!!.onCheckIsTextEditor())
                    assertEquals(!permanent,session.observe(false))
                }
                checkViewer(permanent)
                if (!permanent) scenario.onActivity { assertTrue(it.session!!.web!!.shortcut("Cmd+Tab")) }
                SystemClock.sleep(250)
                scenario.onActivity { it.session!!.end() }
                waitUntil {
                    scenario.onActivity { ready=it.session==null && it.hasWindowFocus() }
                    ready
                }
            }
            scenario.onActivity { it.prefs.set("sync",true) }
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

    @Test fun immersiveSessionAndSoftwareKeyboard() {
        assumeTrue(args.getString("huWindow")=="true" && args.getString("huMacFixture")=="true")
        assertTrue(isTestEmulator())
        val system=android.view.WindowInsets.Type.systemBars()
        val keyboard=android.view.WindowInsets.Type.ime()
        Relay.forget(app,host.host,host.port)
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            scenario.onActivity { it.prefs.set("sync",false); it.prefs.set("language","zh-CN"); it.open(host,Login("fixture-pass")) }
            fun await(check:(MainActivity)->Boolean) {
                var ok=false
                waitUntil(8500) { scenario.onActivity { ok=check(it) }; ok }
            }
            await { it.session?.ready==true && it.hasWindowFocus() &&
                it.root.rootWindowInsets.getInsets(system).top==0 }
            scenario.onActivity { a ->
                val web=a.session!!.web!!
                assertTrue(web.remoteInput)
                assertEquals(a.root.height,web.height)
                web.setKeyboard(true)
            }
            await { it.root.rootWindowInsets.isVisible(keyboard) &&
                it.root.rootWindowInsets.getInsets(keyboard).bottom>it.dp(100) }
            SystemClock.sleep(400)
            val shot=InstrumentationRegistry.getInstrumentation().uiAutomation.takeScreenshot()
            app.filesDir.resolve("remote-ime.png").outputStream().use { shot.compress(Bitmap.CompressFormat.PNG,100,it) }
            try {
                scenario.onActivity { a ->
                    val available=shot.height-a.root.rootWindowInsets.getInsets(keyboard).bottom-a.dp(48)
                    val desktop=shot.width*600/960
                    if (available>desktop && shot.height>shot.width) {
                        // Both extreme rows of the landscape peer must fit above
                        // the keyboard. Don't pass just because the cursor fits.
                        val top=shot.getPixel(shot.width/5,available/2-desktop*2/5)
                        val bottom=shot.getPixel(shot.width/5,available/2+desktop*2/5)
                        assertTrue("top of remote desktop cropped",Color.red(top)>Color.blue(top)+80)
                        assertTrue("bottom of remote desktop cropped",Color.blue(bottom)>Color.red(bottom)+80)
                    }
                }
            } finally { shot.recycle() }
            scenario.onActivity {
                val s=it.session!!
                assertTrue(s.web!!.onCheckIsTextEditor())
                val height=it.root.rootWindowInsets.getInsets(keyboard).bottom
                assertTrue("IME height $height for ${it.root.height}px tall screen",height>it.dp(100))
                fun visible(description:String): android.view.View? {
                    val views=ArrayList<android.view.View>()
                    it.root.findViewsWithText(views,description,android.view.View.FIND_VIEWS_WITH_CONTENT_DESCRIPTION)
                    return views.firstOrNull { v -> v.isShown && v.contentDescription==description }
                }
                if (it.root.height-height<it.dp(190)) {
                    assertNull(visible("Cmd"))
                    val compact=requireNotNull(visible("快捷键"))
                    assertTrue(compact.performClick())
                    assertTrue(requireNotNull(visible("Cmd")).performClick())
                    assertTrue(compact.performClick())
                    assertNull(visible("Cmd"))
                } else {
                    assertNotNull(visible("Cmd"))
                }
                s.back()
            }
            await { !it.root.rootWindowInsets.isVisible(keyboard) }
            scenario.onActivity { it.session!!.menu() }
            await { it.dialogs.any { dialog -> dialog.isShowing } }
            scenario.onActivity { a -> a.dialogs.toList().forEach { it.dismiss() } }
            await { it.hasWindowFocus() && it.session?.web?.hasFocus()==true }
            scenario.onActivity { it.session!!.end() }
            await { it.session==null && it.root.rootWindowInsets.getInsets(system).top>0 }
            scenario.onActivity { it.prefs.set("language",""); it.prefs.set("sync",true) }
        }
    }
}
