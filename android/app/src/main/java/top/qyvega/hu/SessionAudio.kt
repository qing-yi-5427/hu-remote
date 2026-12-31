package top.qyvega.hu

/** The session outlives its players. Background silence must not change the user's mute toggle. */
internal class SessionAudio(
    muteOnConnect: Boolean = false,
    resumeMuted: Boolean? = null,
    private val applyMuted: (Boolean) -> Unit,
) {
    var muted = resumeMuted ?: muteOnConnect
        set(value) {
            field = value
            sync()
        }
    private var backgroundMuted = false

    val playbackMuted get() = muted || backgroundMuted

    fun sync() = applyMuted(playbackMuted)

    fun background(allowed: Boolean) {
        backgroundMuted = !allowed
        if (backgroundMuted) sync()
    }

    fun resume(ready: Boolean) {
        backgroundMuted = false
        if (ready) sync()
    }
}
