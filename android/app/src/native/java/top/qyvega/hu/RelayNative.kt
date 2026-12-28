package top.qyvega.hu

typealias RelayHandle = Long

/** Opaque session ids, scoped to this process. They never encode native pointers. */
internal object RelayNative {
    init { System.loadLibrary("hurelay") }

    external fun start(config: String): Long
    external fun claimSshFallback(handle: Long): Boolean
    external fun close(handle: Long)
    external fun forget(directory: String, host: String, port: Int)
}
