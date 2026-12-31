package top.qyvega.hu

import android.graphics.Color
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.View
import android.widget.FrameLayout
import org.json.JSONArray
import org.json.JSONObject
import top.qyvega.hu.input.InputTarget
import top.qyvega.hu.input.ReadOnlyTouch
import top.qyvega.hu.input.RemoteInputView
import top.qyvega.hu.media.DesktopSurface
import top.qyvega.hu.media.NativePlayback
import top.qyvega.hu.media.NativeVideo
import java.io.Closeable
import java.util.concurrent.Semaphore

internal const val supportsStandardFallback = true
internal const val supportsStandardQuality = true
internal const val supportsMediaRecovery = true
/** Use the connection's own bounds and Retina rounding for fixed sizes. */
internal fun requestedPixels(fixed: String): String? {
    val size = runCatching { SessionNative.displaySize(fixed, 1, 1, 1.0, 1, 1, 0, 0) }.getOrNull()
        ?.takeIf { it > 0L } ?: return null
    val scale = size.toInt() and 255
    val width = (size ushr 24).toInt() * scale
    val height = ((size ushr 8).toInt() and 65535) * scale
    return "$width × $height px"
}

internal const val viewerCreationError = "无法载入查看器"
internal fun viewerDiagnostics(@Suppress("UNUSED_PARAMETER") out: JSONObject) = Unit

/** A plain Android input overlay, a native presentation plane and a single
 * cancellable Rust session. No local web origin or viewer resource loading. */
internal class Viewer(
    private val a: MainActivity,
    private val s: RemoteSession,
    private val parent: FrameLayout,
    private val connection: Relay,
    testPage: String?,
) : Closeable, InputTarget {
    val web = RemoteInputView(a)
    private val display = FrameLayout(a)
    private val handle = connection.handle
    private val ui = Handler(Looper.getMainLooper())
    private val profile = s.route
    private val geometry = web.pipe.geometry
    @Volatile private var closed = false
    @Volatile private var epoch = 0
    @Volatile private var surface: DesktopSurface? = null
    @Volatile private var playback: NativePlayback? = null
    private var nextMode = profile.session
    private var requested = 0L
    private val followWindow = profile.session != "share" && profile.resolution.startsWith("window", true)
    private val window = WindowFollow().apply { visible = s.outputVisible }
    private val following get() = followWindow && s.displayState.heldDisplay == 0L
    private var originalCursor = true
    private var resizing = false
    private var adaptiveLevel = 0
    private var videoHidden = false
    private val resize = Runnable {
        if (!current || !s.ready || !following || window.held || resizing || videoHidden || a.isInPictureInPictureMode ||
            web.rootWindowInsets?.isVisible(android.view.WindowInsets.Type.ime()) == true) return@Runnable
        // An incoming standard raster also retires the old pointer geometry.
        // Wait for button-up before requesting either kind of virtual resize.
        if (web.pipe.dragging) {
            scheduleResize()
            return@Runnable
        }
        val hp = nextMode == "highperf"
        if (hp && !readRequestedDisplay()) return@Runnable
        val next = window.next(requested) { previous ->
            displaySize(previous = if (hp) previous else 0L)
        }
        if (next <= 0L) return@Runnable
        // A successful enqueue says nothing about the writer's state. Verify
        // its accepted mode again after a drag, re-offer or unchanged raster.
        val queued = SessionNative.resize(handle, epoch, (next ushr 24).toInt(),
            (next ushr 8).toInt() and 65535, next.toInt() and 255)
        if (hp) scheduleResize() else if (queued) requested = next
    }
    private var exchange: NativeExchange? = null
    private var displays = JSONArray()
    private var readyAt = 0L
    private val reconnect = ReconnectPolicy(profile.session != "share")
    private var lastUpdates = 0L
    private var sampled = 0L
    private var desktopWidth = 0
    private var desktopHeight = 0
    private var hiddenCursor = false
    private val keyboard = Runnable {
        if (current && web.acceptsInput && !web.pipe.dragging) web.setKeyboard(web.remoteCursor.text, true)
    }
    private val current get() = !closed && a.session === s
    private fun status(name: String) = s.event("status", JSONObject().put("event", name))
    private fun state(value: String) = s.event("state", JSONObject().put("value", value))

    init {
        require(testPage == null)
        display.setBackgroundColor(Color.BLACK)
        web.importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS
        web.isSaveEnabled = false
        web.inputOptions = a.prefs.inputs()
        web.inputForeground = a.canInteract
        web.onRemoteMenu = { s.showTools() }
        web.onCopy = s.exchange::beginNativeCopy
        web.setOnFocusChangeListener { _, focused -> if (focused) s.exchange.viewerReady() }
        web.setOnDragListener { _, event -> s.exchange.drag(event) }
        web.setOnTouchListener(ReadOnlyTouch(geometry) {
            if (current && s.ready && s.observing && !web.remoteInput && !videoHidden && !resizing &&
                a.canInteract && web.hasWindowFocus()) epoch else 0
        })
        web.pipe.target = this
        geometry.restore(s.displayState.crop)
        geometry.present = {
            surface?.place(it)
            playback?.place(it)
            cursorMoved()
        }
        web.addOnLayoutChangeListener { _, l,t,r,b, ol,ot,or,ob ->
            if (r-l != or-ol || b-t != ob-ot) {
                web.pipe.resized()
                scheduleResize()
            }
            geometry.viewport(r-l,b-t,a.resources.displayMetrics.density)
        }
        var imeVisible = false
        display.setOnApplyWindowInsetsListener { _, insets ->
            val shown = insets.isVisible(android.view.WindowInsets.Type.ime())
            if (imeVisible && !shown) scheduleResize()
            imeVisible = shown
            insets
        }
        parent.addView(display,MATCH,MATCH)
        parent.addView(web,MATCH,MATCH)
        web.post { if (current) begin() }
    }

    private fun displaySize(level: Int = adaptiveLevel, previous: Long = 0L): Long {
        val screen = a.windowManager.maximumWindowMetrics.bounds
        return runCatching { SessionNative.displaySize(profile.resolution, web.width, web.height,
            a.resources.displayMetrics.density.toDouble(), screen.width(), screen.height(), level, previous) }.getOrDefault(0)
    }

    private fun readRequestedDisplay(): Boolean {
        val actual = SessionNative.hpRequestedDisplay(handle, epoch)
        if (actual <= 0L) return false
        requested = actual
        return true
    }

    private fun adapt(generation: Long): Int {
        if (!current || !s.ready || !following || !a.foreground || !window.canAdapt || resizing || videoHidden ||
            web.pipe.dragging || a.isInPictureInPictureMode ||
            !profile.resolution.equals("window@auto", ignoreCase = true) ||
            web.rootWindowInsets?.isVisible(android.view.WindowInsets.Type.ime()) == true) return adaptiveLevel
        val original = displaySize(0)
        if (original > 0) {
            val level = SessionNative.adaptiveLevel(handle, epoch, generation, original)
            if (level in 0..2 && level != adaptiveLevel) {
                adaptiveLevel = level
                scheduleResize()
            }
        }
        return adaptiveLevel
    }

    private fun scheduleResize() {
        if (following) {
            ui.removeCallbacks(resize)
            if (!window.held) ui.postDelayed(resize, 250)
        }
    }

    fun visibility(visible: Boolean) {
        window.visible = visible
        if (!visible) ui.removeCallbacks(resize)
        if (s.ready) surface?.visibility(visible)
        playback?.let {
            it.visibility(visible)
            SessionNative.videoVisible(handle, epoch, visible)
        }
        if (visible) scheduleResize()
    }

    fun mediaSnapshot() = (playback?.stats() ?: JSONObject().put("stage","connecting")).apply {
        if (BuildConfig.DEBUG) put("geometryPending",resizing)
    }

    private fun begin() {
        if (!current || s.expireBackground()) return
        if (web.width <= 0 || web.height <= 0) {
            ui.postDelayed({ begin() }, 16)
            return
        }
        val attempt = ++epoch
        val mode = nextMode
        adaptiveLevel = 0
        val options = JSONObject().put("user", profile.user).put("auth", profile.auth)
            .put("mode", mode).put("codec", profile.codec)
            .put("reduced", s.standardQuality == StandardQuality.REDUCED)
            .put("standardQuality", s.standardQuality.code)
            .put("readOnly", profile.observe).put("observing", s.observing)
        // The Rust route carries changes across its own automatic redials.
        // Seed only the first attempt of a replacement route.
        if (attempt == 1 && mode == "share" && profile.auth == "account") {
            options.put("monitorChoice", s.displayState.monitor)
        }
        if (profile.session != "share") {
            val size = when {
                followWindow && s.displayState.heldDisplay > 0L -> s.displayState.heldDisplay
                requested > 0 && (!window.canAdapt || a.isInPictureInPictureMode) -> requested
                else -> displaySize()
            }
            requested = size
            if (size <= 0L) return state("disconnected")
            options.put("virtualSize", JSONArray().put((size ushr 24).toInt())
                .put((size ushr 8).toInt() and 65535).put(size.toInt() and 255))
        }
        if (mode == "highperf") {
            options.put("allowStandardFallback", profile.canFallbackToStandard)
            videoHidden = true
            playback = NativePlayback(a, display, handle, attempt, ::adapt, { w, h, local ->
                if (current && attempt == epoch) {
                    originalCursor = local
                    videoHidden = false
                    rendered(w, h)
                    updateInput()
                    scheduleResize()
                }
            }, {
                if (current && attempt == epoch) {
                    videoHidden = true
                    exchange?.hidden()
                    updateInput()
                }
            }, { if (current && attempt == epoch) s.audioInterrupted(this) },
                recoverSlowVideo = a.prefs.flag("recoverSlowVideo", true),
                recoverSlowAudio = a.prefs.flag("recoverSlowAudio", true)).also {
                // First presentation precedes connected(). Inherit mute even across a redial gap.
                it.mute(s.playbackMuted)
                it.visibility(window.visible)
            }
        }
        val credentials = s.accountPassword(this)
        val events = Listener(attempt, if (mode == "highperf") HpAttempt(profile.codec == "hevc", profile.canFallbackToStandard) else null)
        if (attempt == 1) state("connecting")
        a.io.execute {
            val result = try {
                SessionNative.run(handle, attempt, NativeVideo.settings(options), credentials, events)
            } catch (_: Exception) {
                5
            } finally {
                credentials.fill(0)
            }
            ui.post { if (current && epoch == attempt) stopped(result, events.hp?.end) }
        }
    }

    private inner class Listener(private val generation: Int, val hp: HpAttempt?) : NativeEvents {
        // Keep clipboard/cursor callbacks bounded even if Android stops drawing.
        private val capacity = Semaphore(24)
        override fun media(generation: Long, kind: Int, first: Int, second: Int, third: Int, words: IntArray?) {
            val output = playback
            if (!closed && this.generation == epoch) output?.command(generation, kind, first, second, third, words)
        }
        override fun frame() {
            if (closed || generation != epoch) return
            // requestRender is thread-safe and the mailbox already coalesces.
            surface?.requestRender() ?: ui.post {
                if (current && generation == epoch) {
                    if (surface == null) {
                        // A stale mailbox notification must never authorize an
                        // HP-to-RFB switch after the UI queue was suspended.
                        if (!SessionNative.isDesktop(handle, generation)) return@post
                        if (playback != null && !useStandard()) return@post
                        playback?.close()
                        playback = null
                        videoHidden = false
                        originalCursor = true
                        desktop()
                    }
                    surface?.requestRender()
                }
            }
        }
        override fun event(kind: Int, number: Long, text: String?, bytes: ByteArray?) {
            if (closed || generation != epoch) return
            if (kind == 16 && number == 3L) hp?.streaming(SystemClock.elapsedRealtime())
            if (kind == 18) {
                hp?.disconnected(number, SystemClock.elapsedRealtime())
                return
            }
            capacity.acquire()
            if (!ui.post {
                try {
                    if (current && generation == epoch) handleEvent(kind, number, text, bytes)
                } finally { capacity.release() }
            }) capacity.release()
        }
    }

    private fun desktop() {
        val attempt = epoch
        surface = DesktopSurface(a, handle, attempt,
            { w, h -> if (current && attempt == epoch) rendered(w, h) },
            { if (current && attempt == epoch) s.fail(a.t("查看器已停止")) },
            direct = a.prefs.flag("nativeRaw", true))
            .also { display.addView(it, MATCH, MATCH) }
    }

    private fun handleEvent(kind: Int, number: Long, text: String?, bytes: ByteArray?) {
        when (kind) {
            1 -> {
                web.nativeMagnifyAvailable = number and 2L != 0L
                if (profile.auth == "account") status("login-confirmed")
                s.preparingPicture(profile.session != "share")
                exchange = NativeExchange(a, s, handle, epoch)
                if (playback == null) desktop()
                else if (!window.visible) SessionNative.videoVisible(handle, epoch, false)
            }
            2 -> exchange?.reply(text)
            3 -> exchange?.changed()
            4 -> exchange?.reply(null)
            5 -> {
                val w = (number ushr 48).toInt()
                val h = (number ushr 32).toInt() and 65535
                hiddenCursor = w == 0 || h == 0
                if (!hiddenCursor && bytes != null)
                    web.remoteCursor.custom(w, h, (number ushr 16).toInt() and 65535, number.toInt() and 65535, bytes)
                syncCursor()
            }
            6 -> {
                hiddenCursor = false
                web.remoteCursor.system(number.toInt())
                syncCursor()
            }
            7 -> web.performHapticFeedback(android.view.HapticFeedbackConstants.CLOCK_TICK)
            8 -> {
                displays = JSONArray(text ?: "[]")
                s.event("displays", JSONObject().put("items", displays).put("selectedId", number))
            }
            9, 12 -> exchange?.incoming(kind == 9, number, text.orEmpty(), bytes)
            10 -> exchange?.progress(number, bytes)
            11 -> exchange?.uploaded(number)
            13 -> exchange?.transferError(number)
            14 -> exchange?.reply(null, true)
            17 -> exchange?.ambiguous()
            19 -> if (profile.auth == "account") status("authenticating")
                else s.event("consent", JSONObject().put("value", "waiting"))
            16 -> {
                playback?.state(number.toInt())
                if (number == 2L && !s.ready) status("waiting-picture")
            }
            15 -> {
                resizing = number and 1L != 0L
                if (resizing) {
                    adaptiveLevel = (number ushr 8).toInt()
                    readRequestedDisplay()
                }
                web.pipe.resizing(resizing)
                updateInput()
                if (!resizing) scheduleResize()
            }
        }
    }

    private fun rendered(width: Int, height: Int) {
        desktopWidth = width
        desktopHeight = height
        web.pipe.resized()
        geometry.raster(width, height)
        cursorMoved()
        if (readyAt == 0L) {
            readyAt = SystemClock.elapsedRealtime()
            sampled = readyAt
            lastUpdates = SessionNative.updates(handle, epoch)
            status("mirraWin:ready")
            if (!window.visible) surface?.visibility(false)
        }
        exchange?.presented()
        syncCursor()
    }

    fun updateInput() {
        web.remoteInput = current && s.ready && !s.observing && !videoHidden
        syncCursor()
    }

    private fun syncCursor() {
        web.remoteCursor.visible = current && s.ready && !s.observing && !hiddenCursor &&
            originalCursor && !videoHidden && !resizing
    }

    private fun detach() {
        ui.removeCallbacks(resize)
        playback?.close()
        playback = null
        resizing = false
        web.pipe.resizing(false)
        videoHidden = false
        originalCursor = true
        exchange?.close()
        exchange = null
        surface?.stop()
        surface = null
        display.removeAllViews()
        if (closed) geometry.raster(0, 0) else geometry.suspendRaster()
        web.nativeMagnifyAvailable = false
        web.remoteCursor.visible = false
        web.remoteCursor.system(0)
        hiddenCursor = false
        displays = JSONArray()
        readyAt = 0
    }

    private fun mediaFailed() = s.fail(a.t("高性能连接失败，未切换到标准模式。请重试或在“编辑 Mac”中选择标准虚拟屏。"),
        at=SessionStage.MEDIA)

    private fun decoderFailed() = s.fail(a.t(if (profile.codec != "hevc" && !profile.allowStandardFallback)
        "本机无法解码此视频格式。请在“编辑 Mac”中更改视频格式或选择标准虚拟屏。" else "本机无法解码此视频格式"),
        at=SessionStage.DECODER)

    private fun useStandard(): Boolean {
        if (nextMode != "highperf") return true
        if (!profile.canFallbackToStandard) {
            mediaFailed()
            return false
        }
        nextMode = "virtual"
        a.notice(a.t("已切换到标准模式，无法播放 Mac 声音。"))
        return true
    }

    private fun stopped(result: Int, hp: HpAttempt.End?) {
        val since = readyAt
        val end = hp.takeIf { result == 6 }
        val decoderError = since == 0L && result == 6 &&
            playback?.stats()?.optInt("decoderErrors", 0)?.let { it > 0 } == true
        detach()
        if (result == 4) return s.end()
        if (end == HpAttempt.End.MEDIA) return mediaFailed()
        if (result == 7 || end == HpAttempt.End.DECODER) return decoderFailed()
        if (end == HpAttempt.End.REJECTED) return s.fail(a.t("Mac 未提供可用的虚拟屏幕。请重试。"),
            retry=true,at=SessionStage.VIRTUAL_DISPLAY)
        if (end == HpAttempt.End.HEVC) return s.fail(a.t("HEVC 4:4:4 连接失败。请重试。"),
            retry=true,at=SessionStage.MEDIA)
        if (result == 2) s.event("authError", JSONObject())
        if (result == 3) s.event("hostError", JSONObject())
        val missingPicture = result == 8
        if ((result == 1 || result == 6 || missingPicture) && profile.auth == "account" && a.prefs.flag("reconnect", true)) {
            val delay = reconnect.next(SystemClock.elapsedRealtime(), since,
                dialFailed = result == 1, startupTimeout = missingPicture || end == HpAttempt.End.STARTUP,
                hpConnected = end?.hpConnected == true)
            if (delay != null) {
                if (end?.standard == true && !useStandard()) return
                state("reconnecting")
                s.reconnectAfter(delay) { begin() }
                return
            }
        }
        if (missingPicture) return s.fail(a.t("已连接到 Mac，但没收到完整画面。请检查网络和屏幕共享设置后重试。"),
            retry=true,at=SessionStage.FIRST_PICTURE)
        if (end == HpAttempt.End.STARTUP) return s.fail(a.t("等待 Mac 启动高性能会话超时。请重试。"),
            retry=true,at=SessionStage.VIRTUAL_DISPLAY)
        if (decoderError) return decoderFailed()
        state("disconnected")
    }

    private fun readQuality(attempt: Int, request: String?) = runCatching {
        StandardQuality.preset(SessionNative.standardQuality(handle, attempt, request))
    }.getOrNull()

    fun rememberView() {
        if (closed || epoch == 0) return
        s.displayState.crop = geometry.crop()
        if (profile.session == "share" && profile.auth == "account") {
            s.displayState.monitor = runCatching {
                SessionNative.monitorChoice(handle, epoch)?.let { JSONArray(it) }
            }.getOrNull()
        }
    }

    fun windowControl(): ((Boolean) -> Boolean)? {
        if (!followWindow || !current || !s.ready) return null
        val attempt = epoch
        return fun(hold: Boolean): Boolean {
            if (!current || !s.ready || epoch != attempt || videoHidden || resizing) return false
            if (hold) {
                if (nextMode == "highperf" && !readRequestedDisplay()) return false
                if (requested <= 0L) return false
                s.displayState.heldDisplay = requested
                ui.removeCallbacks(resize)
            } else {
                s.displayState.heldDisplay = 0L
                window.resumeFollowing()
                scheduleResize()
            }
            return true
        }
    }

    fun pictureControls(): PictureControls? {
        val attempt = epoch
        if (!current || !s.ready || (surface == null && playback == null)) return null
        fun available() = current && s.ready && epoch == attempt && !videoHidden && !resizing
        val zoomed = geometry.zoomed
        return PictureControls(playback != null, zoomed,
            refresh = { available() && SessionNative.refresh(handle, attempt) },
            toggleZoom = {
                val valid = available() && geometry.valid && zoomed == geometry.zoomed &&
                    (zoomed || s.observing) && !web.pipe.dragging
                if (valid) geometry.toggleZoom()
                valid
            })
    }

    fun qualityControl(): QualityControl? {
        val attempt = epoch
        if (!current || !s.ready || surface == null) return null
        val active = readQuality(attempt, null) ?: return null
        return QualityControl(active) { choice ->
            if (!current || !s.ready || epoch != attempt || surface == null) return@QualityControl false
            readQuality(attempt, choice.code) != null
        }
    }

    fun command(name: String, data: JSONObject) {
        if (!current) return
        when (name) {
            "display" -> {
                // Keep the id that the user saw. If a display was unplugged
                // while the menu was open, never target its index replacement.
                if (data.optInt("epoch", epoch) != epoch) return a.notice(a.t("显示器已变化，请重新选择。"))
                val index = data.optInt("index", -2)
                val id = when {
                    index == -1 -> -1L
                    index !in 0 until 32 -> return
                    data.has("id") -> data.optLong("id", -2L).takeIf { it >= 0L } ?: return
                    else -> displays.optJSONObject(index)?.optLong("id") ?: return
                }
                if (!SessionNative.selectDisplay(handle, epoch, id)) a.notice(a.t("显示器已变化，请重新选择。"))
            }
            "observe" -> {
                if (!SessionNative.observe(handle, epoch, s.observing)) {
                    s.fail(a.t("连接已断开，请检查网络和屏幕共享设置"), retry=true)
                    return
                }
                exchange?.command(name,data)
                syncCursor()
            }
            "mini" -> {
                val active = data.optBoolean("active")
                if (active && nextMode == "highperf" && s.ready) readRequestedDisplay()
                window.miniature(active)
                scheduleResize()
            }
            "audio" -> playback?.mute(data.optBoolean("muted"))
            "stats" -> if (s.ready) {
                playback?.let { return s.event("stats", it.stats()) }
                val desktopQuality = readQuality(epoch, null)
                val sample = JSONObject().put("width", desktopWidth).put("height", desktopHeight)
                    .put("codec", "standard").put("encrypted", true)
                    .put("reduced", desktopQuality == StandardQuality.REDUCED)
                    .putOpt("quality", desktopQuality?.code)
                    .put("nativeRaw", surface?.layer != null).put("audio", false)
                val now = SystemClock.elapsedRealtime()
                if (now - sampled >= 970) {
                    val count = SessionNative.updates(handle, epoch)
                    if (count >= lastUpdates && now - sampled <= 1100) sample.put("standardUpdates", count - lastUpdates)
                    sampled = now
                    lastUpdates = count
                }
                s.event("stats", sample)
            }
            "disconnect" -> connection.close()
            else -> exchange?.command(name, data)
        }
    }

    fun measureStandard(sample: ((Long, Long, Long) -> Unit)?) {
        check(BuildConfig.DEBUG)
        checkNotNull(surface).measure = sample
    }

    val writable get() = SessionNative.writable(handle, epoch)

    /** Snapshot before opening either confirmation prompt. The modal dialog
     * can own focus now. The input overlay must own it again at submission. */
    fun confirmTyping(): ((String) -> Boolean)? {
        val attempt = epoch
        fun available() = current && attempt == epoch && profile.auth == "account" &&
            s.ready && !s.observing && !videoHidden && !resizing && a.canInteract && web.remoteInput
        if (!available()) return null
        val token = SessionNative.confirmTyping(handle, attempt)
        if (token <= 0L) return null
        return ConfirmedTyping(token, { available() && web.acceptsInput && web.pipe.canTypeConfirmed }) { serial, bytes ->
            playback?.input()
            SessionNative.confirmedText(handle, attempt, serial, bytes)
        }
    }

    override fun keys(edges: IntArray): Boolean {
        playback?.input()
        return SessionNative.keys(handle, epoch, edges)
    }
    override fun pointer(x: Int, y: Int, buttons: Int) {
        playback?.input()
        SessionNative.pointer(handle, epoch, x, y, buttons)
    }
    override fun scroll(x: Int, y: Int, dx: Float, dy: Float) {
        playback?.input()
        // Natural scrolling is enabled in the Android viewer.
        SessionNative.scroll(handle, epoch, x, y, if (dx == 0f) 0f else -dx, if (dy == 0f) 0f else -dy)
    }
    override fun magnify(x: Int, y: Int, phase: Int, ratio: Double) {
        playback?.input()
        if (web.nativeMagnifyAvailable) SessionNative.magnify(handle, epoch, x, y, phase, ratio)
    }
    override fun copy(id: Long, accepted: Boolean) { exchange?.beginCopy(id, accepted) }
    override fun beforePaste(resume: (Boolean) -> Unit) { exchange?.beforePaste(resume) ?: resume(false) }
    override fun checkKeyboard() {
        cancelKeyboardCheck()
        ui.postDelayed(keyboard, 180)
    }
    override fun cancelKeyboardCheck() { ui.removeCallbacks(keyboard) }
    override fun cursorMoved() { web.remoteCursor.move(geometry) }

    override fun close() {
        if (closed) return
        web.remoteInput = false
        web.pipe.target = null
        closed = true
        detach()
        connection.close()
        // A posted callback owns a permit. Let it drain behind the generation
        // guard so a worker cannot be stranded waiting on a closed Activity.
        parent.removeView(web)
        parent.removeView(display)
    }
}
