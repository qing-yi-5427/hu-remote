package top.qyvega.hu

import android.graphics.Bitmap
import android.graphics.Color
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.PixelCopy
import android.view.View
import android.view.ViewGroup
import androidx.test.core.app.ActivityScenario
import androidx.test.platform.app.InstrumentationRegistry
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Before
import org.junit.Test
import top.qyvega.hu.input.RemoteInputView
import top.qyvega.hu.media.DesktopSurface
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlin.math.abs

class NativeDesktopAndroidTest {
    private val context = InstrumentationRegistry.getInstrumentation().targetContext
    private val peer = Profile(host="127.0.0.1",port=15900,mode="share",user="fixture")

    @Before fun verifyEnvironment() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("huMacFixture") == "true")
        assertTrue(BuildConfig.DEBUG && isTestEmulator())
    }

    private fun await(detail: String, max: Long = 10_000, condition: () -> Boolean) {
        val deadline = SystemClock.elapsedRealtime() + max
        while (!condition()) {
            check(SystemClock.elapsedRealtime() < deadline) { detail }
            SystemClock.sleep(50)
        }
    }

    private fun View.desktop(): DesktopSurface? {
        if (this is DesktopSurface) return this
        if (this is ViewGroup) for (i in 0 until childCount) getChildAt(i).desktop()?.let { return it }
        return null
    }

    private fun ActivityScenario<MainActivity>.plane(): DesktopSurface {
        var result: DesktopSurface? = null
        await("waiting for first native frame") {
            onActivity { activity ->
                if (activity.session?.ready == true && activity.hasWindowFocus()) {
                    result = activity.window.decorView.desktop()
                }
            }
            result?.layer?.holder?.surface?.isValid == true || result?.texture?.isAvailable == true
        }
        return checkNotNull(result)
    }

    private fun DesktopSurface.rgb(x: Float, y: Float): Int {
        val done = CountDownLatch(1)
        val out = Bitmap.createBitmap(960,600,Bitmap.Config.ARGB_8888)
        var result = -1
        try {
            val main = Handler(Looper.getMainLooper())
            if (layer != null) {
                PixelCopy.request(layer, out, { result = it; done.countDown() }, main)
            } else {
                main.post {
                    if (texture?.getBitmap(out) != null) result = PixelCopy.SUCCESS
                    done.countDown()
                }
            }
            assertTrue(done.await(3,TimeUnit.SECONDS))
            if (result == PixelCopy.ERROR_SOURCE_NO_DATA) return 0
            assertEquals(PixelCopy.SUCCESS,result)
            return out.getPixel((x*out.width).toInt(), (y*out.height).toInt())
        } finally { out.recycle() }
    }

    private fun near(rgb: Int, r: Int, g: Int, b: Int) = abs(Color.red(rgb)-r) < 18 &&
        abs(Color.green(rgb)-g) < 18 && abs(Color.blue(rgb)-b) < 18

    private fun ActivityScenario<MainActivity>.input(action: (RemoteInputView) -> Unit) {
        onActivity { activity -> action(checkNotNull(activity.session?.web)) }
    }

    private fun ActivityScenario<MainActivity>.resizeZoomedWindow(surface: DesktopSurface) {
        // Resize the shared host of the actual input and graphics views.
        val full = surface.width
        for (w in listOf(full / 2, full)) {
            input {
                val host = it.parent as View
                host.layoutParams = host.layoutParams.apply { width = if (w == full) MATCH else w }
            }
            await("zoom in resized window at $w") {
                surface.width == w && near(surface.rgb(.625f,.375f),239,76,89)
            }
        }
    }

    private fun useDesktop(profile: Profile = peer, direct: Boolean = true,
                           run: ActivityScenario<MainActivity>.(DesktopSurface) -> Unit) {
        val prefs = Preferences(context)
        val sync = prefs.flag("sync",true)
        val reconnect = prefs.flag("reconnect",true)
        val raw = prefs.flag("nativeRaw",true)
        Relay.forget(context,profile.host,profile.port)
        try {
            prefs.set("sync", false)
            prefs.set("reconnect",true)
            prefs.set("nativeRaw",direct)
            ActivityScenario.launch(MainActivity::class.java).use { scenario ->
                scenario.onActivity { it.open(profile,Login("fixture-pass")) }
                scenario.run(scenario.plane())
                scenario.onActivity { it.session?.end() }
            }
        } finally {
            prefs.set("sync",sync)
            prefs.set("reconnect",reconnect)
            prefs.set("nativeRaw",raw)
            Relay.forget(context,profile.host,profile.port)
        }
    }

    @Suppress("DEPRECATION")
    @Test fun backDuringDialogFocusHandoffKeepsTheSession() = useDesktop {
        onActivity { activity ->
            checkNotNull(activity.session).showTools()
            val views = arrayListOf<View>()
            val more = activity.t("更多")
            activity.root.findViewsWithText(views, more, View.FIND_VIEWS_WITH_CONTENT_DESCRIPTION)
            assertTrue(views.single { it.isShown && it.contentDescription == more }.performClick())
            val panel = activity.dialogs.last { it.isShowing }
            activity.onBackPressed()
            assertFalse(panel.isShowing)
            assertTrue(activity.session?.ready == true)
        }
        await("dialog closed and session still connected") {
            var connected = false
            onActivity { connected = it.dialogs.isEmpty() && it.hasWindowFocus() && it.session?.ready == true }
            connected
        }
    }

    private fun View.caption(label: String): View? {
        val matches = arrayListOf<View>()
        findViewsWithText(matches, label, View.FIND_VIEWS_WITH_TEXT)
        return matches.singleOrNull { (it as? android.widget.TextView)?.text?.toString() == label }
    }

    private fun MainActivity.option(label: String): View? {
        val root = dialogs.last { it.isShowing }.window?.decorView ?: return null
        var option = root.caption(label) ?: return null
        while (!option.isClickable) option = option.parent as? View ?: return null
        return option
    }

    private fun MainActivity.displayOptions(single: Boolean = false) {
        checkNotNull(session).showTools()
        val views = arrayListOf<View>()
        val more = t("更多")
        root.findViewsWithText(views, more, View.FIND_VIEWS_WITH_CONTENT_DESCRIPTION)
        assertTrue(views.single { it.isShown && it.contentDescription == more }.performClick())
        val button = option(t("切换显示器"))
        if (single) {
            assertNull(button)
            dialogs.last { it.isShowing }.dismiss()
        } else {
            assertTrue(checkNotNull(button).performClick())
        }
    }

    @Test fun encryptedMonitorSelectionFollowsLayoutAndRejectsStaleRows() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("huStartupFixture") == "true")
        useDesktop(peer.copy(port = 15919)) { surface ->
            fun acknowledged(step: Int) = await("monitor selection step " + step) {
                near(surface.rgb(.5f, .5f), 25 + 50 * step, 100, 230 - 45 * step)
            }
            fun menu(single: Boolean = false) {
                await("focus after display menu") {
                    var focused = false
                    onActivity { focused = it.hasWindowFocus() && it.dialogs.isEmpty() }
                    focused
                }
                onActivity { it.displayOptions(single) }
            }

            // Main is first on the wire and second in framebuffer order.
            acknowledged(1)
            lateinit var earlier: (String) -> Boolean
            input { view ->
                val owner = view.pipe.target as Viewer
                val session = checkNotNull((view.context as MainActivity).session)
                val revoked = checkNotNull(owner.confirmTyping())
                assertTrue(session.observe(true))
                assertNull(owner.confirmTyping())
                assertTrue(session.observe(false))
                assertTrue(view.pipe.canTypeConfirmed)
                assertFalse(revoked("revoked"))
                val replaced = checkNotNull(owner.confirmTyping())
                val accepted = checkNotNull(owner.confirmTyping())
                assertFalse(replaced("stale"))
                // Synthetic text only. Verify all 112 encrypted edges at the peer.
                val fixture = "Aé界😀\r\n\t" + ".".repeat(50)
                assertTrue(accepted(fixture))
                assertFalse(accepted(fixture))
                earlier = checkNotNull(owner.confirmTyping())
            }
            menu()
            onActivity { a ->
                val main=checkNotNull(a.option("2   ·   384 × 600"))
                assertTrue(main.isSelected)
                val selected = main.createAccessibilityNodeInfo()
                assertTrue(selected.isCheckable && selected.isChecked)
                assertSame(main,a.option(a.t("主显示器")))
                assertFalse(checkNotNull(a.option(a.t("全部显示器"))).isSelected)
                assertSame(checkNotNull(a.option("3   ·   264 × 600")), a.option(a.t("主显示器右侧")))
                val left = checkNotNull(a.option("1   ·   312 × 600"))
                assertSame(left, a.option(a.t("主显示器左侧")))
                assertFalse(left.createAccessibilityNodeInfo().isChecked)
                assertTrue(left.performClick())
            }
            acknowledged(2) // selected physical peer follows renumbering
            await("interactive after display selection") {
                var focused = false
                input { focused = it.acceptsInput && it.pipe.canTypeConfirmed }
                focused
            }
            // The raster is still 960x600. Changing the monitor must revoke
            // the earlier grant even if no backing-size change occurred.
            input { view ->
                assertFalse(earlier("other"))
                val owner = view.pipe.target as Viewer
                assertNotNull(owner.confirmTyping())
                owner.rememberView()
                val choice = checkNotNull((view.context as MainActivity).session?.displayState?.monitor)
                assertEquals(150L, choice.getLong(0))
                assertFalse(choice.getJSONArray(1).getBoolean(0))
                assertEquals(0, choice.getJSONArray(1).getInt(1))
            }
            menu()
            onActivity { a ->
                assertTrue(checkNotNull(a.option("1   ·   312 × 600")).isSelected)
                // Keep this menu open while the old left display disappears.
                checkNotNull(a.session).command("display", JSONObject().put("index", 2))
            }
            // With no second secondary, the reference returns to main 231.
            // The old main row at index 1 would now target the right screen.
            acknowledged(3)
            onActivity { a ->
                assertTrue(checkNotNull(a.option("2   ·   384 × 600")).performClick())
            }
            menu()
            onActivity { a ->
                assertTrue(checkNotNull(a.option("1   ·   560 × 600")).isSelected)
                assertNotNull(a.option("2   ·   400 × 600"))
                assertTrue(checkNotNull(a.option(a.t("全部显示器"))).performClick())
            }
            acknowledged(4)
            menu(single = true)
            input { view ->
                (view.pipe.target as Viewer).rememberView()
                val choice = checkNotNull((view.context as MainActivity).session?.displayState?.monitor)
                assertTrue(choice.isNull(0) && choice.isNull(1))
            }
        }
    }

    @Test fun damagedRectangleLeavesAllAdjacentRegionsIntact() = useDesktop { surface ->
        await("first quadrant") { near(surface.rgb(.25f,.25f),239,76,89) }
        input {
            it.pipe.move(.25f,.25f,false)
            it.pipe.button(1)
            it.pipe.button(0)
        }
        await("remote click echo") { near(surface.rgb(.255f,.257f),244,244,244) }
        assertTrue(near(surface.rgb(.227f,.25f),239,76,89))
        assertTrue(near(surface.rgb(.75f,.25f),40,184,134))
        assertTrue(near(surface.rgb(.25f,.75f),64,130,234))
        assertTrue(near(surface.rgb(.75f,.75f),249,192,63))

        // The fixture coalesces full updates within 250 ms. Only a new
        // non-incremental request restores the original red square.
        SystemClock.sleep(300)
        onActivity { a ->
            val session = checkNotNull(a.session)
            assertTrue(session.observe(true))
            session.menu()
            assertTrue(checkNotNull(a.option(a.t("刷新画面"))).performClick())
            assertTrue(session.observing)
        }
        await("read-only screen refresh") { near(surface.rgb(.255f,.257f),239,76,89) }
    }

    @Test fun compositedWindowSwitchKeepsDirtyRegionsAndScaling() = useDesktop(direct = false) { surface ->
        assertNull(surface.layer)
        assertNotNull(surface.texture)
        await("initial window pixels") { near(surface.rgb(.75f,.25f),40,184,134) }
        input {
            it.pipe.move(.25f,.25f,false)
            it.pipe.button(1)
            it.pipe.button(0)
        }
        await("window click echo") { near(surface.rgb(.255f,.257f),244,244,244) }
        assertTrue(near(surface.rgb(.75f,.75f),249,192,63))
        input { it.pipe.zoomAtPointer(3f) }
        await("window zoom") { near(surface.rgb(.625f,.375f),239,76,89) }
        resizeZoomedWindow(surface)
        input { it.pipe.zoomAtPointer(.25f) }
        await("window fit") { near(surface.rgb(.625f,.375f),40,184,134) }
    }

    @Test fun returningToAnIdleDesktopConsumesPendingDamage() = useDesktop { surface ->
        await("initial raster") { near(surface.rgb(.25f,.25f),239,76,89) }
        val upload = CountDownLatch(1)
        input {
            // Keep the test surface attached. Only suspend presentation,
            // then ask the loopback peer for its single 10x10 tile.
            (it.pipe.target as Viewer).visibility(false)
            surface.measure = { _, _, _ -> upload.countDown() }
            it.pipe.move(.25f,.25f,false)
            it.pipe.button(1)
            it.pipe.button(0)
        }
        assertFalse(upload.await(350,TimeUnit.MILLISECONDS))
        input { (it.pipe.target as Viewer).visibility(true) }
        assertTrue(upload.await(3,TimeUnit.SECONDS))
        await("last pending tile") { near(surface.rgb(.255f,.257f),244,244,244) }
        assertTrue(near(surface.rgb(.75f,.75f),249,192,63))
    }

    @Test fun contextLossAndSparseUpdateRepopulateAllTextures() = useDesktop { surface ->
        await("initial raster") { near(surface.rgb(.75f,.75f),249,192,63) }
        onActivity {
            checkNotNull(surface.layer).apply {
                preserveEGLContextOnPause = false
                onPause()
                onResume()
            }
        }
        SystemClock.sleep(250)
        input {
            it.pipe.move(.25f,.25f,false)
            it.pipe.button(1)
            it.pipe.button(0)
        }
        await("recovered tile") { near(surface.rgb(.255f,.257f),244,244,244) }
        assertTrue(near(surface.rgb(.75f,.75f),249,192,63))
    }

    @Test fun virtualScreenSupportsPointerZoomAndRestoresFit() = useDesktop(peer.copy(mode="virtual")) { surface ->
        await("four quadrants") { near(surface.rgb(.625f,.375f),40,184,134) }
        input {
            it.pipe.move(.25f,.25f,false)
            it.pipe.zoomAtPointer(3f)
        }
        await("zoomed desktop") { near(surface.rgb(.625f,.375f),239,76,89) }
        resizeZoomedWindow(surface)
        onActivity { a ->
            val session = checkNotNull(a.session)
            assertTrue(session.observe(true))
            session.menu()
            assertTrue(checkNotNull(a.option(a.t("显示完整桌面"))).performClick())
        }
        await("view-only fit") { near(surface.rgb(.625f,.375f),40,184,134) }
        plane()
        input { v ->
            assertFalse(v.remoteInput)
            val now = SystemClock.uptimeMillis()
            fun touch(action: Int, center: Float, dx: Float = 0f) {
                val count = if (dx == 0f) 1 else 2
                val ids = Array(count) { i -> MotionEvent.PointerProperties().apply {
                    id = i; toolType = MotionEvent.TOOL_TYPE_FINGER
                } }
                val pts = Array(count) { i -> MotionEvent.PointerCoords().apply {
                    x = (center + if (i == 0) -dx else dx) * v.width
                    y = v.height * .25f
                } }
                val e = MotionEvent.obtain(now,now,action,count,ids,pts,0,0,1f,1f,9999,0,
                    InputDevice.SOURCE_TOUCHSCREEN,0)
                try { assertTrue(v.dispatchTouchEvent(e)) } finally { e.recycle() }
            }
            touch(MotionEvent.ACTION_DOWN,.2f)
            touch(MotionEvent.ACTION_POINTER_DOWN or (1 shl MotionEvent.ACTION_POINTER_INDEX_SHIFT),.25f,.05f)
            touch(MotionEvent.ACTION_MOVE,.25f,.15f)
            touch(MotionEvent.ACTION_POINTER_UP or (1 shl MotionEvent.ACTION_POINTER_INDEX_SHIFT),.25f,.15f)
            touch(MotionEvent.ACTION_UP,.1f)
            assertTrue(v.pipe.geometry.zoomed)
            assertFalse(v.acceptsInput)
        }
        await("view-only pinch") { near(surface.rgb(.625f,.375f),239,76,89) }
        onActivity { a ->
            val session = checkNotNull(a.session)
            session.menu()
            assertTrue(checkNotNull(a.option(a.t("显示完整桌面"))).performClick())
            assertTrue(session.observing)
            assertTrue(session.observe(false))
        }
        await("restored fit") { near(surface.rgb(.625f,.375f),40,184,134) }
        for (hold in listOf(true,false)) onActivity { a ->
            val session = checkNotNull(a.session)
            session.menu()
            val row = checkNotNull(a.option(a.t("暂停自动调整分辨率")))
            assertEquals(!hold, row.isActivated)
            assertTrue(row.performClick())
            assertEquals(hold, session.displayState.heldDisplay > 0L)
            assertEquals(peer.resolution, session.profile.resolution)
        }
        // Holding the mode from the menu must still capture the full
        // virtual desktop during a drag, then the split layout after release.
        fun requestedMode(): Long {
            var size = 0L
            onActivity { a ->
                val session = checkNotNull(a.session)
                val hold = checkNotNull((checkNotNull(session.web).pipe.target as Viewer).windowControl())
                assertTrue(hold(true))
                size = session.displayState.heldDisplay
                assertTrue(hold(false))
            }
            return size
        }
        val full = requestedMode()
        input {
            it.pipe.move(.5f, .5f, false)
            it.pipe.button(1)
            it.layoutParams = it.layoutParams.apply { width = it.width / 2 }
        }
        SystemClock.sleep(600)
        input {
            assertEquals(it.layoutParams.width, it.width)
            assertTrue(it.pipe.dragging)
        }
        assertEquals(full, requestedMode())
        // Cover another debounce interval after resuming from the menu.
        SystemClock.sleep(350)
        input { it.pipe.button(0) }
        SystemClock.sleep(600)
        assertNotEquals(full, requestedMode())
        input { it.layoutParams = it.layoutParams.apply { width = MATCH } }
    }

    @Test fun readOnlyQualityIsTemporaryAndFollowsTheAutomaticReconnect() {
        for (q in StandardQuality.entries) {
            val profile = peer.copy(standardQuality = q)
            val json = profile.toJson()
            assertEquals(q == StandardQuality.REDUCED, json.getBoolean("reduced"))
            assertEquals(profile, Profile.fromJson(json))
            assertEquals(peer.binding(), profile.binding())
        }
        FixtureLink().use { link ->
            val saved = peer.copy(port=link.port,readOnly=true,standardQuality=StandardQuality.REDUCED)
            useDesktop(saved) { original ->
                fun choose(before: StandardQuality, after: StandardQuality) = onActivity { a ->
                    val session = checkNotNull(a.session)
                    assertTrue(session.observing)
                    assertEquals(saved.standardQuality, session.profile.standardQuality)
                    session.menu()
                    assertNull(a.option(a.t("暂停自动调整分辨率")))
                    val row = checkNotNull(a.option(a.t("标准画质")))
                    assertSame(row, a.option(a.t(before.label)))
                    assertTrue(row.performClick())
                    assertTrue(checkNotNull(a.option(a.t(before.label))).isSelected)
                    assertTrue(checkNotNull(a.option(a.t(after.label))).performClick())
                    assertEquals(after, session.standardQuality)
                }
                // A menu selection is initially queued. Wait for the writer
                // to finish SetEncodings and the refresh before killing TCP.
                fun sent(quality: StandardQuality) = await("sent ${quality.code}") {
                    var active: StandardQuality? = null
                    onActivity { active = it.session?.qualityControl?.active }
                    active == quality
                }
                choose(StandardQuality.REDUCED, StandardQuality.GRAY)
                sent(StandardQuality.GRAY)
                link.drop()
                await("read-only reconnect",15_000) { link.count.get() >= 2 }
                assertNotSame(original,plane())
                choose(StandardQuality.GRAY, StandardQuality.FULL)
                sent(StandardQuality.FULL)
            }
        }
    }

    @Test fun interruptedDesktopCanRetryOnceOrCancelTheCountdown() {
        FixtureLink().use { link ->
            useDesktop(peer.copy(port=link.port,readOnly=true)) {
                // Refuse subsequent TCP dials so the automatic 500 ms retry
                // leads to the one-second wait, then two seconds, not five.
                link.close()
                for (seconds in 1..2) {
                    await("reconnect countdown $seconds",3000) {
                        var tapped=false
                        onActivity { a ->
                            val root=a.window.decorView
                            val text=a.t("%d 秒后自动重连").replace("%d",seconds.toString())
                            if (root.caption(text)?.isShown!=true) return@onActivity
                            val retry=root.caption(a.t("立即重连"))?.takeIf { it.isShown } ?: return@onActivity
                            val session=checkNotNull(a.session)
                            assertTrue(!session.ready && session.observing)
                            assertFalse(checkNotNull(session.web).remoteInput)
                            if (seconds==1) {
                                tapped=retry.performClick()
                                assertFalse(retry.isShown)
                                retry.performClick() // A second activation cannot start a second dial.
                            } else {
                                tapped=checkNotNull(root.caption(a.t("取消"))).performClick()
                                assertNull(a.session)
                            }
                        }
                        tapped
                    }
                }
            }
        }
    }

    @Test fun savedRetryKeepsLocalChoicesWithoutRewritingTheVault() {
        FixtureLink().use { link ->
            val saved = peer.copy(port=link.port, remember=true)
            val store = context.getSharedPreferences("connections", android.content.Context.MODE_PRIVATE)
            var writes = 0
            val listener = android.content.SharedPreferences.OnSharedPreferenceChangeListener { _, key ->
                if (key == "secret.${saved.id}") writes++
            }
            store.registerOnSharedPreferenceChangeListener(listener)
            try {
                useDesktop(saved) { original ->
                    onActivity { a ->
                        a.prefs.set("reconnect",false)
                        val session = checkNotNull(a.session)
                        assertEquals(1,writes)
                        assertTrue(session.observe(true))
                        session.menu()
                        assertTrue(checkNotNull(a.option(a.t("静音"))).performClick())
                        checkNotNull(session.web).captureChoices.shortcutsSuspended = true
                    }
                    link.drop()
                    await("manual connection option") {
                        var offered = false
                        onActivity { a ->
                            if (a.session == null && a.dialogs.any { it.isShowing }) {
                                val failure = JSONObject(a.support.report()).getJSONObject("failure")
                                assertEquals("streaming", failure.getString("stage"))
                                assertTrue(failure.getLong("firstPictureMs") >= 0)
                                offered = checkNotNull(a.option(a.t("连接"))).performClick()
                            }
                        }
                        offered
                    }
                    assertNotSame(original,plane())
                    onActivity { a ->
                        val next = checkNotNull(a.session)
                        assertFalse(JSONObject(a.support.report()).has("failure"))
                        assertTrue(next.observing && next.playbackMuted)
                        assertTrue(checkNotNull(next.web).captureChoices.shortcutsSuspended)
                        assertFalse(checkNotNull(next.web).remoteInput)
                        assertEquals(1,writes)
                    }
                }
            } finally {
                store.unregisterOnSharedPreferenceChangeListener(listener)
                Vault(context).delete(saved.id)
            }
        }
    }

    @Test fun reconnectReplacesSurfaceAndInvalidatesOldKeyboard() {
        FixtureLink().use { link ->
            useDesktop(peer.copy(port=link.port)) { old ->
                input { it.pipe.pinch(.25f,.25f,.25f,.25f,3f) }
                await("manual crop") { near(old.rgb(.625f,.375f),239,76,89) }
                lateinit var original: android.view.inputmethod.InputConnection
                input {
                    it.inputOptions = it.inputOptions.copy(systemShortcuts = true)
                    assertTrue(it.acceptsShortcuts)
                    val now = SystemClock.uptimeMillis()
                    val esc = KeyEvent(now,now,KeyEvent.ACTION_DOWN,KeyEvent.KEYCODE_ESCAPE,
                        0,0,9999,0,0,InputDevice.SOURCE_KEYBOARD)
                    assertTrue(it.dispatchKeyEventPreIme(esc))
                    assertTrue(it.dispatchKeyEventPreIme(KeyEvent.changeTimeRepeat(esc,now+550,1)))
                    assertTrue(it.dispatchKeyEventPreIme(KeyEvent.changeAction(esc,KeyEvent.ACTION_UP)))
                    assertTrue(it.systemShortcutsSuspended)
                    val session = checkNotNull((it.context as MainActivity).session)
                    assertTrue(session.observe(true))
                    it.resumeSystemShortcuts() // cannot opt in while read-only
                    assertTrue(session.observe(false))
                    assertFalse(it.acceptsShortcuts)
                    it.setKeyboard(true)
                    original = checkNotNull(it.onCreateInputConnection(android.view.inputmethod.EditorInfo()))
                    assertTrue(it.shortcut("Cmd+Tab"))
                }
                link.drop()
                await("credentialed reconnect",15_000) { link.count.get() >= 2 }
                val next = plane()
                assertNotSame(old,next)
                assertFalse(checkNotNull(old.layer).holder.surface.isValid)
                await("reconnected crop") { near(next.rgb(.625f,.375f),239,76,89) }
                input { it.pipe.zoomAtPointer(.25f) }
                await("replacement raster") { near(next.rgb(.75f,.25f),40,184,134) }
                input {
                    // A reconnect may reuse the overlay, but an older editor
                    // must never regain focus on a newly created surface.
                    assertFalse(original.commitText("stale",1))
                    assertTrue(it.shortcut("Cmd+Tab"))
                    assertTrue(it.systemShortcutsSuspended)
                    assertFalse(it.acceptsShortcuts)
                }
                onActivity { a ->
                    a.session?.menu()
                    assertTrue(checkNotNull(a.option(a.t("接管系统快捷键"))).performClick())
                }
                await("explicit shortcut capture after reconnect") {
                    var enabled = false
                    input { enabled = it.acceptsShortcuts && it.captureChoices.pointer == false }
                    enabled
                }
            }
        }
    }
}
