package top.qyvega.hu

object DebugViewer {
    @JvmStatic fun run(activity: MainActivity, mode: String) {
        if (mode == "virtual") activity.open(
            Profile(host="127.0.0.1", port=15900, mode="virtual", user="fixture"), Login("fixture-pass")
        )
    }
}
