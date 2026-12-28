package top.qyvega.hu

internal fun configureTestAudio(software: Boolean, startMs: Int = 100) {
    require(startMs in 40..100 && startMs % 20 == 0)
    require(startMs == 100 || android.os.Build.VERSION.SDK_INT >= 31)
    top.qyvega.hu.media.AacPlayback.testStartMs = startMs
    top.qyvega.hu.media.AacPlayback.forceSoftware = software
}

internal fun readHpStats(session: RemoteSession, @Suppress("UNUSED_PARAMETER") tail: Boolean, reply: (String) -> Unit) {
    val viewer = session.web?.pipe?.target as? Viewer ?: return
    reply(viewer.mediaSnapshot().toString())
}
