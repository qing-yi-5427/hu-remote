package top.qyvega.hu

object DebugViewer {
    @JvmStatic fun run(activity: MainActivity, mode: String) {
        if (mode == "hp") HpLoopback.start(activity)
        if (mode == "hp3") HpLoopback.startCycles(activity, 3)
        if (mode == "virtual") activity.open(
            Profile(host="127.0.0.1", port=15900, mode="virtual", user="fixture"), Login("fixture-pass")
        )
    }
}
