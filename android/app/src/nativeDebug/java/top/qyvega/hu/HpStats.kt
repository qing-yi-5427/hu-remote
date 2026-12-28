package top.qyvega.hu

internal fun readHpStats(session: RemoteSession, @Suppress("UNUSED_PARAMETER") tail: Boolean, reply: (String) -> Unit) {
    val viewer = session.web?.pipe?.target as? Viewer ?: return
    reply(viewer.mediaSnapshot().toString())
}
