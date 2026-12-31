package top.qyvega.hu

object DebugViewer {
    @JvmStatic fun run(activity: MainActivity, mode: String) {
        when (mode) {
            "hp" -> HpLoopback.start(activity)
            "hp3" -> HpLoopback.startCycles(activity, 3)
            "bench","bench2728","bench3408" -> {
                val query = when(mode) {
                    "bench2728" -> "?size=2728x1818"
                    "bench3408" -> "?size=3408x2272"
                    else -> ""
                }
                activity.open(Profile(host="127.0.0.1",port=15900),Login(),"media-test.html"+query)
            }
        }
    }
}
