package top.qyvega.hu

import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import org.json.JSONArray
import org.json.JSONObject
import top.qyvega.hu.ClipboardReads.Purpose
import java.io.Closeable

/**
 * Android content access and ordered replies on one connection epoch.
 * ARD has no clipboard request nonce. Keep each read's original owner in
 * FIFO order, even after a newer Android copy has vetoed its reply.
 */
internal class NativeExchange(
    private val a: MainActivity,
    private val s: RemoteSession,
    private val handle: Long,
    private val epoch: Int,
) : Closeable {
    private val ui = Handler(Looper.getMainLooper())
    private val exchange = s.exchange
    private val attached get() = !closed && a.session === s && s.exchange === exchange
    private val trusted get() = attached && s.ready && !s.observing && exchange.permitted
    private val active get() = trusted && a.canInteract && a.hasWindowFocus()
    private val automatic get() = active && exchange.syncing && !exchange.localCopyPending
    private var closed = false
    private fun now() = SystemClock.elapsedRealtime()
    private fun fire(kind: String, data: JSONObject = JSONObject()) {
        if (!closed) exchange.message(kind, data)
    }

    private val reads = ClipboardReads(
        ::now, ::authorize, { if (active) exchange.focusVersion else null },
        { trusted && SessionNative.requestText(handle, epoch) },
        { retry -> ui.postDelayed({ retry() }, 160) },
    )
    private var revision = 0L
    private var lastText: String? = null
    private var refill: ((String) -> Boolean)? = null
    private var registration = 0L
    private var confirmAt = 0L
    private var copyExpires = 0L
    private var previous: String? = null
    private var sentClipboard = true
    private var preparingImage = false
    private var paste: ((Boolean) -> Unit)? = null
    private val pasteTimeout = Runnable { settlePaste(false) }

    // Session.ready can outlive the confirmed virtual picture and a
    // reconnect can reuse the same Android Exchange. Start closed until a
    // frame from this connection has actually been shown.
    private var shown = false
    private var issued = false
    init { exchange.setContentPermit(null) }

    private fun start() {
        if (trusted) SessionNative.sync(handle, epoch, exchange.syncing)
    }

    fun presented() {
        if (!attached) return
        shown = true
        grant()
    }

    private fun grant() {
        if (!shown || !attached || !s.ready || s.observing) return
        if (issued) {
            // A short revocation can precede a replacement picture while the
            // UI thread is busy. Retire the old FIFO owners before rearming.
            if (exchange.permitted) return
            revoke()
        }
        val serial = SessionNative.exchangePermit(handle, epoch, 0)
        if (serial <= 0) return
        issued = true
        exchange.setContentPermit { SessionNative.exchangePermit(handle, epoch, serial) == serial }
        start()
    }

    private fun revoke() {
        issued = false
        if (batch != null || finder) cancel("canceled")
        write?.let { SessionNative.destination(handle, epoch, it.token, null) }
        write = null
        invalidate()
        SessionNative.exchangePermit(handle, epoch, -1)
        exchange.setContentPermit(null)
    }

    fun hidden() {
        if (!shown || !attached) return
        shown = false
        revoke()
        SessionNative.sync(handle, epoch, false)
    }

    private fun cancelCopy() {
        if (registration != 0L) fire("copyCanceled", JSONObject().put("id", registration))
        registration = 0
        previous = null
    }

    private fun invalidate() {
        revision++
        cancelCopy()
        refill = null
        lastText = null
        SessionNative.invalidate(handle, epoch, true)
        preparingImage = false
        sentClipboard = true
        settlePaste(false)
    }

    private fun request(purpose: Purpose) {
        val until = when (purpose) {
            Purpose.COPY -> copyExpires
            Purpose.FINDER -> now() + 3250
            Purpose.MANUAL -> now() + 3000
            Purpose.AUTO -> now() + PendingTextCopy.WINDOW_MS
        }
        if (!reads.request(purpose, revision, until) && purpose == Purpose.MANUAL) fire("clipError")
    }

    fun beginCopy(id: Long, accepted: Boolean) {
        val elapsed = System.currentTimeMillis() - id
        if (!accepted || !trusted || !exchange.syncing || finder || elapsed !in -16 until PendingTextCopy.WINDOW_MS) {
            fire("copyCanceled", JSONObject().put("id", id))
            return
        }
        val known = lastText
        invalidate()
        previous = known
        registration = id
        confirmAt = now() + 160
        copyExpires = now() + PendingTextCopy.WINDOW_MS - maxOf(0L, elapsed)
        fire("copyStarted", JSONObject().put("id", id))
        val order = revision
        // A change notification may satisfy this earlier. Confirm a reply
        // identical to the previous clipboard only after the fallback delay.
        ui.postDelayed({
            if (revision == order && registration == id && now() < copyExpires &&
                !reads.pending(order, Purpose.COPY)) request(Purpose.COPY)
        }, 160)
        ui.postDelayed({ if (revision == order && registration == id) cancelCopy() }, copyExpires - now())
    }

    fun changed() {
        if (!trusted || !exchange.syncing) return
        when {
            finder -> return
            registration != 0L -> if (!reads.pending(revision)) request(Purpose.COPY)
            automatic && !preparingImage -> if (!reads.pending(revision)) request(Purpose.AUTO)
            else -> lastText = null
        }
    }

    private fun authorize(job: ClipboardReads.Read): Boolean {
        if (job.serial != revision || !trusted) return false
        return when (job.purpose) {
            Purpose.COPY -> registration != 0L && exchange.syncing
            Purpose.FINDER -> finder
            Purpose.MANUAL -> active
            Purpose.AUTO -> automatic && exchange.automaticWriteAllowed()
        }
    }

    fun ambiguous() = reads.ambiguous()

    fun reply(text: String?, tooLarge: Boolean = false) {
        val read = reads.take(text != null || tooLarge) ?: return
        if (text == null || text.length > 262144 || '\u0000' in text) {
            if (tooLarge || read.purpose == Purpose.MANUAL) fire("clipError")
            return
        }
        if (read.purpose == Purpose.FINDER) {
            val paths = text.split('\n').map { it.removeSuffix("\r") }.filter(String::isNotEmpty).distinct()
            if (paths.size !in 1..MAX_RECEIVED_FILES || paths.any { !safePath(it) }) return
            finder = false
            fire("selection", JSONObject().put("paths", JSONArray(paths)))
            return
        }
        val msg = JSONObject().put("text", text)
        when (read.purpose) {
            Purpose.COPY -> {
                if (previous == text && now() < confirmAt) return
                msg.put("copyId", registration)
                registration = 0
                previous = null
            }
            Purpose.AUTO -> if (text == lastText) return
            Purpose.MANUAL -> msg.put("manual", true)
            Purpose.FINDER -> return
        }
        refill = null
        lastText = text
        fire("text", msg)
    }

    private fun local(data: JSONObject) {
        val manual = data.optBoolean("manual")
        if (!active || !manual && !exchange.syncing) return
        invalidate()
        if (data.has("text")) {
            val value = data.getString("text")
            sentClipboard = SessionNative.clipboard(handle, epoch, value, !manual)
            if (sentClipboard) {
                lastText = value
                refill = exchange.textRefillPermit()
            }
            if (!sentClipboard) fire("clipError") else if (manual) fire("clipSent")
            return
        }
        val order = revision
        val token = data.optString("token")
        preparingImage = true
        val ticket = SessionNative.invalidate(handle, epoch, true)
        a.io.execute {
            val ok = runCatching {
                exchange.openInbox(token)?.use {
                    SessionNative.source(handle, epoch, true, ticket, "", "", -1, it, null)
                } == true
            }.getOrDefault(false)
            ui.post {
                if (closed || order != revision) return@post
                preparingImage = false
                sentClipboard = ok
                settlePaste(ok && active)
                if (!ok) fire("clipError") else if (manual) fire("clipSent")
            }
        }
    }

    fun supplyPrevious() {
        val permitted = refill ?: return
        refill = null
        val sent = lastText ?: return
        if (permitted(sent) && automatic) {
            SessionNative.clipboard(handle, epoch, sent, false)
        }
    }

    fun beforePaste(resume: (Boolean) -> Unit) {
        if (!active) return resume(false)
        if (!exchange.syncing) return resume(true)
        if (finder) return resume(false)
        // ClipboardService can already hold a new copy while its listener
        // is still queued behind V. Preserve the normal copy and image fences.
        // With no new local clip, leave an in-flight Mac Cmd+C alone.
        // Polling an empty clipboard here would schedule a retry and eat V.
        if (!exchange.automaticWriteAllowed()) {
            exchange.syncLocal(false)
            if (!exchange.automaticWriteAllowed()) return resume(false)
        }
        if (!preparingImage) return resume(sentClipboard)
        paste = resume
        ui.postDelayed(pasteTimeout, 5000)
    }

    private fun settlePaste(ok: Boolean) {
        ui.removeCallbacks(pasteTimeout)
        val callback = paste
        paste = null
        callback?.invoke(ok)
    }

    private data class Batch(
        val items: JSONArray, val folder: String?, val ticket: Long, var index: Int = 0,
    )
    private var batch: Batch? = null
    private var finder = false
    private var finderSerial = 0
    private fun safePath(path: String) = path.startsWith('/') && path.length <= 1279 &&
        path.none(Char::isISOControl) && path.split('/').none { it == ".." || it == "." } &&
        safeFileName(path.substringAfterLast('/'))

    private fun transfer(data: JSONObject) {
        if (!trusted || batch != null || finder) return fire("transferError")
        if (data.optBoolean("finder")) {
            invalidate()
            finder = true
            val current = ++finderSerial
            if (!SessionNative.keys(handle, epoch, intArrayOf(0xffe9, 0xffeb, 99, -99, -0xffeb, -0xffe9)))
                return cancel("transferError")
            ui.postDelayed({ if (finder && current == finderSerial) request(Purpose.FINDER) }, 260)
            ui.postDelayed({ if (finder && current == finderSerial) cancel("transferError") }, 3500)
            return
        }
        val send = data.optJSONArray("files")
        val items = send ?: data.optJSONArray("paths") ?: return fire("transferError")
        val limit = if (send == null) MAX_RECEIVED_FILES else MAX_PICKED_FILES
        if (items.length() !in 1..limit) return fire("transferError")
        val order = SessionNative.invalidate(handle, epoch, false)
        val job = Batch(items, if (send != null) data.optString("folder") else null, order)
        batch = job
        step(job)
    }

    private fun step(job: Batch) {
        if (!trusted || batch !== job) return
        if (job.index >= job.items.length()) {
            batch = null
            fire("transferred", JSONObject().put("received", job.folder == null))
            return
        }
        if (job.folder == null) {
            val path = job.items.optString(job.index)
            if (!safePath(path)) return cancel("transferError")
            a.io.execute {
                val started = runCatching {
                    SessionNative.download(handle, epoch, job.ticket, path, SessionNative.stage(a))
                }.getOrDefault(false)
                if (!started) ui.post { if (batch === job) cancel("transferError") }
            }
            return
        }
        val item = job.items.optJSONObject(job.index) ?: return cancel("transferError")
        val name = item.optString("name")
        val token = item.optString("token")
        val size = item.optLong("size", -1)
        if (!safeFileName(name) || size !in -1L..134217728L) return cancel("transferError")
        a.io.execute {
            val ok = runCatching {
                exchange.openInbox(token)?.use {
                    val stage = if (size < 0) SessionNative.stage(a) else null
                    SessionNative.source(handle, epoch, false, job.ticket, name, job.folder, size, it, stage)
                } == true
            }.getOrDefault(false)
            if (!ok) ui.post { if (batch === job) cancel("transferError") }
        }
    }

    private fun ticketOf(bytes: ByteArray?) = bytes?.takeIf { it.size == 8 }
        ?.let { java.nio.ByteBuffer.wrap(it).long }

    fun progress(value: Long, ticket: ByteArray?) {
        val job = batch?.takeIf { it.ticket == ticketOf(ticket) } ?: return
        val done = value ushr 32
        val total = value and 0xffffffffL
        fire("progress", JSONObject().put("n", done).put("total", total)
            .put("index", job.index).put("count", job.items.length()))
    }

    fun uploaded(ticket: Long) {
        val job = batch?.takeIf { it.ticket == ticket } ?: return
        if (job.folder != null) step(job.apply { index++ })
    }

    fun transferError(ticket: Long) {
        if (batch?.ticket == ticket) cancel("transferError")
    }

    private data class Pending(val id: Int, val token: Int, val size: Int, val job: Batch?, var phase: Int = 0)
    private var write: Pending? = null
    private var serial = 0

    fun incoming(image: Boolean, meta: Long, label: String, ticket: ByteArray?) {
        val token = (meta ushr 32).toInt()
        if (!image && (batch == null || ticketOf(ticket) != batch?.ticket)) {
            SessionNative.destination(handle, epoch, token, null)
            return
        }
        val size = meta.toInt()
        val read = if (image) reads.take(true) else null
        val job = if (image) null else batch
        val valid = if (image) read != null && active && read.purpose != Purpose.FINDER &&
            (read.purpose == Purpose.MANUAL || !exchange.localCopyPending)
            else job != null && job.folder == null && trusted
        if (!valid || write != null) {
            SessionNative.destination(handle, epoch, token, null)
            if (!image && job != null) cancel("transferError")
            return
        }
        val payload = Pending(++serial, token, size, job)
        write = payload
        val details = JSONObject().put("id", payload.id).put("size", size)
        if (image) {
            cancelCopy()
            lastText = null
            fire("image", details.put("mime", label).put("manual", read?.purpose == Purpose.MANUAL))
        } else fire("file", details.put("name", label))
        ui.postDelayed({ if (write === payload) failWrite(payload) }, 15000)
    }

    private fun failWrite(payload: Pending) {
        write = null
        SessionNative.destination(handle, epoch, payload.token, null)
        fire("discard")
        if (payload.job != null) cancel("transferError") else fire("clipError")
    }

    private fun ack(data: JSONObject) {
        val payload = write ?: return
        if (data.optInt("id") != payload.id) return
        if (!trusted || !data.optBoolean("ok")) return failWrite(payload)
        when (payload.phase++) {
            0 -> exchange.writeNative(payload.id, payload.size) { stream ->
                SessionNative.destination(handle, epoch, payload.token, stream)
            }
            1 -> fire("finish", JSONObject().put("id", payload.id))
            2 -> {
                write = null
                payload.job?.let { step(it.apply { index++ }) }
            }
        }
    }

    private fun cancel(reason: String) {
        finder = false
        finderSerial++
        SessionNative.invalidate(handle, epoch, false)
        batch = null
        write?.takeIf { it.job != null }?.let {
            write = null
            SessionNative.destination(handle, epoch, it.token, null)
            fire("discard")
        }
        fire(reason)
    }

    fun command(name: String, data: JSONObject) {
        when (name) {
            "observe" -> if (s.observing) revoke() else grant()
            "sync" -> {
                invalidate()
                start()
            }
            "ack" -> ack(data)
            "remote" -> if (active && !finder) { invalidate(); request(Purpose.MANUAL) }
            "local" -> if (!finder) local(data)
            "transfer" -> transfer(data)
            "cancel" -> cancel("canceled")
        }
    }

    override fun close() {
        if (closed) return
        revoke()
        closed = true
        reads.clear()
        ui.removeCallbacksAndMessages(null)
    }
}
