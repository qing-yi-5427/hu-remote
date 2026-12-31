package top.qyvega.hu

import android.app.AlarmManager
import android.app.PictureInPictureParams
import android.content.pm.PackageManager
import android.graphics.Color
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Rational
import android.view.*
import android.widget.*
import org.json.JSONArray
import org.json.JSONObject
import top.qyvega.hu.input.CaptureChoices
import top.qyvega.hu.input.RemoteInputView
import java.util.UUID

/** Same-Mac retries only. No Surface, cursor, stream handle or input permission. */
internal class SessionDisplay {
    data class Crop(val width: Int, val height: Int, val zoom: Float, val centerX: Float, val centerY: Float)
    var heldDisplay = 0L
    var monitor: JSONArray? = null
    var crop: Crop? = null
}

internal class PictureControls(
    val hasAudio: Boolean,
    val zoomed: Boolean,
    val refresh: () -> Boolean,
    val toggleZoom: () -> Boolean,
)

/** A manual retry may keep local choices, never a viewer, login, key or transfer. */
internal class RetryChoices(val observing: Boolean, val muted: Boolean,
                           val quality: StandardQuality, val captures: CaptureChoices,
                           val display: SessionDisplay)

// Held only by the current Activity while it waits to become interactive.
// No Login, Session, Activity, or callback survives through this notice.
internal class SessionNotice(val profile: Profile, val message: String,
                             val retry: RetryChoices?, val backgroundTimeout: Boolean)

internal class RemoteSession(
    a: MainActivity,
    val profile: Profile,
    private val login: Login,
    private val resolved: String?,
    private var saved: Boolean,
    retry: RetryChoices?,
) : Design(a) {
    val id = UUID.randomUUID().toString()
    private var relay: Relay?=null
    private var ssh: Tunnel?=null
    private var viewer: Viewer?=null
    private val handler=Handler(Looper.getMainLooper())
    val web: RemoteInputView? get()=viewer?.web
    var exchange=Exchange(a,this)
        private set
    val qualityControl get()=viewer?.qualityControl()
    private var nextRefreshMs=0L
    var standardQuality=retry?.quality ?: profile.standardQuality
        private set
    val displayState = retry?.display ?: SessionDisplay()
    var route=profile
        private set
    private var wakeSent=false
    private var canReopenTunnel=false
    private var waitingSince=SystemClock.elapsedRealtime()
    private var firstPictureMs: Long?=null
    private var recoveredMs: Long?=null
    var ready=false
        private set
    var observing=profile.observe || retry?.observing == true
        private set
    @Volatile private var ended=false
    private val captures=retry?.captures ?: CaptureChoices()
    private var captureTipShown=false
    private var authenticated=false
    private val audio = SessionAudio(
        muteOnConnect = profile.muteOnConnect && profile.session == "highperf",
        resumeMuted = retry?.muted,
    ) { command("audio", JSONObject().put("muted", it)) }
    internal val playbackMuted get() = audio.playbackMuted
    // Unlike focus, this survives split screen and picture-in-picture.
    internal var outputVisible = true
        private set
    private var displays=JSONArray()
    private var selectedDisplay: Long?=null
    private var authFailed=false
    private var hostError=false
    private var stage=SessionStage.CONNECT
    private var stats: SessionStats?=null
    private var showStats: TextView?=null
    private val frame=FrameLayout(a).apply { setBackgroundColor(Color.BLACK) }
    private val screen=FrameLayout(a)
    private val wifi=if (a.prefs.lowLatencyWifi) SessionWifi.forContext(a) else null
    internal var miniRequested=false
        private set
    private fun syncWifi() = wifi?.sync(
        connected=ready && !ended && a.session===this,
        interactive=!miniRequested && a.canInteract && screen.hasWindowFocus(),
        report=stats?.report
    )
    private val focusListener=ViewTreeObserver.OnWindowFocusChangeListener { focused ->
        if (!focused) {
            exchange.onFocusLost()
            wifi?.pause()
        } else if (!ended) {
            syncWifi()
            restoreFullscreen()
            exchange.onFocus()
        }
    }
    private val loadingCard=column().apply { gravity=Gravity.CENTER; glass(dark,26,.91f); pad(24) }
    private val loading=scroll(loadingCard)
    private val label=text(t("正在连接"),17,ink,true).apply { gravity=Gravity.CENTER }
    private val waitReason=hint(t("等待上一次虚拟屏幕会话结束")).apply { gravity=Gravity.CENTER; show(false) }
    private val retryNow=button(t("立即重连"),true) {
        if (route.session=="share" && a.canInteract && a.hasWindowFocus()) startRetry()
    }.apply { pad(8,10); show(false) }
    private var retryAt=0L
    private var pendingRetry: (() -> Unit)?=null
    private val retryTick=Runnable { refreshRetry() }
    private val dock=SessionDock(a).apply { onCollapsed = { restoreFullscreen() } }
    private val hideSystemBars=Runnable { restoreFullscreen() }

    private fun restoreFullscreen() {
        if (ready && !ended && !miniRequested && !dock.expanded && imeHeight == 0 &&
            a.canInteract && screen.hasWindowFocus()) {
            a.window.insetsController?.hide(WindowInsets.Type.systemBars())
        }
    }

    private val shelf=object : HorizontalScrollView(a) {
        override fun onGenericMotionEvent(event: MotionEvent): Boolean =
            super.onGenericMotionEvent(event) || event.isOverlayPointerAction()
    }
    private var compactIme=false
    private var compactExpanded=false
    private val compactKeys=icon("cmd",t("快捷键"),0xc9202531.toInt(),Color.WHITE,19) {
        compactExpanded=!compactExpanded
        if (!compactExpanded) clearModifiers()
        frame.rootWindowInsets?.let(::insets)
    }.apply {
        isFocusable=false
        setOnGenericMotionListener { _, event -> event.isOverlayPointerAction() }
    }
    private var imeHeight=0
    private val held=mutableMapOf<String,TextView>()
    private val timeout=Runnable { fail(t("连接超时"), retry=true) }
    private var disconnectAt: Long? = null
    private val backgroundEnd = AlarmManager.OnAlarmListener { expireBackground() }
    private val timeoutFallback = Runnable { expireBackground() }

    private fun clearBackgroundLimit() {
        if (disconnectAt == null) return
        disconnectAt = null
        handler.removeCallbacks(timeoutFallback)
        runCatching { a.getSystemService(AlarmManager::class.java).cancel(backgroundEnd) }
    }

    // A wake or a retry may reach the main thread before the alarm. Always
    // check the current deadline, including after a rapid stop/start/stop.
    internal fun expireBackground(): Boolean {
        val limit = disconnectAt ?: return false
        if (SystemClock.elapsedRealtime() < limit) return false
        finishWithNotice(t("已达到后台超时时间，连接已断开。"), retry=true, backgroundTimeout=true)
        return true
    }

    private val diagnostics=object : Runnable {
        override fun run() {
            if (ended || !ready || !a.foreground) return
            command("stats")
            handler.postDelayed(this,1000)
        }
    }

    fun start(testPage: String?) {
        // A new attempt may fail before the first picture or the first sample.
        a.support.clearStats()
        a.root.removeAllViews()
        a.root.setBackgroundColor(Color.BLACK)
        a.root.addView(frame,MATCH,MATCH)
        frame.addView(screen,MATCH,MATCH)
        screen.viewTreeObserver.addOnWindowFocusChangeListener(focusListener)
        loadingCard.add(ImageView(a).apply { setImageResource(R.drawable.hu) },d(54),d(54))
        loadingCard.add(label,gap=12)
        loadingCard.add(hint(profile.title).apply { gravity=Gravity.CENTER; maxLines=2 },gap=6)
        loadingCard.add(waitReason,gap=6)
        loadingCard.add(row().apply {
            add(button(t("取消")) { end() },0,WRAP,1f)
            add(retryNow,0,WRAP,1f,10)
        },gap=19)
        frame.addView(loading, FrameLayout.LayoutParams(minOf(d(342),a.windowManager.currentWindowMetrics.bounds.width()-d(30)),WRAP,Gravity.CENTER))
        frame.addView(dock,FrameLayout.LayoutParams(MATCH,WRAP,Gravity.TOP))
        frame.addView(shelf,FrameLayout.LayoutParams(WRAP,WRAP,Gravity.CENTER_HORIZONTAL or Gravity.BOTTOM))
        frame.addView(compactKeys,FrameLayout.LayoutParams(d(44),d(44),Gravity.TOP or Gravity.START))
        compactKeys.show(false)
        shelf.visibility=View.GONE
        dock.visibility=View.GONE
        if (testPage!=null && BuildConfig.DEBUG) loading.show(false)
        dial(testPage)
    }

    // The viewer owns the attempt budget. One pending action can be consumed
    // by its deadline or the user, never by both. Virtual sessions must wait.
    fun reconnectAfter(ms: Long, action: () -> Unit) {
        if (ended || ready || a.session !== this) return
        pendingRetry=action
        retryAt=SystemClock.elapsedRealtime()+ms
        waitReason.show(route.session!="share")
        retryNow.show(route.session=="share" && ms>=1000L)
        refreshRetry()
    }

    private fun refreshRetry() {
        if (pendingRetry==null) return
        handler.removeCallbacks(retryTick)
        val left=retryAt-SystemClock.elapsedRealtime()
        if (left<=0L) return startRetry()
        val visible=outputVisible && a.canInteract
        if (visible) label.text=t("%d 秒后自动重连").replace("%d",((left+999)/1000).toString())
        // No countdown wakeups while hidden. Resume accounts for deep sleep.
        handler.postDelayed(retryTick,if (visible) (left-1)%1000+1 else left)
    }

    private fun cancelRetry() {
        pendingRetry=null
        handler.removeCallbacks(retryTick)
        retryNow.show(false)
        waitReason.show(false)
    }

    private fun startRetry() {
        val action=pendingRetry ?: return
        cancelRetry()
        if (ended || ready || a.session !== this || expireBackground()) return
        label.text=t("正在重连")
        action()
    }

    private fun timeoutAfter(ms: Long) {
        handler.removeCallbacks(timeout)
        handler.postDelayed(timeout,ms)
    }

    // Native login can itself take most of the dial or consent timeout.
    // RFB then permits up to 60 s of real progress on a large first rectangle.
    // Allow room for virtual display setup, but leave stall detection to Rust.
    fun preparingPicture(virtual: Boolean) {
        if (ended || ready) return
        timeoutAfter(75_000)
        stage=if (virtual) SessionStage.VIRTUAL_DISPLAY else SessionStage.FIRST_PICTURE
        label.text=t(if (virtual) "正在创建虚拟屏" else "已连接，正在接收画面")
    }

    private fun dial(testPage: String?) {
        if (ended || expireBackground()) return
        val target=route
        stage=if (target.ssh) SessionStage.SSH else SessionStage.CONNECT
        val wakeAddress=target.wake.takeUnless { wakeSent }.orEmpty()
        wakeSent=true
        timeoutAfter(if (profile.auth=="account") 55_000 else 135_000)
        a.io.execute {
            var tunnel: Tunnel?=null
            try {
                if (wakeAddress.isNotEmpty()) {
                    if (ended) return@execute
                    runCatching { wake(wakeAddress) }
                    Thread.sleep(1350)
                }
                if (ended) return@execute
                if (target.ssh) tunnel=Tunnel.open(a,target,login)
                if (ended) { tunnel?.close(); return@execute }
                val connection=Relay.start(a,target.host,target.port,target.fallback.ifEmpty { null },
                    target.fallbackPort,tunnel?.port,resolved,allowSshFallback=target.canFallbackToSsh)
                a.runOnUiThread {
                    if (ended || expireBackground()) { connection.close(); tunnel?.close(); return@runOnUiThread }
                    relay=connection
                    ssh=tunnel
                    stage=SessionStage.CONNECT
                    runCatching {
                        viewer=Viewer(a,this,screen,connection,testPage)
                        web?.apply {
                            captureChoices=captures
                            onInputReset={ clearModifiers() }
                            onToolbarConsumed={ clearModifiers() }
                            onCaptureChanged={ captured ->
                                if (captured && !captureTipShown && a.canInteract) {
                                    captureTipShown=true
                                    a.notice(t("按 Esc 释放鼠标"))
                                }
                            }
                            onKeyboardVisibility={ if (!it) clearModifiers() }
                        }
                        if (testPage!=null) handler.removeCallbacks(timeout)
                    }.onFailure {
                        if (BuildConfig.DEBUG) android.util.Log.w("HuViewer","Viewer creation "+it.javaClass.simpleName)
                        fail(t(viewerCreationError))
                    }
                }
            } catch (e: Throwable) {
                tunnel?.close()
                a.runOnUiThread {
                    if (ended) return@runOnUiThread
                    when (e) {
                        is UnknownKey -> {
                            handler.removeCallbacks(timeout)
                            val fingerprint=e.fingerprint
                            panel(t("核对 SSH 主机指纹")) {
                                body.add(text(profile.tunnelHost+"\n\n"+fingerprint).apply { setTextIsSelectable(true); pad(6,12) })
                                actions.add(button(t("取消")) { close(); end() },0,WRAP,1f)
                                done(t("信任并连接")) {
                                    close()
                                    if (runCatching { Tunnel.trust(a,profile,fingerprint) }.isSuccess) dial(testPage)
                                    else fail(t("无法保存设备"))
                                }
                            }.dialog.setOnCancelListener { end() }
                        }
                        is ChangedKey -> fail(t("SSH 主机指纹已更改，连接已阻止"))
                        else -> fail(t(if (target.ssh) "无法建立 SSH 隧道" else "无法建立连接"), retry=!target.ssh)
                    }
                }
            }
        }
    }

    /** Only the currently attached session may obtain a transient credential.
     * Explicitly clear the UTF-8 staging buffer after native consumption. */
    internal fun accountPassword(owner: Viewer): ByteArray {
        check(!ended && viewer === owner && a.session === this)
        return if (profile.auth == "account") login.password.toByteArray() else ByteArray(0)
    }

    fun command(name: String, data: JSONObject = JSONObject()) { viewer?.command(name,data) }

    // Never change a credential's saved destination. A direct route may fall
    // back only if the native connector never established any TCP connection.
    // A previously working SSH route can only reopen another verified tunnel.
    private fun retryTunnel(): Boolean {
        if (authFailed || hostError || ended) return false
        val fallback=route.canFallbackToSsh && !authenticated && relay?.claimSshFallback()==true
        val reopen=route.ssh && canReopenTunnel && ssh?.isConnected==false && a.prefs.flag("reconnect",true)
        if (!fallback && !reopen) return false
        cancelRetry()
        canReopenTunnel=false
        if (reopen) viewer?.rememberView()
        suspendInput()
        authenticated=false
        handler.removeCallbacks(diagnostics)
        a.dialogs.toList().forEach { it.dismiss() }
        viewer?.close()
        viewer=null
        exchange.close()
        exchange=Exchange(a,this)
        val previousRelay=relay
        val previousTunnel=ssh
        relay=null
        ssh=null
        a.io.execute { previousRelay?.close(); previousTunnel?.close() }
        displays=JSONArray()
        selectedDisplay=null
        route=profile.forTunnel()
        label.text=t(if (fallback) "正在通过 SSH 连接" else "正在重连")
        // Rebuilding a failed tunnel bypasses the viewer's reconnect timer.
        // A fresh target can dial immediately. An old virtual desktop must
        // be allowed to retire before another desktop can be requested.
        if (reopen && route.session != "share") {
            reconnectAfter(6000L) { dial(null) }
        } else dial(null)
        return true
    }

    fun event(kind: String,data: JSONObject) {
        if (ended) return
        val value=data.optString("value")
        when (kind) {
            "loaded" -> label.text=t("正在连接")
            "status" -> when(data.optString("event")) {
                "authenticating" -> { stage=SessionStage.LOGIN; label.text=t("正在验证账户") }
                "signin" -> if (profile.auth=="account" && !authFailed) {
                    stage=SessionStage.LOGIN
                    label.text=t("正在验证账户")
                    command("login",JSONObject().put("user",profile.user).put("password",login.password))
                }
                "login-confirmed" -> {
                    authenticated=true
                    if (!saved && (profile.remember || a.vault.contains(profile.id))) {
                        saved=runCatching { a.vault.save(profile,login) }
                            .onFailure { a.notice(t("无法保存设备")) }.isSuccess
                    }
                }
                "virtual-display-requested" -> { stage=SessionStage.VIRTUAL_DISPLAY; label.text=t("正在创建虚拟屏") }
                "waiting-picture" -> { stage=SessionStage.FIRST_PICTURE; label.text=t("已连接，正在接收画面") }
                "mirraWin:ready" -> connected()
                "mirraWin:ended" -> suspendInput()
                "virtual-display-ended" -> end()
            }
            "authError" -> { authFailed=true; stage=SessionStage.LOGIN }
            "hostError" -> { hostError=true; stage=SessionStage.IDENTITY }
            "state" -> when (value) {
                "connecting" -> label.text=t("正在连接")
                "reconnecting","disconnected" -> {
                    val source=viewer
                    if (value=="reconnecting") {
                        stage=SessionStage.RECONNECT
                        suspendInput()
                        displays=JSONArray()
                        selectedDisplay=null
                        label.text=t("正在重连")
                        timeoutAfter(65_000)
                    } else wifi?.pause()
                    handler.post {
                        if (ended || source!==viewer || retryTunnel()) return@post
                        if (value=="disconnected") fail(t(when {
                            hostError -> "设备身份校验失败，请核对地址和密钥"
                            authFailed -> "登录失败，请检查账户、密码或共享权限"
                            else -> "连接已断开，请检查网络和屏幕共享设置"
                        }), retry=true)
                    }
                }
            }
            "consent" -> if (value=="waiting") {
                stage=SessionStage.APPROVAL
                label.text=t("等待 Mac 允许")
            }
            "trackpad" -> web?.nativeMagnifyAvailable=data.optBoolean("magnify")
            "keyboard" -> if (ready && !observing) web?.setKeyboard(data.optBoolean("show"),true)
            "displays" -> {
                displays=data.optJSONArray("items") ?: JSONArray()
                selectedDisplay=if (data.has("selectedId")) data.getLong("selectedId") else null
            }
            "stats" -> if (ready) {
                stats=a.support.saveStats(data)
                syncWifi()
                showStats?.text=statsText()
            }
            "scriptError" -> if (!ready && !ended) label.text=t("正在检查查看器")
            else -> exchange.message(kind,data)
        }
    }

    private fun suspendInput() {
        // Repeated failures before a new picture belong to the same wait.
        if (ready) waitingSince=SystemClock.elapsedRealtime()
        ready=false
        wifi?.pause()
        updatePip()
        web?.remoteInput=false
        dock.collapse(false)
        dock.show(false)
        shelf.show(false)
        compactKeys.show(false)
        compactIme=false
        compactExpanded=false
        loading.show(true)
    }

    private fun connected() {
        if (ready || ended) return
        val wait=SystemClock.elapsedRealtime()-waitingSince
        if (firstPictureMs==null) firstPictureMs=wait else recoveredMs=wait
        stats=null
        a.support.clearStats()
        showStats?.text=statsText()
        canReopenTunnel=route.ssh
        handler.removeCallbacks(timeout)
        cancelRetry()
        ready=true
        stage=SessionStage.STREAMING
        updatePip()
        if (miniRequested) command("mini",JSONObject().put("active",true))
        loading.show(false)
        web?.inputForeground=a.canInteract
        viewer?.updateInput()
        web?.requestFocus()
        exchange.start()
        buildDock()
        buildShelf()
        frame.requestApplyInsets()
        audio.sync()
        handler.removeCallbacks(diagnostics)
        if (a.foreground) handler.post(diagnostics)
        runCatching { SessionService.start(a,this) }.onFailure { a.notice(t("后台连接不可用")) }
        if (a.foreground && !BuildConfig.DEBUG) a.notifyPermission()
    }

    private fun buildDock() {
        val row=dock.tools
        row.removeAllViews()
        dock.describe(t("会话工具"),if (observing) t("仅观看") else null)
        dock.show(ready && !miniRequested && !a.isInPictureInPictureMode && !compactIme)
        fun tool(name:String,title:String,tint:Int=Color.WHITE,action:()->Unit): View {
            val b=icon(name,t(title),0,tint,19,action).apply { isFocusable=false }
            row.add(b,d(41),d(39),1f)
            return b
        }
        val fold=tool("next","收起工具栏") { dock.collapse() }
        fold.rotation=-90f
        dock.dragHandle(fold)
        if (!observing) {
            tool("keyboard","软键盘") { dock.collapse(); web?.toggleKeyboard() }
            tool("cmd","快捷键") { shortcuts() }
            if (a.resources.configuration.screenWidthDp>=490) {
                tool("mouse","锁定鼠标") { web?.toggleCapture() }
                tool("clip","剪贴板") { exchange.clipboard() }
                tool("file","文件传输") { exchange.files() }
            }
        }
        val picture=viewer?.pictureControls()
        if (picture!=null && !picture.hasAudio) {
            tool("refresh","刷新画面") { refreshPicture(picture) }
        } else {
            tool(if (audio.muted) "mute" else "audio",if (audio.muted) "恢复声音" else "静音") { mute() }
        }
        tool("more","更多") { menu() }
        tool("power","断开连接",color("FF958D")) { end() }
    }

    fun showTools() {
        if (ready && !ended && !miniRequested && !compactIme) dock.expand()
    }

    private fun buildShelf() {
        shelf.removeAllViews()
        held.clear()
        val line=row().apply { pad(5,3); background=shaped(0xe5262a33.toInt(),d(21)) }
        for ((label,value) in listOf("Esc" to "Esc","⌃" to "Ctrl","⌥" to "Opt","⇧" to "Shift","⌘" to "Cmd",
            "⇥" to "Tab","←" to "Left","↓" to "Down","↑" to "Up","→" to "Right","⌫" to "Backspace","⌨" to "Keyboard")) {
            val key=text(label,17,Color.WHITE,true).apply {
                gravity=Gravity.CENTER; background=target(0x18ffffff,12)
                contentDescription=value
                setOnClickListener {
                    when (value) {
                        "Cmd","Opt","Shift","Ctrl" -> {
                            val on=value !in held
                            web?.modifier(value,on)
                            if (on) held[value]=this else held.remove(value)
                            background=target(if (on) blue else 0x18ffffff,12)
                        }
                        "Keyboard" -> web?.setKeyboard(false)
                        else -> { web?.shortcut(value); clearModifiers() }
                    }
                }
                isFocusable=false
            }
            line.add(key,d(46),d(40),gap=4)
        }
        shelf.addView(line)
        shelf.isHorizontalScrollBarEnabled=false
    }

    private fun clearModifiers() {
        val keys=held.toMap()
        held.clear()
        for ((label,key) in keys) {
            web?.modifier(label,false)
            key.background=target(0x18ffffff,12)
        }
    }

    fun insets(ins: WindowInsets) {
        val bar=ins.getInsets(WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout())
        imeHeight=ins.getInsets(WindowInsets.Type.ime()).bottom
        // The system can reveal both bars during a Back gesture. Let users finish
        // interacting with them, then return to edge-to-edge desktop content.
        handler.removeCallbacks(hideSystemBars)
        if (ready && imeHeight == 0 && !miniRequested &&
            (ins.isVisible(WindowInsets.Type.statusBars()) || ins.isVisible(WindowInsets.Type.navigationBars()))) {
            handler.postDelayed(hideSystemBars,2500)
        }
        val show=imeHeight>0 && ready && !observing && !a.isInPictureInPictureMode
        // Landscape keyboards can leave less than 100dp of desktop. Keep its center
        // clear until the user asks for the modifier row.
        compactIme=show && a.windowManager.currentWindowMetrics.bounds.height()-imeHeight-bar.top<d(190)
        if (!compactIme) compactExpanded=false
        val rowVisible=show && (!compactIme || compactExpanded)
        val showDock = ready && !miniRequested && !a.isInPictureInPictureMode && !compactIme
        if (!showDock && dock.expanded) dock.collapse(false)
        dock.show(showDock)
        compactKeys.show(compactIme)
        compactKeys.isSelected=compactExpanded
        val keyLayout=compactKeys.layoutParams as FrameLayout.LayoutParams
        val rtl=frame.layoutDirection==View.LAYOUT_DIRECTION_RTL
        val start=if (rtl) bar.right else bar.left
        if (keyLayout.marginStart!=start+d(6) || keyLayout.topMargin!=bar.top+d(6)) {
            keyLayout.marginStart=start+d(6)
            keyLayout.topMargin=bar.top+d(6)
            compactKeys.layoutParams=keyLayout
        }
        shelf.show(rowVisible)
        val margin=(shelf.layoutParams as FrameLayout.LayoutParams)
        val side=maxOf(start+if (compactIme) d(56) else 0,maxOf(bar.left,bar.right))
        if (margin.bottomMargin!=imeHeight || margin.leftMargin!=side || margin.rightMargin!=side) {
            margin.setMargins(side,0,side,imeHeight)
            shelf.layoutParams=margin
        }
        // Transient system bars overlay the content without changing bar.top.
        dock.avoidStatusBar(ins.getInsetsIgnoringVisibility(WindowInsets.Type.statusBars()).top - bar.top)
        val layout=dock.layoutParams as FrameLayout.LayoutParams
        if (bar.top!=layout.topMargin || bar.left!=layout.leftMargin || bar.right!=layout.rightMargin) {
            layout.setMargins(bar.left,bar.top,bar.right,0)
            dock.layoutParams=layout
        }
        web?.setKeyboardInset(when { rowVisible -> imeHeight+d(48); show -> imeHeight; else -> 0 })
    }

    fun afterFocus(action: () -> Unit) {
        var tries=0
        fun next() {
            if (ended || !ready) return
            if (a.canInteract && a.hasWindowFocus()) {
                web?.requestFocus()
                action()
            } else if (++tries<40) handler.postDelayed({ next() },25)
        }
        handler.postDelayed({ next() },35)
    }

    // A temporary pause belongs to this account session only. It can never
    // promote a saved view-only profile or a guest's consent grant.
    internal fun observe(enabled:Boolean):Boolean {
        if (ended || !ready || profile.observe || profile.auth!="account" || exchange.transferring) return false
        if (observing==enabled) return true
        if (enabled) web?.remoteInput=false
        observing=enabled
        exchange.controlChanged()
        command("observe",JSONObject().put("enabled",enabled))
        if (!enabled) viewer?.updateInput()
        dock.collapse(false)
        buildDock()
        frame.requestApplyInsets()
        return true
    }

    fun menu() {
        if (!ready) return
        panel(t("会话工具")) {
            if (!profile.observe && profile.auth=="account" && !exchange.transferring) {
                body.add(switch("仅观看",observing) { value ->
                    close()
                    observe(value)
                })
            }
            if (!observing) {
                option("cmd",t("快捷键")) { shortcuts() }
                val settings = Settings(a)
                option("keyboard",t("修饰键映射"),settings.modifierSummary()) { settings.modifierPicker() }
                option("trackpad",t("双指捏合"),settings.zoomSummary()) { settings.zoomPicker() }
                option("keyboard",t("软键盘")) { afterFocus { web?.toggleKeyboard() } }
                option("mouse",t("锁定鼠标"),t("按 Esc 释放鼠标")) { afterFocus { web?.toggleCapture() } }
                if (web?.systemShortcutsSuspended==true) option("keyboard",t("接管系统快捷键")) {
                    afterFocus { web?.resumeSystemShortcuts() }
                }
                option("clip",t("剪贴板")) { exchange.clipboard() }
                option("file",t("文件传输")) { exchange.files() }
                body.add(switch("触控板",a.prefs.inputs().trackpad) {
                    a.prefs.set("trackpad",it)
                    web?.inputOptions=a.prefs.inputs()
                })
            }
            if (displays.length()>1) option("mac",t("切换显示器")) { displays() }
            viewer?.windowControl()?.let { change ->
                body.add(switch("暂停自动调整分辨率",displayState.heldDisplay!=0L) { hold ->
                    close()
                    if (!change(hold)) a.notice(t("画面正在切换，请稍后重试。"))
                })
                body.add(hint(t("仅本次会话有效。开启后，旋转或分屏只缩放本地画面。")).apply { pad(10,2) })
            }
            qualityControl?.let { control ->
                option("mac",t("标准画质"),t(control.active.label)) {
                    qualityPicker(standardQuality,live=true) { choice ->
                        if (ready && control.select(choice)) standardQuality=choice
                        else a.notice(t("此连接暂时无法切换画质。"))
                    }
                }
            }
            val picture=viewer?.pictureControls()
            if (picture!=null) {
                if (observing || picture.zoomed) {
                    option("mac",t(if (picture.zoomed) "显示完整桌面" else "放大画面 2 倍"),
                        if (observing) t("双指缩放，放大后可用单指拖动画面。不会控制 Mac。") else "") {
                        if (!picture.toggleZoom()) a.notice(t("画面正在切换，请稍后重试。"))
                    }
                }
                option("refresh",t("刷新画面")) { refreshPicture(picture) }
            }
            option(if (audio.muted) "mute" else "audio",t(if(audio.muted) "恢复声音" else "静音"),
                if (picture?.hasAudio==false) t("仅高性能模式可播放 Mac 声音。") else "") { mute() }
            option("pip",t("画中画")) { afterFocus { pip() } }
            option("chart",t("会话诊断")) { diagnostics() }
            option("power",t("断开连接"),danger=true) { end() }
        }
    }

    private fun refreshPicture(picture: PictureControls) {
        val now=SystemClock.elapsedRealtime()
        if (now<nextRefreshMs) return
        if (picture.refresh()) nextRefreshMs=now+500
        else if (ready && !ended) a.notice(t("画面正在切换，请稍后重试。"))
    }

    fun audioInterrupted(source: Viewer, failed: Boolean = false) {
        if (ended || viewer !== source || audio.muted) return
        mute()
        if (failed && outputVisible) a.notice(t("声音中断，已静音。点“恢复声音”重试。"))
    }

    private fun mute() {
        audio.muted=!audio.muted
        buildDock()
    }

    private fun shortcuts() {
        val options=Settings(a)
        panel(t("快捷键")) {
            val list=a.prefs.shortcuts()
            for (pair in list.chunked(2)) {
                val line=row()
                for (shortcut in pair) {
                    line.add(button(options.chord(shortcut)) { close(); afterFocus { web?.shortcut(shortcut) } },
                        0,WRAP,1f,if (line.childCount>0) 8 else 0)
                }
                body.add(line,gap=7)
            }
            if (authenticated && profile.auth=="account") option("lock",t("解锁 Mac")) {
                val owner=viewer
                fun unavailable() = a.notice(t("无法确认当前输入目标，请重新验证。"))
                val send=owner?.confirmTyping()
                if (send==null) return@option unavailable()
                ask(t("解锁 Mac"),t("请确认焦点在 Mac 密码框。验证后将输入登录密码。"),t("验证")) {
                    a.verify(t("解锁 Mac")) {
                        afterFocus {
                            if (a.session===this@RemoteSession && ready && !observing &&
                                (viewer!==owner || !send(login.password))) unavailable()
                        }
                    }
                }
            }
            option("edit",t("编辑快捷键菜单")) { options.shortcuts() }
        }
    }

    private fun displays() {
        val owner=viewer
        val offered=displays
        fun select(index: Int) {
            if (!ready || viewer !== owner) return
            val item=offered.optJSONObject(maxOf(0,index)) ?: return
            val request=JSONObject().put("index",index)
            if (item.has("epoch")) request.put("epoch",item.getInt("epoch"))
            if (index >= 0 && item.has("id")) request.put("id",item.getLong("id"))
            command("display",request)
        }
        panel(t("切换显示器")) {
            fun screen(index: Int, label: String, selected: Boolean, detail: String = "") {
                choice("mac",label,selected,detail) { select(index) }
            }
            screen(-1,t("全部显示器"),selectedDisplay == -1L)
            for (i in 0 until offered.length()) {
                val v=offered.getJSONObject(i)
                val detail = if (v.optBoolean("main")) t("主显示器") else when (v.optString("side")) {
                    "left" -> t("主显示器左侧")
                    "right" -> t("主显示器右侧")
                    "above" -> t("主显示器上方")
                    "below" -> t("主显示器下方")
                    else -> ""
                }
                screen(i,"${i+1}   ·   ${v.optInt("w")} × ${v.optInt("h")}",
                    selectedDisplay == v.optLong("id",-2L), detail)
            }
        }
    }

    private fun statsText() = listOfNotNull(
        profile.title, if (route.ssh) t("使用 SSH 隧道") else t("直连"),
        firstPictureMs?.let { t("首次画面") + "   $it ms" },
        recoveredMs?.let { t("最近一次恢复") + "   $it ms" },
        stats?.describe(::t) ?: t("等待会话统计")
    ).filter { it.isNotEmpty() }.joinToString("\n\n")

    private fun diagnostics() {
        command("stats")
        val panel=panel(t("会话诊断")) {
            showStats=text(statsText()).apply { pad(10,8) }
            body.add(showStats!!)
            done(t("诊断与反馈")) { close(); a.support.feedback() }
        }
        panel.dialog.setOnDismissListener { a.dialogs.remove(panel.dialog); showStats=null }
    }

    private fun pipParams(): PictureInPictureParams {
        val aspect=(frame.width.toFloat()/maxOf(frame.height,1)).coerceIn(.43f,2.38f)
        val visible=android.graphics.Rect()
        val params=PictureInPictureParams.Builder().setAspectRatio(Rational((aspect*1000).toInt(),1000))
        if (frame.getGlobalVisibleRect(visible) && !visible.isEmpty) params.setSourceRectHint(visible)
        if (Build.VERSION.SDK_INT >= 31) params.setAutoEnterEnabled(ready && a.canAutoPip)
        return params.build()
    }
    fun updatePip() {
        if (Build.VERSION.SDK_INT>=31 && a.packageManager.hasSystemFeature(PackageManager.FEATURE_PICTURE_IN_PICTURE))
            runCatching { a.setPictureInPictureParams(pipParams()) }
    }
    fun pip() {
        if (!ready || miniRequested || a.isInPictureInPictureMode) return
        if (!a.packageManager.hasSystemFeature(PackageManager.FEATURE_PICTURE_IN_PICTURE)) {
            a.notice(t("系统不支持此操作"))
            return
        }
        mini(true)
        if (!runCatching { a.enterPictureInPictureMode(pipParams()) }.getOrDefault(false)) mini(false)
    }
    fun mini(active: Boolean) {
        miniRequested=active
        syncWifi()
        command("mini",JSONObject().put("active",active))
        dock.collapse(false)
        dock.show(!active && ready && !compactIme)
        if (active) {
            exchange.onFocusLost()
            web?.inputForeground=false
            shelf.show(false)
            compactKeys.show(false)
            compactExpanded=false
        } else {
            web?.inputForeground=a.canInteract
            frame.requestApplyInsets()
        }
    }

    fun configuration() {
        if (ready) { dock.collapse(false); buildDock(); frame.requestApplyInsets(); frame.post { if (!ended) updatePip() } }
    }

    fun showOutput() {
        if (ended || outputVisible || expireBackground()) return
        clearBackgroundLimit()
        outputVisible=true
        viewer?.visibility(true)
        audio.resume(ready)
    }

    fun resume() {
        showOutput() // Also handles a successful unlock after onStart.
        if (ended) return
        // Android can abort entry after accepting the PiP request. A resumed
        // full-size activity must release the miniature layout/input hold.
        if (miniRequested != a.isInPictureInPictureMode) mini(a.isInPictureInPictureMode)
        refreshRetry()
        syncWifi()
        web?.inputForeground=a.canInteract
        if (ready) {
            handler.removeCallbacks(diagnostics)
            handler.post(diagnostics)
            web?.requestFocus()
            exchange.onFocus()
        }
    }

    fun pause() {
        handler.removeCallbacks(diagnostics)
        exchange.onFocusLost()
        dock.collapse(false)
        wifi?.pause()
        web?.inputForeground=false
    }

    fun background() {
        if (ended || !outputVisible) return
        wifi?.pause()
        // onStop ends visibility even if the last reported mode was PiP.
        outputVisible=false
        viewer?.visibility(false)
        val minutes=a.prefs.value("timeout","10").toIntOrNull() ?: 10
        if (minutes<0) { end(); return }
        if (minutes>0) {
            // Handler time excludes deep sleep. Count it without waking the tablet.
            val delay = minutes*60_000L
            val limit = SystemClock.elapsedRealtime()+delay
            disconnectAt = limit
            runCatching {
                a.getSystemService(AlarmManager::class.java).setExact(
                    AlarmManager.ELAPSED_REALTIME,limit,"Hu background timeout",backgroundEnd,handler)
            }.onFailure { handler.postDelayed(timeoutFallback,delay) }
        }
        audio.background(a.prefs.flag("backgroundAudio",true))
    }

    fun back() {
        if (!ready) end()
        else if (imeHeight>0) web?.setKeyboard(false)
        else if (dock.expanded) end()
        else showTools()
    }

    fun fail(message: String, retry: Boolean = false, at: SessionStage = stage) {
        stage=at
        finishWithNotice(message, retry, backgroundTimeout=false)
    }

    private fun finishWithNotice(message: String, retry: Boolean, backgroundTimeout: Boolean) {
        if (ended) return
        a.support.recordFailure(if (backgroundTimeout) SessionStage.BACKGROUND_TIMEOUT else stage,firstPictureMs)
        val mayRetry = retry && saved && profile.auth=="account" && profile.remember && !authFailed && !hostError
        if (mayRetry) viewer?.rememberView()
        end()
        if (a.isFinishing || a.isDestroyed) return
        val choices = if (mayRetry) {
            captures.lostControl()
            RetryChoices(observing,audio.muted,standardQuality,captures,displayState)
        } else null
        a.sessionEnded(SessionNotice(profile, message, choices, backgroundTimeout))
    }

    fun end(returnHome: Boolean = true) {
        if (ended) return
        ended=true
        dock.collapse(false)
        wifi?.close()
        ready=false
        updatePip()
        clearBackgroundLimit()
        cancelRetry()
        handler.removeCallbacksAndMessages(null)
        screen.viewTreeObserver.takeIf { it.isAlive }?.removeOnWindowFocusChangeListener(focusListener)
        a.dialogs.toList().forEach { it.dismiss() }
        web?.releaseInput()
        command("disconnect")
        viewer?.close()
        exchange.close()
        viewer=null
        login.erase()
        SessionService.finish(a,this)
        a.io.execute { relay?.close(); ssh?.close() }
        a.session=null
        if (returnHome) {
            a.home("home")
            if (a.isInPictureInPictureMode) a.finish()
        }
    }
}
