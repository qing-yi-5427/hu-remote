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
    internal val root: FrameLayout by lazy {
        object : FrameLayout(this@MainActivity) {
            // A running desktop needs its attached Surface. Expose only the
            // cover even to services requesting otherwise unimportant views.
            override fun addChildrenForAccessibility(outChildren: ArrayList<View>) {
                if (!locked) super.addChildrenForAccessibility(outChildren)
                else if (lockCover.parent === this) outChildren.add(lockCover)
            }

            override fun onRequestSendAccessibilityEvent(
                child: View, event: android.view.accessibility.AccessibilityEvent
            ): Boolean = (!locked || child === lockCover) && super.onRequestSendAccessibilityEvent(child,event)
        }
    }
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
    internal val canInteract get() = foreground && !locked && session?.miniRequested != true &&
        !isInPictureInPictureMode && !isFinishing && !isDestroyed
    private var launchId: String? = null
    private var pendingNotice: SessionNotice? = null
    private var picker: ((List<Uri>) -> Unit)? = null
    private var picked: List<Uri>? = null
    internal val canAutoPip get() = prefs.flag("pip") && !lockedByDefault && !locked &&
        picker==null && dialogs.none { it.isShowing } && !isFinishing
    private val lockCover by lazy {
        FrameLayout(this).apply {
            setBackgroundColor(color("111622"))
            isClickable = true
            isFocusableInTouchMode = true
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
        cancelRead()
        if (session == null) launchId = intent.getStringExtra("profile")
        if (foreground && !locked) resumeForegroundActions()
    }

    internal fun sessionEnded(notice: SessionNotice) {
        if (session != null || isFinishing || isDestroyed) return
        pendingNotice = notice
        resumeForegroundActions()
    }

    private fun resumeForegroundActions() {
        if (!canInteract) return
        deliverPicked()
        if (session != null) return
        val id = launchId
        launchId = null
        if (id != null) {
            vault.profiles().firstOrNull { it.id == id }?.let {
                pendingNotice = null
                select(it)
                return
            }
        }
        val notice = pendingNotice ?: return
        val target = home ?: return
        pendingNotice = null
        target.sessionEnded(notice)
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
        val position = if (target == page) home?.position() else null
        if (target != page) cancelRead()
        page = target
        applyWindow(false)
        root.glass(dark,0,desktop=true)
        root.removeAllViews()
        home = Home(this).also { root.addView(it.create(position), MATCH,MATCH) }
        updateDiscovery()
    }

    private var pendingRead: Runnable? = null
    private var waitingForLogin: Dialog? = null

    private fun cancelRead() {
        pendingRead?.let { main.removeCallbacks(it) }
        pendingRead = null
        waitingForLogin?.dismiss()
        waitingForLogin = null
    }

    // AndroidKeyStore calls may wait on a system service. A result belongs to
    // the initiating tap only, even when the same Mac is selected again.
    private fun readLogin(p: Profile, use: (Login) -> Unit) {
        cancelRead()
        if (!canInteract || session != null) return
        if (!p.remember || p.auth != "account") return use(Login())
        val request = Runnable {
            if (canInteract && dialogs.none { it.isShowing }) {
                val ui = Design(this)
                waitingForLogin = ui.panel(t("正在读取登录信息")) {
                    body.add(ui.text(p.title))
                    done(t("取消")) { cancelRead() }
                }.dialog
            }
        }
        pendingRead = request
        main.postDelayed(request, 300)
        io.execute {
            val login = runCatching { vault.load(p) }.getOrElse { Login() }
            main.post {
                if (pendingRead !== request) return@post login.erase()
                val current = canInteract && session == null && waitingForLogin?.isShowing != false &&
                    dialogs.none { it.isShowing && it !== waitingForLogin }
                cancelRead()
                if (current) use(login) else login.erase()
            }
        }
    }

    internal fun edit(p: Profile = Profile()) = readLogin(p) { showEditor(p,it) }

    private fun showEditor(p: Profile, login: Login, forConnection: Boolean = false) {
        editor?.dispose()
        editor = Editor(this,p,login,forConnection)
        home("edit")
    }

    internal fun exitEditor() {
        editor?.dispose()
        editor = null
        home("home")
    }

    internal fun select(p: Profile, retry: RetryChoices? = null) = readLogin(p) { login ->
        if (p.auth == "account" && login.password.isEmpty()) showEditor(p,login,forConnection=true)
        else open(p,login,fromSaved = true,retry = retry)
    }

    internal fun open(p: Profile, login: Login, testPage: String? = null,
                      fromSaved: Boolean = false, retry: RetryChoices? = null) {
        cancelRead()
        if (locked || session != null || !foreground) { login.erase(); return }
        dialogs.toList().forEach { it.dismiss() }
        discovery?.close()
        discovery = null
        editor?.dispose()
        editor = null
        page = "home"
        home = null
        pendingNotice = null
        val resolved = if (discoveryEnabled) nearby.firstOrNull { it.service == p.service && it.port == p.port }?.ip else null
        val remote = RemoteSession(this,p,login,resolved,fromSaved,retry)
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

    override fun onStart() {
        super.onStart()
        // A split-screen or PiP window may be visible without input focus.
        if (!locked) session?.showOutput()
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
                        "fixture" -> {
                            val previous=prefs.flag("sync",true)
                            prefs.set("sync",false)
                            try {
                                open(Profile(host="127.0.0.1",port=15900,mode="share",user="fixture"),Login("fixture-pass"))
                            } finally {
                                prefs.set("sync",previous)
                            }
                        }
                        else -> Class.forName("top.qyvega.hu.DebugViewer")
                            .getMethod("run",MainActivity::class.java,String::class.java)
                            .invoke(null,this,mode)
                    }
                }
            }
        }
        if (locked) promptLock()
        else {
            session?.resume()
            updateDiscovery()
            resumeForegroundActions()
        }
    }

    override fun onPause() {
        foreground = false
        cancelRead()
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

    @Suppress("DEPRECATION")
    private fun handleBack() {
        // Immediately after show(), Back can still be routed to the
        // Activity. Let the dialog apply its own cancel policy first.
        val modal = dialogs.lastOrNull { it.isShowing }
        when {
            locked -> finish()
            pendingRead != null -> cancelRead()
            session != null && modal != null -> modal.onBackPressed()
            session != null -> session?.back()
            page == "edit" -> exitEditor()
            page != "home" -> home("home")
            else -> moveTaskToBack(true)
        }
    }

    // The session frame stays below the lock. Its surface must not be
    // destroyed by a screen lock or a cancelled authentication prompt.
    private fun blockContent(block: Boolean) {
        val content = root.getChildAt(0) as? ViewGroup ?: return
        content.importantForAccessibility = if (block) View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
            else View.IMPORTANT_FOR_ACCESSIBILITY_AUTO
        content.descendantFocusability = if (block) ViewGroup.FOCUS_BLOCK_DESCENDANTS
            else ViewGroup.FOCUS_BEFORE_DESCENDANTS
    }

    private fun cover() {
        if (locked) return
        // Unlock rebuilds the form. Keep the draft strictly in the existing
        // editor, just as on rotation. Never send field text to saved state.
        editor?.snapshot()
        locked = true
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        // A hidden editor is rebuilt on unlock anyway. Remove its fields
        // from the window entirely, including the current IME connection.
        if (session == null) root.removeAllViews() else blockContent(true)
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
            if (session == null) home() else {
                blockContent(false)
                applyWindow(true)
                if (foreground) session?.resume()
            }
            resumeForegroundActions()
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
        if (picker != null || !canInteract) return
        val owner = session
        val draft = editor
        picker = { uris -> if (session === owner && editor === draft) call(uris) }
        session?.updatePip()
        runCatching {
            startActivityForResult(Intent(Intent.ACTION_OPEN_DOCUMENT).setType("*/*")
                .addCategory(Intent.CATEGORY_OPENABLE).putExtra(Intent.EXTRA_ALLOW_MULTIPLE,multiple),101)
        }.onFailure { picker = null; session?.updatePip(); notice(t("无法打开文件")) }
    }

    @Deprecated("System document picker")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode,resultCode,data)
        if (requestCode != 101 || picker == null || picked != null) return
        val clip = data?.clipData
        val uris = if (resultCode != RESULT_OK) emptyList()
            else if (clip == null) listOfNotNull(data?.data)
            else (0 until minOf(clip.itemCount,MAX_PICKED_FILES)).mapNotNull { clip.getItemAt(it).uri }
        picked = uris.filter { it.scheme == "content" && it.authority != "$packageName.share" }
        deliverPicked()
    }

    // A document result can arrive while paused or behind the app lock.
    // Keep just the selection until the user returns to the same context.
    private fun deliverPicked() {
        val uris = picked ?: return
        if (!canInteract) return
        val call = picker
        picked = null
        picker = null
        session?.updatePip()
        call?.invoke(uris)
    }

    internal fun notifyPermission() {
        if (Build.VERSION.SDK_INT >= 33 && checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED &&
            !prefs.flag("askedNotifications")) {
            prefs.set("askedNotifications",true)
            requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS),105)
        }
    }

    override fun onDestroy() {
        cancelRead()
        unlockSignal?.cancel()
        unlockSignal = null
        picker = null
        picked = null
        discovery?.close()
        dialogs.toList().forEach { it.dismiss() }
        session?.end(false)
        editor?.dispose()
        io.shutdown()
        super.onDestroy()
    }
}
