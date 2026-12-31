package top.qyvega.hu

import android.app.Activity
import android.app.Instrumentation
import android.content.ClipData
import android.content.Intent
import android.content.IntentFilter
import android.net.Uri
import android.content.pm.ActivityInfo
import android.content.res.Configuration
import android.os.Build
import android.os.SystemClock
import android.view.ContentInfo
import android.view.View
import android.widget.EditText
import android.widget.TextView
import androidx.test.core.app.ActivityScenario
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Test
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/** Run this class alone in a fresh isolated upgrade APK. No clipboard access or connection. */
class EditorAddressAndroidTest {
    private fun MainActivity.find(label: String, flags: Int): View {
        val matches = arrayListOf<View>()
        root.findViewsWithText(matches, t(label), flags)
        return matches.first { it.isShown &&
            (it.contentDescription == t(label) || (it as? TextView)?.text == t(label)) }
    }

    private fun MainActivity.field(label: String) =
        find(label, View.FIND_VIEWS_WITH_CONTENT_DESCRIPTION) as EditText

    private fun MainActivity.save() = check(find("保存", View.FIND_VIEWS_WITH_TEXT).performClick())

    private fun EditText.paste(value: String) {
        requestFocus()
        selectAll()
        val clip = ClipData.newPlainText("fixture", value)
        check(performReceiveContent(ContentInfo.Builder(clip, ContentInfo.SOURCE_CLIPBOARD).build()) == null)
    }

    private fun ActivityScenario<MainActivity>.editSaved(profile: Profile) {
        var previous: Editor? = null
        onActivity { previous = it.editor; it.edit(profile) }
        val limit = SystemClock.elapsedRealtime() + 5000
        do {
            var shown = false
            onActivity { shown = it.editor != null && it.editor !== previous }
            if (shown) return
            SystemClock.sleep(25)
        } while (SystemClock.elapsedRealtime() < limit)
        error("Saved editor did not open")
    }

    private fun MainActivity.fallbackToggle(): View? {
        val matches = arrayListOf<View>()
        root.findViewsWithText(matches, t("高性能不可用时允许使用标准虚拟屏"), View.FIND_VIEWS_WITH_TEXT)
        return matches.firstOrNull { it.isShown }?.parent as? View
    }

    @Test fun oldDeviceCanDisableStandardFallbackWithoutReenteringItsLogin() {
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        check(BuildConfig.DEBUG && context.packageName == "top.qyvega.hu.nativeqa.upgrade.debug")
        check(Build.HARDWARE in listOf("ranchu", "goldfish"))
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            val json = Profile(host = "fixture.invalid", user = "fixture", remember = true).toJson()
            json.remove("allowStandardFallback")
            val old = Profile.fromJson(json)
            val vault = Vault(context)
            vault.save(old, Login("fixture-only"))
            try {
                scenario.editSaved(old)
                scenario.onActivity { a ->
                    val toggle = checkNotNull(a.fallbackToggle())
                    check(toggle.stateDescription == a.t("开"))
                    val on = toggle.createAccessibilityNodeInfo()
                    check(on.className == "android.widget.Switch" && on.isCheckable && on.isChecked)
                    check(toggle.performClick())
                    check(!toggle.createAccessibilityNodeInfo().isChecked)
                    check(a.find("HEVC", View.FIND_VIEWS_WITH_TEXT).performClick())
                    check(a.fallbackToggle() == null)
                    check(a.find("自动", View.FIND_VIEWS_WITH_TEXT).performClick())
                    check(a.fallbackToggle()?.stateDescription == a.t("关"))
                    a.save()
                }
                val saved = vault.profiles().first { it.id == old.id }
                check(!saved.toJson().getBoolean("allowStandardFallback") && saved.mode == "highperf")
                check(vault.load(saved).password == "fixture-only")
                scenario.editSaved(saved)
                scenario.onActivity { a -> check(a.fallbackToggle()?.stateDescription == a.t("关")) }
                for (other in listOf(saved.copy(mode = "share"), saved.copy(mode = "virtual"),
                    saved.copy(ssh = true), saved.copy(auth = "observe"))) {
                    scenario.editSaved(other)
                    scenario.onActivity { a -> check(a.fallbackToggle() == null) }
                }
            } finally { vault.delete(old.id) }
        }
    }

    @Test fun documentSelectionWaitsForForegroundAndStaysWithItsEditor() {
        val runner = InstrumentationRegistry.getInstrumentation()
        check(BuildConfig.DEBUG && runner.targetContext.packageName == "top.qyvega.hu.nativeqa.upgrade.debug")
        check(Build.HARDWARE in listOf("ranchu", "goldfish"))
        val uri = Uri.parse("content://fixture.invalid/selection")
        val result = Instrumentation.ActivityResult(Activity.RESULT_OK, Intent().setData(uri))
        val filter = IntentFilter(Intent.ACTION_OPEN_DOCUMENT).apply {
            addCategory(Intent.CATEGORY_OPENABLE)
            addDataType("*/*")
        }
        val monitor = runner.addMonitor(filter, result, true)
        try {
            ActivityScenario.launch(MainActivity::class.java).use { scenario ->
                var deliveries = 0
                scenario.onActivity { a ->
                    a.edit()
                    a.pick(false) { uris ->
                        check(a.canInteract && a.editor != null && uris == listOf(uri))
                        deliveries++
                    }
                }
                runner.waitForIdleSync()
                scenario.onActivity { a ->
                    check(deliveries == 1)
                    a.pick(false) { deliveries++ }
                    a.exitEditor()
                }
                runner.waitForIdleSync()
                scenario.onActivity { check(deliveries == 1 && monitor.hits == 2) }
            }
        } finally { runner.removeMonitor(monitor) }
    }

    @Test fun appLockDetachesTheDraftFromTheWindow() {
        val runner = InstrumentationRegistry.getInstrumentation()
        val context = runner.targetContext
        check(BuildConfig.DEBUG && context.packageName == "top.qyvega.hu.nativeqa.upgrade.debug")
        check(Build.HARDWARE in listOf("ranchu","goldfish"))
        val prefs = Preferences(context)
        check(!prefs.flag("lock"))
        try {
            ActivityScenario.launch(MainActivity::class.java).use { scenario ->
                val detached = CountDownLatch(1)
                lateinit var screen: MainActivity
                scenario.onActivity { a ->
                    screen = a
                    a.edit()
                    val field = a.field("IP 地址或主机名")
                    field.setText("desk.invalid")
                    check(field.isAttachedToWindow)
                    field.addOnAttachStateChangeListener(object : View.OnAttachStateChangeListener {
                        override fun onViewAttachedToWindow(v: View) = Unit
                        override fun onViewDetachedFromWindow(v: View) = detached.countDown()
                    })
                    prefs.set("lock", true)
                    // Cover the task with Home, without a second test Activity.
                    check(a.moveTaskToBack(true))
                }
                check(detached.await(5, TimeUnit.SECONDS))
                runner.runOnMainSync {
                    check(!screen.canInteract && !screen.isDestroyed && screen.root.isAttachedToWindow)
                    val children = arrayListOf<View>()
                    screen.root.addChildrenForAccessibility(children)
                    check(children.single() === screen.root.getChildAt(0) && screen.root.childCount == 1)
                }
            }
        } finally { prefs.set("lock",false) }
    }

    @Test fun pasteCorrectRotateAndSave() {
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        check(BuildConfig.DEBUG && context.packageName == "top.qyvega.hu.nativeqa.upgrade.debug")
        check(Build.VERSION.SDK_INT >= 31 && Build.HARDWARE in listOf("ranchu", "goldfish"))
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            var initial = 0
            scenario.onActivity { a ->
                check(a.vault.profiles().isEmpty())
                a.edit()
                val host = a.field("IP 地址或主机名")
                val port = a.field("端口")
                val user = a.field("Mac 用户名")
                user.setText("fixture")
                host.requestFocus()
                host.paste("vnc://other:invalid@mac.local:5922/")
                a.save()
                check(a.editor != null && a.vault.profiles().isEmpty() && user.text.toString() == "fixture")
                check(port.text.toString() == "5900")
                host.setText("mac.local:")
                host.append("5")
                check(host.text.toString() == "mac.local:5" && port.text.toString() == "5900")
                host.append("921")
                port.requestFocus()
                check(host.text.toString() == "mac.local" && port.text.toString() == "5921")
                host.requestFocus()
                host.paste("VnC://[2001:db8::2]:０５９２２/")
                check(host.text.toString() == "2001:db8::2" && port.text.toString() == "5922")
                port.setText("5923")
                host.paste("vnc://Mac.local/")
                check(host.text.toString() == "Mac.local" && port.text.toString() == "5923")
                initial = a.resources.configuration.orientation
                a.requestedOrientation = if (initial == Configuration.ORIENTATION_PORTRAIT)
                    ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE else ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
            }
            val deadline = SystemClock.elapsedRealtime() + 5000
            var rotated = false
            while (!rotated && SystemClock.elapsedRealtime() < deadline) {
                SystemClock.sleep(50)
                scenario.onActivity { rotated = it.resources.configuration.orientation != initial }
            }
            check(rotated)
            lateinit var old: Profile
            scenario.onActivity { a ->
                a.save()
                val saved = a.vault.profiles().single()
                check(saved.host == "Mac.local" && saved.port == 5923 && saved.user == "fixture")
                old = saved.copy(remember = true, fallback = "backup.local", sshHost = "tunnel.local")
                a.vault.save(old, Login("fixture-only"))
            }
            scenario.editSaved(old)
            scenario.onActivity { a ->
                a.field("IP 地址或主机名").paste("Mac.local:5924")
                check(a.field("端口").text.toString() == "5924")
                a.save()
                check(a.session == null && a.editor != null && a.vault.profiles().single() == old)
                check(a.vault.load(old).password == "fixture-only")
            }
        }
    }
}
