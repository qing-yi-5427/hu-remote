package top.qyvega.hu

/** Compiled only into the isolated target, so JNI uses the application's class loader. */
object ResizeClock {
    init {
        check(BuildConfig.DEBUG && BuildConfig.APPLICATION_ID in setOf(
            "top.qyvega.hu.nativeqa.resizeclock.debug", "top.qyvega.hu.nativeqa.resizeclock.candidate.debug"
        ))
        System.loadLibrary("hurelay")
    }

    @JvmStatic external fun begin(): Boolean
    @JvmStatic external fun take(values: LongArray): Boolean
}
