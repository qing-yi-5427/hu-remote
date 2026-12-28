package top.qyvega.hu

/** One explicit foreground Mac copy. All state stays on the activity thread.
 * The user can switch apps before its reply. Never write on a blind timer
 * or replace a newer local clipboard. The reply window starts at keydown. */
internal class PendingTextCopy {
    private var id = 0L
    private var replyBy = 0L
    private var deferred = false
    private val deadline get() = if (deferred) replyBy + RETURN_MS - WINDOW_MS else replyBy
    // Null means the request can no longer publish. -1 is an empty clip
    // observed while the same window continuously held input focus.
    private var baseline: Long? = null
    private var text: String? = null
    private var dispatched = false
    val awaitingTextWrite get() = text != null
    fun active(now: Long) = id > 0 && now < deadline
    fun awaitingDispatch(now: Long) = active(now) && !dispatched

    fun begin(request: Long, timestamp: Long, now: Long) {
        cancel()
        if (request <= 0 || timestamp == Long.MIN_VALUE) return
        id = request
        baseline = timestamp
        replyBy = now + WINDOW_MS
    }

    // A renderer acknowledgement cannot create, extend or rebase a copy.
    fun confirm(request: Long, now: Long) {
        if (request == id && active(now)) dispatched = true
    }

    fun focusLost(lockedByDefault: Boolean) {
        // Android reports both an empty and an inaccessible clipboard as
        // null. Only a known timestamp can prove it survived a window switch.
        if (lockedByDefault || baseline == -1L) discard()
    }

    fun reply(request: Long, value: String, now: Long, waitForFocus: Boolean = false): Boolean {
        if (!dispatched || baseline == null || request != id || !active(now) || text != null ||
            value.length > 262144 || '\u0000' in value) return false
        if (waitForFocus && baseline == -1L) {
            discard()
            return false
        }
        text = value
        // Only a reply already received on time can wait for a slow app
        // transition. No new read is authorized. Require a known local clip
        // so an empty/withheld description can't grant a delayed write.
        deferred = waitForFocus
        return true
    }

    fun remaining(now: Long) = (deadline - now).coerceAtLeast(0L)

    fun take(timestamp: Long, now: Long): String? {
        val expected = baseline ?: return null
        // A description can be unavailable during a focus transition. A
        // missing previous clipboard must never count as a matching baseline.
        if (now<deadline && timestamp == -1L && expected >= 0) return null
        if (now>=deadline || timestamp!=expected) {
            discard()
            return null
        }
        val result=text ?: return null
        cancel()
        return result
    }

    // A superseded copy still guards against queued, untagged automatic
    // replies until the original request deadline, never the longer return window.
    fun discard() {
        // Keep key ordering even after a newer local change vetoes the reply.
        baseline=null
        text=null
        deferred=false
    }

    fun cancel(request: Long = id) {
        if (request!=id) return
        discard()
        dispatched=false
        id=0L
        replyBy=0L
    }

    companion object {
        const val WINDOW_MS = 1800L
        const val RETURN_MS = 8000L
    }
}
