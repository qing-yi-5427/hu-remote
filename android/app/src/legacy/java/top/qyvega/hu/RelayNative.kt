package top.qyvega.hu

typealias RelayHandle = String

internal val Relay.baseUrl get() = handle

internal object RelayNative {
    init {
        System.loadLibrary("hurelay")
    }

    external fun start(config: String): String
    external fun claimSshFallback(baseUrl: String): Boolean
    external fun close(baseUrl: String)
    external fun forget(directory: String, host: String, port: Int)
}
