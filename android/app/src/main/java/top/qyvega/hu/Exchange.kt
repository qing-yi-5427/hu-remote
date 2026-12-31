package top.qyvega.hu

import android.content.*
import android.net.Uri
import android.os.Environment
import android.os.SystemClock
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.view.*
import android.widget.*
import androidx.core.content.FileProvider
import org.json.JSONArray
import org.json.JSONObject
import java.io.*
import java.nio.ByteBuffer
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors

internal class Download(context: Context, name: String, type: String) : Closeable {
    private val resolver = context.contentResolver
    private val uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI,ContentValues().apply {
        require(safeFileName(name))
        put(MediaStore.MediaColumns.DISPLAY_NAME,name)
        put(MediaStore.MediaColumns.MIME_TYPE,type)
        put(MediaStore.MediaColumns.RELATIVE_PATH,Environment.DIRECTORY_DOWNLOADS+"/Hu")
        put(MediaStore.MediaColumns.IS_PENDING,1)
    }) ?: throw IOException()
    val output = try { resolver.openOutputStream(uri,"w") ?: throw IOException() }
        catch (e: Exception) { resolver.delete(uri,null,null); throw e }
    private var saved = false

    fun commit(allowed: () -> Boolean = { true }) {
        output.close()
        // Closing a provider stream may block. Recheck just before the
        // MediaStore update that makes these bytes visible to other apps.
        check(allowed())
        check(resolver.update(uri,ContentValues().apply { put(MediaStore.MediaColumns.IS_PENDING,0) },null,null)==1)
        saved = true
    }
    override fun close() {
        runCatching { output.close() }
        if (!saved) runCatching { resolver.delete(uri,null,null) }
    }
}

private const val MAX_FILE = 128 * 1024 * 1024
private const val MAX_IMAGE = 8 * 1024 * 1024

private class Limited(stream: InputStream, private var remaining: Int) : FilterInputStream(stream) {
    override fun read(): Int {
        val b = super.read()
        if (b>=0 && --remaining<0) throw IOException()
        return b
    }
    override fun read(bytes: ByteArray, off: Int, len: Int): Int {
        val n=super.read(bytes,off,minOf(len,remaining+1))
        if (n>0) {
            remaining-=n
            if (remaining<0) throw IOException()
        }
        return n
    }
}

internal class Exchange(a: MainActivity, private val s: RemoteSession) : Design(a), Closeable {
    private val clip=a.getSystemService(ClipboardManager::class.java)
    private val resolver=a.contentResolver
    private val incoming = ConcurrentHashMap<String,Pair<Uri,Int>>()
    private val writes = Executors.newSingleThreadExecutor()
    private var output: OutputStream? = null
    private var target: Download? = null
    private var image: File? = null
    private var remaining = 0
    private var imageFormat = ""
    private var manual = false
    private var transfer: FileBatch? = null
    private var writing: FileBatch? = null
    private var progress: Panel? = null
    private var status: TextView? = null
    private var dragPermission: DragAndDropPermissions? = null
    private var stamp = -1L
    private val marker = UUID.randomUUID().toString()
    private val pendingCopy = PendingTextCopy()
    private var lastCopyId = 0L
    // Native input explicitly completes or cancels every queued copy.
    // Its ordering fence is independent of the deadline for *reading*
    // remote content. Only the sequence number survives that deadline.
    private var queuedNativeCopy = 0L
    internal val localCopyPending get() = queuedNativeCopy != 0L ||
        waitingForViewer || a.main.hasCallbacks(retryCopy)
    private fun waitingForKey() = queuedNativeCopy != 0L ||
        pendingCopy.awaitingDispatch(SystemClock.elapsedRealtime())
    private var waitingForViewer = false
    private var retries = 0
    private val retryCopy = Runnable {
        retries++
        syncLocal(false)
    }
    private val expireCopy = Runnable {
        pendingCopy.cancel()
        viewerReady()
    }
    private var clipSequence = 0L
    var focusVersion = 0L
        private set
    @Volatile private var active = true
    private val listener = ClipboardManager.OnPrimaryClipChangedListener { syncLocal(false) }
    var syncing = a.prefs.flag("sync",true)
        private set
    private val access = ContentAccess()
    internal val permitted get() = active && access.snapshot()!=null
    private fun trusted() = s.ready && !s.observing && a.session===s && permitted
    private fun focused() = trusted() && a.canInteract && a.hasWindowFocus()
    private val dataClass get() = clip.primaryClipDescription

    fun start() {
        queuedNativeCopy = 0L
        waitingForViewer = false
        pendingCopy.cancel()
        a.main.removeCallbacks(retryCopy)
        a.main.removeCallbacks(expireCopy)
        clip.removePrimaryClipChangedListener(listener)
        if (trusted() && syncing) {
            stamp = if (focused()) dataClass?.timestamp ?: -1 else Long.MIN_VALUE
            clip.addPrimaryClipChangedListener(listener)
        }
    }
    fun setContentPermit(allowed: (() -> Boolean)?) {
        if (!active) return
        access.replace(allowed)
        if (allowed==null) complete(null)
        resetContent()
    }
    fun controlChanged() {
        access.rotate()
        resetContent()
    }
    private fun resetContent() {
        clipSequence++
        incoming.clear()
        writes.execute { discard() }
        start()
    }
    fun onFocus() {
        if (!syncing || !focused()) return
        if (stamp == Long.MIN_VALUE) stamp=dataClass?.timestamp ?: -1
        else syncLocal(false)
    }
    fun onFocusLost() {
        focusVersion++
        a.main.removeCallbacks(retryCopy)
        pendingCopy.focusLost(a.lockedByDefault)
    }

    fun viewerReady() {
        if (!waitingForViewer || !focused() || s.web?.hasFocus() != true || waitingForKey()) return
        waitingForViewer = false
        // Let the renderer finish its own focus change. Recheck the current
        // clipboard on the activity thread instead of retaining a payload.
        retries = 0
        retrySync()
    }

    internal fun beginNativeCopy() = beginCopy().also { if (it > 0L) queuedNativeCopy = it }

    fun beginCopy(): Long {
        if (!syncing || !focused()) return 0L
        // Sample the sequence before handing the key to WebView. A queued
        // listener for that same local clip must not undo this newer action.
        waitingForViewer = false
        pendingCopy.discard()
        a.main.removeCallbacks(retryCopy)
        clipSequence++ // Discard an older image still being written to disk.
        retries = 0
        val now = SystemClock.elapsedRealtime()
        val issued = maxOf(System.currentTimeMillis(), lastCopyId + 1)
        val baseline = runCatching {
            dataClass?.timestamp ?: if (clip.hasPrimaryClip()) return 0L else -1L
        }.getOrElse { return 0L }
        stamp = baseline
        lastCopyId = issued
        pendingCopy.begin(issued, baseline, now)
        scheduleExpiry()
        return issued
    }

    private fun scheduleExpiry() {
        a.main.removeCallbacks(expireCopy)
        a.main.postDelayed(expireCopy, pendingCopy.remaining(SystemClock.elapsedRealtime()))
    }

    private fun retrySync() {
        if (retries < 3 && !a.main.hasCallbacks(retryCopy)) a.main.postDelayed(retryCopy, 80)
    }

    // The system can skip listeners while a different UID has focus. A retry
    // that discovers a newer local copy must also send that copy to the Mac.
    fun syncLocal(force: Boolean) {
        if (!focused() || (!force && !syncing)) return
        runCatching {
            val desc = dataClass
            if (!force && pendingCopy.awaitingTextWrite) {
                if (desc == null && clip.hasPrimaryClip()) return retrySync()
                val value = pendingCopy.take(desc?.timestamp ?: -1L, SystemClock.elapsedRealtime())
                if (value != null) {
                    a.main.removeCallbacks(retryCopy)
                    publish(ClipData.newPlainText(marker,value),false)
                    return
                }
            }
            if (desc == null) {
                if (!force && pendingCopy.active(SystemClock.elapsedRealtime())) retrySync()
                return
            }
            if (desc.label?.toString()==marker || (!force && desc.timestamp==stamp)) return
            pendingCopy.discard()
            clipSequence++
            // Window focus can precede both WebView focus and the original
            // key batch. If a newer local send overtakes that key, Cmd+C would
            // replace the user's newer text on the Mac.
            waitingForViewer = !force && (s.web?.hasFocus() != true || waitingForKey())
            if (waitingForViewer) return
            val data = clip.primaryClip
            if (data == null || data.description.timestamp != desc.timestamp) {
                if (!force) retrySync()
                return
            }
            if (data.itemCount == 0) return
            a.main.removeCallbacks(retryCopy)
            retries = 0
            val item = data.getItemAt(0)
            val msg = JSONObject().put("manual",force)
            if (desc.hasMimeType("image/*") && item.uri?.scheme=="content") {
                val token = UUID.randomUUID().toString()
                check(incoming.size<48 && item.uri.authority!=a.packageName+".share")
                incoming[token] = item.uri to MAX_IMAGE
                msg.put("token",token)
            } else {
                val text = item.text?.toString() ?: return
                require(text.length<=262144 && '\u0000' !in text)
                msg.put("text",text)
            }
            stamp = desc.timestamp
            s.command("local",msg)
        }.onFailure {
            if (force) a.notice(t("剪贴板不可用"))
            else if (pendingCopy.active(SystemClock.elapsedRealtime())) retrySync()
        }
    }

    // The caller already has the text it published. Keep only permission
    // and identity here. A server request cannot select a new clipboard.
    internal fun textRefillPermit(): ((String) -> Boolean)? {
        if (!syncing || !focused() || stamp < 0) return null
        val grant = access.snapshot() ?: return null
        val focus = focusVersion
        val sequence = clipSequence
        val issued = stamp
        val until = SystemClock.elapsedRealtime() + 2000
        return { sent ->
            syncing && !localCopyPending && focus == focusVersion && sequence == clipSequence &&
                stamp == issued && focused() && access.valid(grant) && SystemClock.elapsedRealtime() < until &&
                runCatching {
                    if (dataClass?.timestamp != issued) return@runCatching false
                    val data = clip.primaryClip ?: return@runCatching false
                    data.description.timestamp == issued && data.description.label?.toString() != marker &&
                        data.itemCount > 0 && data.getItemAt(0).text?.toString() == sent
                }.getOrDefault(false)
        }
    }

    // A newly written local clip is visible to ClipboardManager before
    // Android queues our listener. An earlier Mac auto reply can already
    // be on the UI thread. Never publish over that unprocessed local clip.
    internal fun automaticWriteAllowed(): Boolean {
        if (!focused() || !syncing || localCopyPending) return false
        return runCatching {
            val current = dataClass
            if (current == null) !clip.hasPrimaryClip()
            else current.label?.toString() == marker || current.timestamp == stamp
        }.getOrDefault(false)
    }

    private fun publish(data: ClipData, explicit: Boolean) {
        if (!focused() || (!explicit && !syncing)) return
        runCatching {
            clip.setPrimaryClip(data)
            stamp = dataClass?.timestamp ?: -1L
            if (explicit) a.notice(t("已复制"))
        }.onFailure { a.notice(t("剪贴板不可用")) }
    }

    internal fun setClipboardSync(enabled: Boolean) {
        if (syncing == enabled) return
        syncing = enabled
        clipSequence++
        queuedNativeCopy = 0L
        pendingCopy.cancel()
        a.prefs.set("sync", enabled)
        s.command("sync")
        s.afterFocus { start() }
    }

    fun clipboard() {
        val grant=access.snapshot() ?: return
        panel(t("剪贴板")) {
            body.add(switch("自动同步剪贴板", syncing, ::setClipboardSync))
            option("send",t("发送本机剪贴板")) { s.afterFocus { if (access.valid(grant)) syncLocal(true) } }
            option("down",t("读取 Mac 剪贴板")) { s.afterFocus { if (access.valid(grant)) s.command("remote") } }
            body.add(hint(t("同步会话中的文字、PNG 和 JPEG 图片，单张不超过 8 MiB。")).apply { pad(9) })
        }
    }

    fun openInbox(token: String): InputStream? {
        val (uri,limit) = incoming.remove(token) ?: return null
        val grant = access.snapshot() ?: return null
        val input = resolver.openInputStream(uri) ?: return null
        if (!access.valid(grant)) {
            input.close()
            return null
        }
        return Limited(input,limit)
    }

    fun files() {
        if (progress!=null) return
        val grant=access.snapshot() ?: return
        panel(t("文件传输")) {
            option("send",t("发送文件"),t("也可以拖放文件到远程桌面")) { if (access.valid(grant)) upload() }
            option("down",t("接收 Finder 选中项")) {
                s.afterFocus {
                    if (!access.valid(grant) || !trusted() || progress!=null) return@afterFocus
                    begin()
                    s.command("transfer",JSONObject().put("finder",true))
                }
            }
            option("file",t("按完整路径接收")) {
                panel(t("接收文件")) {
                    val field=field("/Users/name/Downloads/file.pdf")
                    body.add(field)
                    done(t("接收")) {
                        val path=field.text.toString()
                        if (!path.startsWith("/") || !safeFileName(path.substringAfterLast('/'))) a.notice(t("请检查文件路径"))
                        else { close(); if (access.valid(grant)) receive(listOf(path)) }
                    }
                }
            }
            body.add(hint(t("单个文件最多 128 MiB，接收后保存在 Download/Hu。")).apply { pad(7) })
        }
    }

    fun drag(e: DragEvent): Boolean {
        if (!focused() || progress!=null || dragPermission!=null) return false
        return when(e.action) {
            DragEvent.ACTION_DRAG_STARTED -> e.clipDescription!=null
            DragEvent.ACTION_DROP -> {
                val items=e.clipData
                val uris=(0 until minOf(MAX_PICKED_FILES,items.itemCount)).mapNotNull { items.getItemAt(it).uri }
                    .filter { it.scheme=="content" && it.authority!=a.packageName+".share" }
                if (uris.isEmpty()) false else {
                    dragPermission = a.requestDragAndDropPermissions(e)
                    upload(uris)
                    true
                }
            }
            else -> true
        }
    }

    private fun upload(dropped: List<Uri>? = null) {
        val grant=access.snapshot() ?: return releaseDrag()
        val user = s.profile.user
        val base = if (s.profile.auth=="account" && user.matches(Regex("[a-zA-Z0-9_-][a-zA-Z0-9._-]*"))) "/Users/$user" else "/Users/"
        var sent=false
        val p = panel(t("发送文件"),510) {
            val names = listOf("Downloads","Desktop","Documents")
            val folder=field(t("Mac 目标文件夹"),if (base.endsWith('/')) base else "$base/Downloads")
            body.add(segments(listOf(t("下载"),t("桌面"),t("文稿")),0) {
                folder.setText(listOf(base.trimEnd('/'),names[it]).joinToString("/"))
            })
            body.add(folder,gap=12)
            if (dropped!=null) body.add(hint(t("已选择文件") + "  ·  " + dropped.size),gap=8)
            done(t(if (dropped==null) "选择文件" else "发送")) {
                val path=folder.text.toString()
                if (!path.startsWith("/") || path.split('/').any { it==".." || it=="." }) {
                    a.notice(t("请检查文件路径"))
                    return@done
                }
                sent=true
                close()
                if (!access.valid(grant)) return@done releaseDrag()
                if (dropped==null) a.pick(true) { uris -> if (access.valid(grant)) send(uris,path) }
                else send(dropped,path)
            }
        }
        p.dialog.setOnDismissListener {
            a.dialogs.remove(p.dialog)
            if (!sent) releaseDrag()
        }
    }

    internal val transferring get() = progress != null

    internal fun send(uris: List<Uri>,folder: String) {
        if (!trusted() || uris.isEmpty() || transferring) { if (!transferring) releaseDrag(); return }
        val ticket=begin()
        a.io.execute {
            // Do not publish partially queried or already cancelled URIs
            // into the inbox used by the active session.
            val prepared=mutableMapOf<String,Pair<Uri,Int>>()
            val items=runCatching {
                val files=JSONArray()
                for (uri in uris) {
                    check(ticket.active)
                    resolver.query(uri,arrayOf(OpenableColumns.DISPLAY_NAME,OpenableColumns.SIZE),null,null,null)?.use {
                        require(it.moveToFirst())
                        val name=it.getString(0)
                        val size=if (it.isNull(1)) -1L else it.getLong(1)
                        require(size in -1..MAX_FILE.toLong() && safeFileName(name))
                        val token=UUID.randomUUID().toString()
                        prepared[token]=uri to MAX_FILE
                        files.put(JSONObject().put("name",name).put("size",size).put("token",token))
                    } ?: error("file")
                }
                files
            }.getOrNull()
            a.runOnUiThread {
                if (ticket!==transfer || !trusted()) return@runOnUiThread
                if (items==null) complete(t("无法打开文件"))
                else {
                    incoming.putAll(prepared)
                    s.command("transfer",JSONObject().put("files",items).put("folder",folder))
                }
            }
        }
    }

    internal fun receive(paths: List<String>) {
        if (!trusted() || transferring || paths.isEmpty() || paths.size>MAX_RECEIVED_FILES) return
        begin(paths)
        s.command("transfer",JSONObject().put("paths",JSONArray(paths)))
    }
    private fun begin(paths: List<String> = emptyList()): FileBatch {
        val ticket = FileBatch(paths)
        transfer = ticket
        progress=panel(t("文件传输")) {
            status=text(t("正在准备")).apply { pad(8) }
            body.add(status!!)
            done(t("取消")) { cancel() }
        }.also { panel ->
            panel.dialog.setOnDismissListener {
                a.dialogs.remove(panel.dialog)
                if (progress===panel) cancel()
            }
        }
        return ticket
    }
    private fun cancel() {
        transfer?.cancel()
        s.command("cancel")
        complete(null)
    }
    private fun releaseDrag() {
        dragPermission?.release()
        dragPermission=null
    }
    private fun complete(message: String?) {
        transfer?.cancel()
        transfer=null
        val old=progress
        progress=null
        old?.close()
        status=null
        incoming.entries.removeIf { it.value.second==MAX_FILE }
        releaseDrag()
        if (message!=null && active) a.notice(message)
    }
    private fun discard() {
        runCatching { output?.close() }
        target?.close()
        image?.delete()
        output=null; remaining=0; target=null; image=null; writing=null
    }
    private fun ack(id: Int, writer: (ContentAccess.Grant) -> Unit) {
        val grant=access.snapshot() ?: return
        writes.execute {
            val ok=runCatching {
                check(access.valid(grant))
                writer(grant)
            }.isSuccess
            if (!ok) discard()
            a.runOnUiThread {
                if (access.valid(grant)) s.command("ack",JSONObject().put("id",id).put("ok",ok))
            }
        }
    }

    /** Write directly from native storage on the serialized content worker.
     * The same destination checks, final byte count and publication apply. */
    fun writeNative(id: Int, size: Int, write: (OutputStream) -> Boolean) {
        if (!trusted()) return
        ack(id) {
            require(size == remaining && write(checkNotNull(output)))
            remaining = 0
        }
    }

    fun chunk(data: ByteArray) {
        if (!trusted() || data.size !in 5..131076) return
        ack(ByteBuffer.wrap(data).int) {
            val n=data.size-4
            require(n<=remaining)
            output!!.write(data,4,n)
            remaining-=n
        }
    }

    fun message(kind: String, data: JSONObject) {
        if (!trusted()) return
        val id=data.optInt("id")
        when(kind) {
            "copyStarted", "copyCanceled" -> {
                val ticket = data.optLong("id")
                if (ticket == queuedNativeCopy) queuedNativeCopy = 0L
                if (kind == "copyCanceled") {
                    pendingCopy.cancel(ticket)
                } else if (syncing && (!a.lockedByDefault || focused())) {
                    pendingCopy.confirm(ticket, SystemClock.elapsedRealtime())
                }
                viewerReady()
            }
            "clipRead" -> syncLocal(true)
            "clipError" -> a.notice(t("剪贴板不可用"))
            "clipSent" -> a.notice(t("已发送"))
            "text" -> {
                val txt=data.optString("text")
                if (data.has("copyId")) {
                    val waitForFocus = !a.lockedByDefault && !focused()
                    if (pendingCopy.reply(data.optLong("copyId"),txt,SystemClock.elapsedRealtime(),waitForFocus)) {
                        if (waitForFocus) scheduleExpiry()
                        syncLocal(false)
                    }
                } else if (txt.length<=262144 && '\u0000' !in txt) {
                    // An earlier automatic reply may already be queued on the
                    // bridge when the user presses Copy. It cannot supersede it.
                    val explicit=data.optBoolean("manual")
                    if (!explicit && (pendingCopy.active(SystemClock.elapsedRealtime()) ||
                            !automaticWriteAllowed())) return
                    pendingCopy.cancel()
                    publish(ClipData.newPlainText(marker,txt),explicit)
                }
            }
            "file","image" -> {
                val size=data.optInt("size",-1)
                val name=data.optString("name")
                val seq=clipSequence
                val batch = transfer
                val permitted=if(kind=="file") batch!=null else focused()
                ack(id) {
                    require(permitted && output==null)
                    if (kind=="file") {
                        require(size in 0..MAX_FILE && safeFileName(name) &&
                            batch?.accept(name)==true)
                        writing=batch
                        target=Download(a,name,"application/octet-stream")
                        output=target!!.output
                    } else {
                        imageFormat=when(data.optString("mime")) { "image/png" -> "png"; "image/jpeg" -> "jpg"; else -> error("image") }
                        require(size in 1..MAX_IMAGE)
                        manual=data.optBoolean("manual")
                        val dir=File(a.cacheDir,"clipboard").apply { mkdirs() }
                        // Retain recent clipboard URIs for delayed pastes, bounded even on long sessions.
                        dir.listFiles()?.filter { it.isFile }?.sortedByDescending { it.lastModified() }
                            ?.drop(7)?.forEach { it.delete() }
                        image=File(dir,"${UUID.randomUUID()}.$imageFormat")
                        output=image!!.outputStream()
                        imageSequence=seq
                    }
                    remaining=size
                }
            }
            "finish" -> ack(id) { grant ->
                check(remaining==0 && output!=null)
                output!!.close()
                val file=image
                if (file!=null) {
                    val uri=FileProvider.getUriForFile(a,a.packageName+".share",file)
                    val explicit=manual
                    val seq=imageSequence
                    a.runOnUiThread {
                        if (seq==clipSequence && access.valid(grant) && focused() && (explicit || automaticWriteAllowed())) {
                            publish(ClipData.newUri(resolver,marker,uri),explicit)
                        } else file.delete()
                    }
                    image=null
                } else {
                    val owner = checkNotNull(writing)
                    target!!.commit { active && owner.active && access.valid(grant) }
                }
                discard()
            }
            "discard" -> writes.execute { discard() }
            "selection" -> {
                if (progress==null) return
                complete(null)
                val grant=access.snapshot() ?: return
                val items=data.getJSONArray("paths")
                val paths=(0 until minOf(MAX_RECEIVED_FILES,items.length())).map { items.getString(it) }
                ask(t("接收文件"),paths.joinToString("\n"),t("接收")) { if (access.valid(grant)) receive(paths) }
            }
            "progress" -> {
                val percent=(data.optLong("n")*100 / data.optLong("total").coerceAtLeast(1)).coerceIn(0,100)
                val position="${data.optInt("index")+1} / ${data.optInt("count")}"
                status?.text=listOf(position,"$percent%").joinToString("   ·   ")
            }
            "transferred" -> complete(t(if(data.optBoolean("received")) "已保存至下载文件夹" else "已发送"))
            "transferError" -> complete(t("传输失败，请检查文件、路径和共享权限"))
            "canceled" -> complete(null)
        }
    }
    private var imageSequence=0L

    override fun close() {
        active=false
        access.replace(null)
        queuedNativeCopy=0L
        waitingForViewer=false
        pendingCopy.cancel()
        a.main.removeCallbacks(retryCopy)
        a.main.removeCallbacks(expireCopy)
        clip.removePrimaryClipChangedListener(listener)
        complete(null)
        incoming.clear()
        writes.execute { discard() }
        writes.shutdown()
    }
}
