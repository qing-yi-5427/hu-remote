package top.qyvega.hu

import android.content.Context
import org.json.JSONObject
import java.io.Closeable
import java.io.IOException
import java.util.concurrent.atomic.AtomicBoolean

/** A single session route, created off the UI thread, bound to the original Mac identity. */
class Relay private constructor(internal val handle: RelayHandle) : Closeable {
    private val closed = AtomicBoolean()

    /** One-shot decision from the native dialer. Never infer it from a viewer
     * error, a timeout callback, a closed socket or an authentication result. */
    fun claimSshFallback(): Boolean = !closed.get() && RelayNative.claimSshFallback(handle)

    override fun close() {
        if (closed.compareAndSet(false, true)) RelayNative.close(handle)
    }

    companion object {
        private fun identityDir(context: Context) =
            context.noBackupFilesDir.resolve("trusted-macs").absolutePath

        /** sshPort, when present, is the *local* port of a verified SSH tunnel. */
        @Throws(IOException::class)
        fun start(
            context: Context,
            host: String,
            port: Int = 5900,
            fallbackHost: String? = null,
            fallbackPort: Int = port,
            sshPort: Int? = null,
            resolvedHost: String? = null,
            allowSshFallback: Boolean = false
        ): Relay {
            val config = JSONObject()
                .put("identityDir", identityDir(context))
                .put("host", host.trim())
                .put("port", port)
                .put("sshPort", sshPort)
            if (sshPort == null) {
                if (allowSshFallback) config.put("allowSshFallback", true)
                if (!fallbackHost.isNullOrBlank()) {
                    config.put("fallbackHost", fallbackHost.trim())
                        .put("fallbackPort", fallbackPort)
                }
                if (!resolvedHost.isNullOrBlank()) config.put("resolvedHost", resolvedHost.trim())
            }
            return Relay(RelayNative.start(config.toString()))
        }

        @Throws(IOException::class)
        fun forget(context: Context, host: String, port: Int = 5900) {
            RelayNative.forget(identityDir(context), host.trim(), port)
        }
    }
}
