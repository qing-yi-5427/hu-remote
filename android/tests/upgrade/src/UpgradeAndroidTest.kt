package top.qyvega.hu

import android.content.Context
import android.os.Build
import android.os.SystemClock
import android.view.View
import androidx.test.core.app.ActivityScenario
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Test

/** Only a disposable package may write the fabricated profiles below.
 * Do not log, serialize or include login fields in assertion messages. */
class UpgradeAndroidTest {
    private val context = InstrumentationRegistry.getInstrumentation().targetContext
    private val direct = Profile(id = "synthetic-direct", label = "回环", user = "fixture",
        host = "127.0.0.1", port = 15921, remember = true, mode = "share", codec = "auto")
    private val tunnel = direct.copy(id = "synthetic-tunnel", label = "Remote ✓",
        host = "saved.invalid", mode = "highperf", codec = "hevc", resolution = "3840x2160@2",
        fallback = "backup.invalid", fallbackPort = 15901,
        sshFallback = true, sshHost = "tunnel.invalid", sshPort = 15922, sshUser = "offline")
        // Both builds must read the original on-disk flag, even when its Kotlin model changes.
        .let { Profile.fromJson(it.toJson().put("reduced", true)) }
    private val temporary = direct.copy(id = "synthetic-tmp", mode = "virtual", remember = false)
    private val consent = direct.copy(id = "synthetic-observe", auth = "observe", readOnly = true)
    private val all = listOf(direct, tunnel, temporary, consent)
    private val vault by lazy { Vault(context) }
    private val prefs by lazy { Preferences(context) }

    private fun write() {
        check(vault.profiles().isEmpty())
        for (flag in listOf("discover", "sync", "reconnect", "autoKeyboard")) prefs.set(flag, false)
        prefs.set("reverseScroll", true)
        prefs.set("appearance", "dark")
        prefs.set("language", "ja")
        prefs.set("speed", "1.75")
        prefs.set("nativeRaw", true)
        vault.save(direct, Login("fixture-pass"))
        val artificial = Login("test-only", ByteArray(137) { it.toByte() }, "not-a-key")
        try {
            vault.save(tunnel, artificial)
            vault.save(temporary, artificial)
            vault.save(consent, artificial)
        } finally { artificial.erase() }
        Tunnel.trust(context, tunnel, "synthetic-only")
    }

    private fun verify() {
        check(tunnel.reduced)
        check(vault.profiles().toSet() == all.toSet())
        check(prefs.locale == "ja" && prefs.dark)
        check(!prefs.flag("discover", true) && !prefs.flag("sync", true) && !prefs.flag("reconnect", true))
        check(prefs.flag("nativeRaw"))
        val inputs = prefs.inputs()
        check(!inputs.autoKeyboard && inputs.reverseScroll && inputs.speed == 1.75f)
        check(vault.load(direct).password == "fixture-pass")
        val artificial = vault.load(tunnel)
        try {
            check(artificial.password == "test-only" && artificial.passphrase == "not-a-key")
            check(artificial.privateKey?.contentEquals(ByteArray(137) { it.toByte() }) == true)
        } finally { artificial.erase() }
        for (profile in listOf(temporary, consent)) {
            val absent = vault.load(profile)
            check(absent.password.isEmpty() && absent.passphrase.isEmpty() && absent.privateKey == null)
        }
        check(runCatching { Tunnel.trust(context, tunnel, "unexpected") }.exceptionOrNull() is ChangedKey)
        Tunnel.trust(context, tunnel, "synthetic-only")
    }

    private fun connect(mismatch: Boolean) {
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            scenario.onActivity { activity ->
                activity.open(direct, vault.load(direct))
                checkNotNull(activity.session)
            }
            val deadline = SystemClock.elapsedRealtime() + 18_000
            var done = false
            while (!done) {
                scenario.onActivity { activity ->
                    val session = activity.session
                    if (session == null) {
                        check(mismatch)
                        val views = arrayListOf<View>()
                        val text = activity.t("设备身份校验失败，请核对地址和密钥")
                        for (dialog in activity.dialogs.filter { it.isShowing }) {
                            dialog.window?.decorView?.findViewsWithText(views, text, View.FIND_VIEWS_WITH_TEXT)
                        }
                        check(views.isNotEmpty())
                        done = true
                    } else if (session.ready) {
                        check(!mismatch)
                        done = true
                    }
                }
                check(SystemClock.elapsedRealtime() < deadline)
                if (!done) SystemClock.sleep(75)
            }
            scenario.onActivity { activity ->
                activity.dialogs.toList().forEach { it.dismiss() }
                activity.session?.end()
            }
        }
    }

    @Test fun savedLoginAndPinnedPeersSurviveAnInPlaceUpdate() {
        check(BuildConfig.DEBUG && context.packageName == "top.qyvega.hu.nativeqa.upgrade.debug")
        check(Build.HARDWARE in listOf("ranchu", "goldfish") || Build.PRODUCT.startsWith("sdk_gphone"))
        val stage = InstrumentationRegistry.getArguments().getString("huUpgrade")
        check(stage in listOf("seed", "check"))
        if (stage == "seed") write()
        verify()
        if (stage == "check") connect(mismatch = true)
        connect(mismatch = false)
        verify()
        for (name in listOf("connections", "options", "ssh")) {
            check(context.getSharedPreferences(name, Context.MODE_PRIVATE).edit().commit())
        }
    }
}
