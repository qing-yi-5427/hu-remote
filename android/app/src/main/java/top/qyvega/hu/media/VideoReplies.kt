package top.qyvega.hu.media

/**
 * One stream and one WebView generation per instance. Post the first event
 * immediately. Only events already available when the UI picks up that job
 * share its IPC. Placement, surface reports, startup and errors are barriers.
 */
internal class VideoReplies(
    private val id: Int,
    private val enqueue: (Runnable) -> Unit,
    private val deliver: (String) -> Unit,
) {
    private var pending: Batch? = null

    @Synchronized
    fun post(message: String) {
        val line = "$id $message"
        if (!message.startsWith("2 ") && !message.startsWith("3 ") && !message.startsWith("13 ")) {
            pending = null
            enqueue(Runnable { deliver(line) })
            return
        }
        val current = pending
        if (current == null) {
            val first = Batch(line)
            pending = first
            enqueue(first)
        } else {
            current.append(line)
            if (current.count == 8) pending = null
        }
    }

    private inner class Batch(private val first: String) : Runnable {
        private var lines: StringBuilder? = null
        var count = 1

        fun append(line: String) {
            val builder = lines ?: StringBuilder(first).also { lines = it }
            builder.append('\n').append(line)
            ++count
        }

        override fun run() {
            synchronized(this@VideoReplies) {
                if (pending === this) pending = null
            }
            // A detached batch is immutable. Do not hold the lock across IPC.
            deliver(lines?.toString() ?: first)
        }
    }
}
