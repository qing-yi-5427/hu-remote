package top.qyvega.hu

/** One listener per connection epoch. Frame pixels stay in the native mailbox. */
internal interface NativeEvents {
    fun frame()
    fun media(generation: Long, kind: Int, first: Int, second: Int, third: Int, words: IntArray?)
    fun event(kind: Int, number: Long, text: String?, bytes: ByteArray?)
}

/** Typed entry points. The long is a process-local token rather than a pointer.
 * Calls from late UI, decoder and GL callbacks must also match the epoch. */
internal object SessionNative {
    init { System.loadLibrary("hurelay") }

    external fun run(handle: Long, epoch: Int, settings: String, secret: ByteArray, events: NativeEvents): Int
    /** Null stops. Otherwise [next attempt, delay in ms]. Absent times are -1. */
    external fun reconnectPlan(virtual: Boolean, dialFailed: Boolean, firstPicture: Boolean,
                               attempts: Int, sincePreviousMs: Long, displayedMs: Long): IntArray?
    external fun displaySize(resolution: String, width: Int, height: Int, density: Double,
                             screenWidth: Int, screenHeight: Int, level: Int, previous: Long): Long
    external fun adaptiveLevel(handle: Long, epoch: Int, generation: Long, original: Long): Int
    external fun feedback(handle: Long, epoch: Int, generation: Long, kind: Int, token: Int, a: Int, b: Int)
    external fun fill(handle: Long, epoch: Int, generation: Long, token: Int, buffer: java.nio.ByteBuffer?, completedAudio: Int): Int
    external fun hasHevc(): Boolean
    external fun openHevc(width: Int, height: Int): Boolean
    external fun decodeHevc(token: Int, input: java.nio.ByteBuffer, size: Int, image: IntArray): Int
    external fun startHevc(width: Int, height: Int, signal: Runnable): Boolean
    external fun queueHevc(handle: Long, epoch: Int, generation: Long, token: Int, size: Int,
                           input: java.nio.ByteBuffer?): Boolean
    external fun pollHevc(image: IntArray): Int
    external fun resolveHevc(image: IntArray?)
    external fun closeHevc()
    external fun decodeEld(handle: Long, epoch: Int, generation: Long, token: Int, pcm: ByteArray): Int
    external fun hpRequestedDisplay(handle: Long, epoch: Int): Long
    external fun resize(handle: Long, epoch: Int, width: Int, height: Int, scale: Int): Boolean
    external fun videoVisible(handle: Long, epoch: Int, visible: Boolean)
    external fun refresh(handle: Long, epoch: Int): Boolean
    external fun observe(handle: Long, epoch: Int, on: Boolean): Boolean
    /** Null reads the last preset. "auto" restores the connected route's recommendation. */
    external fun standardQuality(handle: Long, epoch: Int, request: String?): String?
    external fun monitorChoice(handle: Long, epoch: Int): String?
    external fun selectDisplay(handle: Long, epoch: Int, id: Long): Boolean
    external fun updates(handle: Long, epoch: Int): Long
    external fun upload(handle: Long, epoch: Int, textures: IntArray, limit: Int, stride: Boolean, previous: Long): Long
    external fun isDesktop(handle: Long, epoch: Int): Boolean
    external fun writable(handle: Long, epoch: Int): Boolean
    external fun confirmTyping(handle: Long, epoch: Int): Long
    external fun confirmedText(handle: Long, epoch: Int, serial: Long, value: ByteArray): Boolean
    external fun keys(handle: Long, epoch: Int, edges: IntArray): Boolean
    external fun pointer(handle: Long, epoch: Int, x: Int, y: Int, buttons: Int): Boolean
    external fun scroll(handle: Long, epoch: Int, x: Int, y: Int, dx: Float, dy: Float): Boolean
    external fun magnify(handle: Long, epoch: Int, x: Int, y: Int, phase: Int, ratio: Double): Boolean
    external fun sync(handle: Long, epoch: Int, enabled: Boolean): Boolean
    external fun requestText(handle: Long, epoch: Int): Boolean
    /** Only the app supplies staging names. Rust opens exclusively and
     * unlinks before writing a byte. Never use any component from the peer. */
    fun stage(context: android.content.Context): String = context.cacheDir
        .resolve("hu-stage-" + java.util.UUID.randomUUID()).absolutePath
    external fun source(handle: Long, epoch: Int, image: Boolean, ticket: Long, name: String,
                        folder: String, expected: Long, input: java.io.InputStream, stage: String?): Boolean
    /** 0 issues a permit, -1 revokes it, a positive serial only checks validity. */
    external fun exchangePermit(handle: Long, epoch: Int, serial: Long): Long
    external fun invalidate(handle: Long, epoch: Int, image: Boolean): Long
    external fun destination(handle: Long, epoch: Int, token: Int, output: java.io.OutputStream?): Boolean
    external fun download(handle: Long, epoch: Int, ticket: Long, path: String, stage: String): Boolean
    external fun clipboard(handle: Long, epoch: Int, text: String, automatic: Boolean): Boolean
}
