package top.qyvega.hu

import android.annotation.SuppressLint
import android.graphics.Color
import android.net.Uri
import android.view.View
import android.webkit.*
import android.widget.FrameLayout
import androidx.webkit.WebMessageCompat
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import org.json.JSONObject
import top.qyvega.hu.input.RemoteWebView
import top.qyvega.hu.media.AndroidMedia
import java.io.ByteArrayInputStream
import java.io.Closeable

internal const val supportsStandardFallback = false
internal const val supportsInitialMute = false
internal const val supportsStandardQuality = false
internal const val supportsMediaRecovery = false
internal fun requestedPixels(@Suppress("UNUSED_PARAMETER") fixed: String): String? = null
internal const val viewerCreationError = "请更新 Android 系统 WebView"
internal fun viewerDiagnostics(out: JSONObject) {
    out.put("webview", WebView.getCurrentWebViewPackage()?.versionName)
}

internal class Viewer(
    private val a: MainActivity, private val s: RemoteSession, parent: FrameLayout,
    connection: Relay, testPage: String?
) : Closeable {
    private val base = connection.baseUrl
    val web = RemoteWebView(a)
    private val origin = base.substring(0,base.indexOf('/',8))
    private val media: AndroidMedia
    private val config: String
    @Volatile private var closed = false
    private var rendererGone = false
    private var destroyed = false
    private val benchmark = BuildConfig.DEBUG && testPage?.substringBefore('?')=="media-test.html"
    private val page = if (benchmark) base+testPage else url()

    // Archived QA behavior. Only the native variant has a Rust session.
    fun confirmTyping(): ((String) -> Boolean)? = { text ->
        web.typeText(text)
        true
    }

    private fun url(): String {
        val p=s.route
        val prefix=Uri.parse(base).path!!.trimStart('/')
        val q=Uri.parse(base+"ard.html").buildUpon()
        fun set(key: String, value: String) { q.appendQueryParameter(key,value) }
        set("autoconnect","true")
        set("resize","scale")
        set("path","/"+prefix+"wire")
        set("ardMediaPath",prefix+"media")
        set("ardResolution",p.resolution)
        set("deskPhysical",if (p.resolution=="window") "1" else "0")
        set("ardSessionType",p.session)
        set("ardVideoCodec",p.codec)
        set("ardEncryption","2")
        set("theme","perchdesk")
        set("deskReadOnly",if (p.observe) "1" else "0")
        if (s.observing) set("ardControlMode","0")
        set("deskClipboard",if (s.exchange.syncing && !p.observe) "1" else "0")
        set("deskReconnect",if (a.prefs.flag("reconnect",true)) "1" else "0")
        set("deskCtrlCommand","0")
        if (p.auth!="account") set("consent",p.auth)
        if (p.ssh || p.reduced) set("ardQuality","thousands")
        if (p.ssh) set("ardAllowHighPerf","false")
        return q.build().toString()
    }

    // The platform feature check precedes listener registration. Older
    // WebViews cannot use the restricted-origin bridge, so refuse this session.
    @SuppressLint("SetJavaScriptEnabled", "RequiresFeature")
    private fun configure() {
        check(WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_LISTENER))
        web.settings.apply {
            javaScriptEnabled=true
            domStorageEnabled=true
            allowFileAccess=false
            allowContentAccess=false
            setSupportMultipleWindows(false)
            javaScriptCanOpenWindowsAutomatically=false
            mediaPlaybackRequiresUserGesture=false
            cacheMode=WebSettings.LOAD_NO_CACHE
            mixedContentMode=WebSettings.MIXED_CONTENT_NEVER_ALLOW
            textZoom=100
            if (android.os.Build.VERSION.SDK_INT >= 33) isAlgorithmicDarkeningAllowed=false
        }
        web.setBackgroundColor(Color.TRANSPARENT)
        web.importantForAutofill=View.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS
        web.isSaveEnabled=false
        web.overScrollMode=View.OVER_SCROLL_NEVER
        web.isVerticalScrollBarEnabled=false
        web.isHorizontalScrollBarEnabled=false
        web.webViewClient=object : WebViewClient() {
            override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest)=true
            override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest): WebResourceResponse? {
                if (closed) return denied()
                return try { serve(request) } catch (_: Exception) { denied() }
            }
            override fun onReceivedError(view: WebView, request: WebResourceRequest, error: WebResourceError) {
                if (!closed && request.isForMainFrame) s.fail(a.t("无法载入查看器"))
            }
            override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
                rendererGone=true
                if (!closed) s.fail(a.t("查看器已停止"))
                a.main.post(destroy)
                return true
            }
            override fun onPageFinished(view: WebView, url: String) {
                if (closed && url=="about:blank") a.main.post(destroy)
            }
        }
        WebViewCompat.addWebMessageListener(web,"HuPort",setOf(origin)) { sender,msg,source,top,_ ->
            if (closed || !top || sender!==web || source.toString().trimEnd('/')!=origin || a.session!==s) return@addWebMessageListener
            if (msg.type==WebMessageCompat.TYPE_ARRAY_BUFFER) s.exchange.chunk(msg.arrayBuffer)
            else {
                val raw=msg.data ?: return@addWebMessageListener
                if (raw.length>2*1024*1024) return@addWebMessageListener
                runCatching {
                    val data=JSONObject(raw)
                    val kind=data.getString("kind")
                    if (benchmark && kind=="benchmark") {
                        a.filesDir.resolve("benchmark.json").writeText(JSONObject(data.getString("value")).toString())
                    } else if (!benchmark) s.event(kind,data)
                }.onFailure { if (BuildConfig.DEBUG) android.util.Log.w("HuViewer","Rejected message: "+it.javaClass.simpleName) }
            }
        }
        if (BuildConfig.DEBUG) web.webChromeClient=object : WebChromeClient() {
            override fun onConsoleMessage(message: ConsoleMessage): Boolean {
                if (message.messageLevel()==ConsoleMessage.MessageLevel.ERROR) {
                    val file = message.sourceId().substringBefore('?').substringAfterLast('/')
                    if (file.matches(Regex("[a-zA-Z0-9.-]+\\.(js|html|mjs)")))
                        android.util.Log.e("HuViewer","Script: $file at ${message.lineNumber()}")
                }
                return true
            }
        }
        web.inputOptions=a.prefs.inputs()
        web.inputForeground=a.canInteract
        web.onRemoteMenu={ s.showTools() }
        web.onCopy=s.exchange::beginCopy
        web.setOnFocusChangeListener { _, focused -> if (focused) s.exchange.viewerReady() }
        web.setOnDragListener { _,event -> s.exchange.drag(event) }
    }

    init {
        require(base.matches(Regex("http://127[.]0[.]0[.]1:[0-9]+/[a-f0-9]{32}/")))
        val locale = if (a.prefs.locale.startsWith("zh")) "zh-CN" else "en"
        val requester = if (s.profile.auth!="account") s.profile.user else ""
        val nativeRaw = android.os.Build.VERSION.SDK_INT >= 34 && a.prefs.flag("nativeRaw", true)
        config="window.Hu.requester="+JSONObject.quote(requester)+";window.Hu.nativeRaw=$nativeRaw;window.perchDeskLocale={language:'$locale'};"
        configure()
        parent.addView(web,MATCH,MATCH)
        media=AndroidMedia(web,origin) {
            if (!closed && !benchmark && a.session===s) s.audioInterrupted(this)
        }
        web.loadUrl(page)
    }

    private fun denied()=WebResourceResponse("text/plain","UTF-8",403,"Forbidden",mapOf("Cache-Control" to "no-store"),ByteArrayInputStream(ByteArray(0)))

    private fun serve(req: WebResourceRequest): WebResourceResponse? {
        val raw=req.url.toString()
        if (!raw.startsWith(base)) return denied()
        val path=raw.removePrefix(base).substringBefore('?')
        if (req.isForMainFrame && raw!=page) return denied()
        if (req.method=="POST" && !req.isForMainFrame && path in setOf("host-identity","route-info","media-stats"))
            return null
        if (req.method!="GET" || !path.matches(Regex("[A-Za-z0-9_./-]+")) || ".." in path) return denied()
        if (path.startsWith("inbox/") && !req.isForMainFrame)
            return s.exchange.openInbox(path.removePrefix("inbox/"))?.let { stream ->
                WebResourceResponse("application/octet-stream",null,stream).apply {
                    responseHeaders=mapOf("Cache-Control" to "no-store", "X-Content-Type-Options" to "nosniff",
                        "Content-Disposition" to "attachment")
                }
            } ?: denied()
        val type=when(path.substringAfterLast('.')) {
            "js","mjs" -> "text/javascript"
            "css" -> "text/css"
            "html" -> "text/html"
            "json" -> "application/json"
            "svg" -> "image/svg+xml"
            "png" -> "image/png"
            "ico" -> "image/x-icon"
            "ttf" -> "font/ttf"
            "mp3" -> "audio/mpeg"
            "oga" -> "audio/ogg"
            "wasm" -> "application/wasm"
            "bin" -> if (benchmark) "application/octet-stream" else return denied()
            else -> return denied()
        }
        val stream=if (path=="bootstrap.js") {
            val english = if (a.prefs.locale.startsWith("zh")) "" else
                "window.perchDeskLocale.english="+a.assets.open("locale/studio-en.json").bufferedReader().use { it.readText() }+";"
            (a.assets.open(path).bufferedReader().use { it.readText() }+"\n"+config+english).byteInputStream()
        } else a.assets.open(path)
        val ws="ws://"+origin.removePrefix("http://")
        val policy="default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; "+
            "img-src 'self' data: blob:; media-src 'self' blob:; worker-src 'self' blob:; font-src 'self'; "+
            "connect-src 'self' $ws; frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'"
        return WebResourceResponse(type,if (type.startsWith("text")) "UTF-8" else null,200,"OK",
            mapOf("Content-Security-Policy" to policy,"Referrer-Policy" to "no-referrer",
                "Cache-Control" to "no-store","X-Content-Type-Options" to "nosniff"),stream)
    }

    // Browser visibility follows the View automatically.
    fun updateInput() { web.remoteInput = !s.observing }

    fun visibility(@Suppress("UNUSED_PARAMETER") visible: Boolean) = Unit

    fun rememberView() = Unit
    fun windowControl(): ((Boolean) -> Boolean)? = null
    fun pictureControls(): PictureControls? = null

    fun qualityControl(): QualityControl? = null

    fun command(name: String, data: JSONObject) {
        if (!closed && !rendererGone) web.evaluateJavascript("window.huCommand?.("+JSONObject.quote(name)+","+data.toString()+")",null)
    }

    // Do not destroy the Chromium instance from a WebMessage or JS callback.
    // First sever all native input/media paths. Let the viewer drain queued
    // release + disconnect events, then discard its document and its workers.
    private val destroy: Runnable = object : Runnable {
        override fun run() {
            if (destroyed) return
            destroyed = true
            a.main.removeCallbacks(this)
            web.destroy()
        }
    }

    override fun close() {
        if (closed) return
        closed=true
        web.remoteInput=false
        media.close()
        (web.parent as? FrameLayout)?.removeView(web)
        if (rendererGone) {
            a.main.post(destroy)
            return
        }
        // The listener belongs to this WebView and is inert once closed.
        // Keep it until destroy so Chromium can finish in-flight messages
        // from the old document while navigating away.
        a.main.post {
            if (!destroyed && !rendererGone) web.loadUrl("about:blank")
        }
        // A detached WebView may never report onPageFinished.
        a.main.postDelayed(destroy,1800)
    }
}
