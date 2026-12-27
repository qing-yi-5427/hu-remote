package top.qyvega.hu.media

import java.util.concurrent.atomic.AtomicInteger

/** Process totals. The debug loopback samples deltas without retaining media or session IDs. */
internal object MediaLifetime {
    val avcStarts = AtomicInteger()
    val audioStarts = AtomicInteger()
    val avcEnds = AtomicInteger()
    val audioEnds = AtomicInteger()
    val releaseErrors = AtomicInteger()
    val codecErrors = AtomicInteger()
    val lastCodecError = AtomicInteger()
    val trackErrors = AtomicInteger()
    val finalUnderruns = AtomicInteger()
    val trackReopens = AtomicInteger()
    val surfaceLosses = AtomicInteger()

    inline fun release(action: () -> Unit) {
        try { action() } catch (_: RuntimeException) { releaseErrors.incrementAndGet() }
    }

    // EGL also reports failures by returning false. Do not count teardown of
    // resources that were never acquired during a partial initialization.
    inline fun releaseEgl(owned: Boolean = true, action: () -> Boolean) {
        if (owned) release { if (!action()) releaseErrors.incrementAndGet() }
    }

    // Constructor failures occur before AndroidMedia can register the instance for reset().
    inline fun <T> initialize(rollback: () -> Unit, create: () -> T): T =
        try { create() } catch (failure: RuntimeException) {
            release(rollback)
            throw failure
        }
}

/** A SurfaceHolder lends its surface. A TextureView lends only its texture,
 * so the decoder owns the Surface wrapper and must also release rejected starts. */
internal class DecoderSurface<T : Any>(private val dispose: ((T) -> Unit)?) {
    private var active: T? = null

    fun take(value: T, closed: Boolean): Boolean {
        if (closed || active != null) {
            if (value !== active) reject(value)
            return false
        }
        active = value
        return true
    }

    // May run on the UI thread when the worker refuses a post. Never touch active here.
    fun reject(value: T) {
        if (dispose != null) MediaLifetime.release { dispose.invoke(value) }
    }

    fun close() {
        val value = active ?: return
        active = null
        reject(value)
    }
}
