package top.qyvega.hu

import android.Manifest
import android.app.*
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.Color
import android.hardware.biometrics.BiometricManager
import android.hardware.biometrics.BiometricPrompt
import android.net.Uri
import android.os.*
import android.view.*
import android.widget.*
import java.util.concurrent.Executors

class MainActivity : Activity() {
    internal val prefs by lazy { Preferences(this) }
    internal val vault by lazy { Vault(this) }
    internal val support by lazy { Support(this) }
    internal val dialogs = mutableListOf<Dialog>()
    internal val main = Handler(Looper.getMainLooper())
    internal val io = Executors.newCachedThreadPool()
    internal val root by lazy { FrameLayout(this) }
    internal var session: RemoteSession? = null
    internal var nearby: List<Nearby> = emptyList()
    internal var page = "home"
    internal val dark get() = prefs.dark
    internal val lockedByDefault get() = prefs.flag("lock")
    internal val wide get() = windowManager.currentWindowMetrics.bounds.width() >= dp(820)
    internal var foreground = false
    internal var editor: Editor? = null
    internal var home: Home? = null
    private var discovery: Discovery? = null
    internal var discoveryState=DiscoveryState.SEARCHING
        private set
    private var unlockSignal: CancellationSignal? = null
    private var locked = false
    internal val canInteract get() = foreground && !locked && !isInPictureInPictureMode && !isFinishing && !isDestroyed
    private var launchId: String? = null
    private var picker: ((List<Uri>) -> Unit)? = null
    internal val canAutoPip get() = prefs.flag("pip") && !lockedByDefault && !locked &&
        picker==null && dialogs.none { it.isShowing } && !isFinishing
    private val lockCover by lazy {
        FrameLayout(this).apply {
            setBackgroundColor(color("111622"))
            isClickable = true
            isFocusable = true
            elevation = dp(100).toFloat()
        }
    }

    internal fun t(s: String) = prefs.t(s)
    internal fun notice(s: String) { Toast.makeText(this,s,Toast.LENGTH_SHORT).show() }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (dark) setTheme(R.style.DarkTheme)
        transparentBars(window)
        window.setDecorFitsSystemWindows(false)
        root.clipToPadding = false
        root.setOnApplyWindowInsetsListener { _, ins ->
            val bars = ins.getInsets(WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout())
            val ime = ins.getInsets(WindowInsets.Type.ime()).bottom
            if (session == null) root.setPadding(bars.left,bars.top,bars.right,maxOf(bars.bottom,ime))
            else {
                root.setPadding(0,0,0,0)
                session?.insets(ins)
            }
            ins
        }
        setContentView(root)
        if (Build.VERSION.SDK_INT >= 33) {
            onBackInvokedDispatcher.registerOnBackInvokedCallback(
                android.window.OnBackInvokedDispatcher.PRIORITY_DEFAULT, ::handleBack
            )
        }
        support.install()
        launchId = intent.getStringExtra("profile")
        if (lockedByDefault) cover() else home()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        if (session == null) launchId = intent.getStringExtra("profile")
        if (foreground && !locked) launchShortcut()
    }

    private fun launchShortcut() {
        val id = launchId ?: return
        launchId = null
        if (session != null) return
        vault.profiles().firstOrNull { it.id == id }?.let { select(it) }
    }

    @Suppress("DEPRECATION")
    internal fun transparentBars(w: Window) {
        w.clearFlags(WindowManager.LayoutParams.FLAG_TRANSLUCENT_STATUS or WindowManager.LayoutParams.FLAG_TRANSLUCENT_NAVIGATION)
        w.addFlags(WindowManager.LayoutParams.FLAG_DRAWS_SYSTEM_BAR_BACKGROUNDS)
        w.statusBarColor = Color.TRANSPARENT
        w.navigationBarColor = Color.TRANSPARENT
        w.navigationBarDividerColor = Color.TRANSPARENT
        w.isStatusBarContrastEnforced = false
        w.isNavigationBarContrastEnforced = false
    }

    @Suppress("DEPRECATION") // Android 11 names BEHAVIOR_DEFAULT as BEHAVIOR_SHOW_BARS_BY_SWIPE.
    internal fun styleBars(w: Window, remote: Boolean) {
        val bars = WindowInsets.Type.systemBars()
        w.insetsController?.apply {
            val flags = WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS or WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS
            setSystemBarsAppearance(if (dark || remote) 0 else flags, flags)
            // Sticky immersive mode disables edge Back on gesture-navigation tablets.
            systemBarsBehavior = when {
                !remote -> WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
                Build.VERSION.SDK_INT >= 31 -> WindowInsetsController.BEHAVIOR_DEFAULT
                else -> WindowInsetsController.BEHAVIOR_SHOW_BARS_BY_SWIPE
            }
            if (remote) hide(bars) else show(bars)
        }
    }

    internal fun applyWindow(remote: Boolean) {
        styleBars(window,remote)
        window.setSoftInputMode(if (remote) WindowManager.LayoutParams.SOFT_INPUT_ADJUST_NOTHING
            else WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE)
        if (lockedByDefault) window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        else window.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
        if (remote) window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        else window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        root.requestApplyInsets()
    }

    internal fun home(target: String = page) {
        if (locked || session != null || isDestroyed) return
        page = target
        applyWindow(false)
        root.glass(dark,0,desktop=true)
        root.removeAllViews()
        home = Home(this).also { root.addView(it.create(), MATCH,MATCH) }
        updateDiscovery()
    }

    internal fun edit(p: Profile = Profile()) {
        editor?.dispose()
        editor = Editor(this,p)
        home("edit")
    }

    internal fun exitEditor() {
        editor?.dispose()
        editor = null
        home("home")
    }

    internal fun select(p: Profile) {
        val login = runCatching { vault.load(p) }.getOrNull()
        if (p.auth == "account" && (login == null || login.password.isEmpty())) edit(p)
        else open(p,login ?: Login())
    }

    internal fun open(p: Profile, login: Login, testPage: String? = null) {
        if (locked || session != null || !foreground) return
        dialogs.toList().forEach { it.dismiss() }
        discovery?.close()
        discovery = null
        editor?.dispose()
        editor = null
        page = "home"
        home = null
        val resolved = if (discoveryEnabled) nearby.firstOrNull { it.service == p.service && it.port == p.port }?.ip else null
        val remote = RemoteSession(this,p,login,resolved)
        session = remote
        applyWindow(true)
        remote.start(if (BuildConfig.DEBUG) testPage else null)
    }

    internal val discoveryEnabled get() = prefs.flag("discover",!BuildConfig.DEBUG)
    internal fun enableDiscovery() {
        prefs.set("discover",true)
        updateDiscovery()
        home?.devices()
    }

    internal fun refreshDiscovery() {
        if (discovery==null) updateDiscovery() else discovery?.refresh()
    }

    private fun updateDiscovery() {
        val enabled = discoveryEnabled && foreground && !locked &&
            session == null && page == "home"
        if (enabled && discovery == null) {
            nearby = emptyList()
            discovery = Discovery(this) { items,state ->
                nearby = items
                discoveryState = state
                home?.devices()
            }.also { it.start() }
        } else if (!enabled) {
            discovery?.close()
            discovery = null
        }
    }

    override fun onConfigurationChanged(config: Configuration) {
        super.onConfigurationChanged(config)
        if (session == null && !locked) {
            editor?.snapshot()
            home()
        } else if (!locked) session?.configuration()
    }

    override fun onResume() {
        super.onResume()
        foreground = true
        if (BuildConfig.DEBUG && !locked && session==null) {
            val marker=filesDir.resolve("qa-mode")
            if (marker.exists()) {
                val mode=marker.readText().trim()
                marker.delete()
                root.post {
                    if (!foreground || locked || session!=null) return@post
                    when(mode) {
                        "lab" -> GestureLab(this).open(true)
                        "hp" -> Class.forName("top.qyvega.hu.HpLoopback")
                            .getMethod("start",MainActivity::class.java).invoke(null,this)
                        "hp3" -> Class.forName("top.qyvega.hu.HpLoopback")
                            .getMethod("startCycles",MainActivity::class.java,Int::class.javaPrimitiveType)
                            .invoke(null,this,3)
                        "bench","bench2728","bench3408" -> {
                            val query = when(mode) {
                                "bench2728" -> "?size=2728x1818"
                                "bench3408" -> "?size=3408x2272"
                                else -> ""
                            }
                            open(Profile(host="127.0.0.1",port=15900),Login(),"media-test.html"+query)
                        }
                        "fixture" -> {
                            val previous=prefs.flag("sync",true)
                            prefs.set("sync",false)
                            try {
                                open(Profile(host="127.0.0.1",port=15900,mode="share",user="fixture"),Login("fixture-pass"))
                            } finally {
                                prefs.set("sync",previous)
                            }
                        }
                    }
                }
            }
        }
        if (locked) promptLock()
        else {
            session?.resume()
            updateDiscovery()
            launchShortcut()
        }
    }

    override fun onPause() {
        foreground = false
        session?.pause()
        updateDiscovery()
        super.onPause()
    }

    override fun onStop() {
        super.onStop()
        if (lockedByDefault && !isInPictureInPictureMode && !isChangingConfigurations && !isFinishing) cover()
        session?.background()
    }

    override fun onUserLeaveHint() {
        super.onUserLeaveHint()
        if (Build.VERSION.SDK_INT < 31 && canAutoPip) session?.pip()
    }

    override fun onPictureInPictureModeChanged(isInPictureInPictureMode: Boolean, newConfig: Configuration) {
        super.onPictureInPictureModeChanged(isInPictureInPictureMode, newConfig)
        session?.mini(isInPictureInPictureMode)
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        val web = session?.web
        if (!locked && web?.remoteInput == true && web.handleRemoteKey(event)) return true
        return super.dispatchKeyEvent(event)
    }

    @Deprecated("Also handles Android 11 and 12")
    override fun onBackPressed() = handleBack()

    private fun handleBack() {
        when {
            locked -> finish()
            session != null -> session?.back()
            page == "edit" -> exitEditor()
            page != "home" -> home("home")
            else -> moveTaskToBack(true)
        }
    }

    private fun cover() {
        if (locked) return
        locked = true
        session?.web?.inputForeground = false
        dialogs.toList().forEach { it.dismiss() }
        lockCover.removeAllViews()
        val ui = Design(this)
        lockCover.addView(ui.button(t("解锁互"),true) { promptLock() },
            FrameLayout.LayoutParams(WRAP,WRAP,Gravity.CENTER))
        root.addView(lockCover,MATCH,MATCH)
        lockCover.requestFocus()
    }

    private fun promptLock() {
        verify(t("解锁互")) {
            locked = false
            root.removeView(lockCover)
            if (session == null) home() else session?.resume()
            launchShortcut()
        }
    }

    internal fun verify(title: String, allowed: () -> Unit) {
        if (unlockSignal != null) return
        val methods = BiometricManager.Authenticators.BIOMETRIC_STRONG or BiometricManager.Authenticators.DEVICE_CREDENTIAL
        if (getSystemService(BiometricManager::class.java).canAuthenticate(methods) != BiometricManager.BIOMETRIC_SUCCESS) {
            notice(t("请先设置系统锁屏密码"))
            return
        }
        val signal = CancellationSignal()
        unlockSignal = signal
        BiometricPrompt.Builder(this).setTitle(title).setAllowedAuthenticators(methods).build()
            .authenticate(signal,mainExecutor,object : BiometricPrompt.AuthenticationCallback() {
                override fun onAuthenticationError(errorCode: Int, errString: CharSequence) {
                    if (signal === unlockSignal) unlockSignal = null
                }
                override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
                    if (signal !== unlockSignal) return
                    unlockSignal = null
                    if (!isFinishing && !isDestroyed) allowed()
                }
            })
    }

    internal fun pick(multiple: Boolean, call: (List<Uri>) -> Unit) {
        if (picker != null) return
        picker = call
        session?.updatePip()
        runCatching {
            startActivityForResult(Intent(Intent.ACTION_OPEN_DOCUMENT).setType("*/*")
                .addCategory(Intent.CATEGORY_OPENABLE).putExtra(Intent.EXTRA_ALLOW_MULTIPLE,multiple),101)
        }.onFailure { picker = null; session?.updatePip(); notice(t("无法打开文件")) }
    }

    @Deprecated("System document picker")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode,resultCode,data)
        if (requestCode != 101) return
        val call = picker
        picker = null
        session?.updatePip()
        val clip = data?.clipData
        val uris = if (resultCode != RESULT_OK) emptyList()
            else if (clip == null) listOfNotNull(data?.data)
            else (0 until minOf(clip.itemCount,32)).mapNotNull { clip.getItemAt(it).uri }
        call?.invoke(uris.filter { it.scheme == "content" && it.authority != "$packageName.share" })
    }

    internal fun notifyPermission() {
        if (Build.VERSION.SDK_INT >= 33 && checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED &&
            !prefs.flag("askedNotifications")) {
            prefs.set("askedNotifications",true)
            requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS),105)
        }
    }

    override fun onDestroy() {
        unlockSignal?.cancel()
        unlockSignal = null
        discovery?.close()
        dialogs.toList().forEach { it.dismiss() }
        session?.end(false)
        editor?.dispose()
        io.shutdown()
        super.onDestroy()
    }
}
