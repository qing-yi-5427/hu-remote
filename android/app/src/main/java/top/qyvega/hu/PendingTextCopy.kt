package top.qyvega.hu

/** One explicit foreground Mac copy. All state stays on the activity thread.
 * The user can switch apps before its reply. Never write on a blind timer
 * or replace a newer local clipboard. Keep the same window as desktop 0.2.34. */
internal class PendingTextCopy {
    private var id = 0L
    private var deadline = 0L
    private var baseline = 0L
    private var text: String? = null

    fun begin(request: Long, timestamp: Long, now: Long) {
        cancel()
        if (request <= 0 || timestamp == Long.MIN_VALUE) return
        id = request
        baseline = timestamp
        deadline = now + WINDOW_MS
    }

    fun reply(request: Long, value: String, now: Long) {
        if (request == id && request>0 && now<deadline && text==null &&
            value.length<=262144 && '\u0000' !in value) text=value
    }

    fun take(timestamp: Long, now: Long): String? {
        if (id==0L) return null
        if (now>=deadline || timestamp!=baseline) {
            cancel()
            return null
        }
        val result=text ?: return null
        cancel()
        return result
    }

    fun cancel(request: Long = id) {
        if (request!=id) return
        id=0L
        text=null
        deadline=0
        baseline=0
    }

    companion object { const val WINDOW_MS=1800L }
}
