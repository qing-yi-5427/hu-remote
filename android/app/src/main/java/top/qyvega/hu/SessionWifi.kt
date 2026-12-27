package top.qyvega.hu

import android.app.KeyguardManager
import android.content.Context
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.net.wifi.WifiManager
import android.os.PowerManager

/** One per RemoteSession. All transitions happen on the UI thread. */
internal class SessionWifi(
    private val wifiAndUnlocked: () -> Boolean,
    private val acquire: () -> AutoCloseable?
) : AutoCloseable {
    private var held: AutoCloseable? = null
    private var unavailable = false
    private var closed = false

    fun sync(connected: Boolean, interactive: Boolean, report: Map<String, Any>?) {
        if (closed || unavailable) return
        val codec = report?.get("codec")
        if (!connected || !interactive || report?.get("encrypted") != true ||
            (codec != "h264" && codec != "hevc")) return pause()
        val usable = try { wifiAndUnlocked() } catch (_: RuntimeException) { false }
        if (!usable) return pause()
        if (held != null) return
        held = try { acquire() } catch (_: RuntimeException) { null }
        // Unsupported or denied. Avoid repeated attempts on every stats tick.
        unavailable = held == null
    }

    fun pause() {
        if (!unavailable) release()
    }

    private fun release() {
        val lock = held ?: return
        // A retained lock while unavailable means pause already tried once.
        val firstAttempt = !unavailable
        held = null
        unavailable = true // Block reentrant release and acquisition during the platform call.
        when {
            tryRelease(lock) -> unavailable = false
            !closed -> held = lock // Reserve the only retry for teardown.
            firstAttempt -> tryRelease(lock)
        }
    }

    private fun tryRelease(lock: AutoCloseable): Boolean = try {
        lock.close()
        true
    } catch (_: Exception) {
        false
    }

    override fun close() {
        if (closed) return
        closed = true
        release()
    }

    companion object {
        fun forContext(context: Context): SessionWifi {
            val app = context.applicationContext
            return SessionWifi(
                wifiAndUnlocked = {
                    val cm = app.getSystemService(ConnectivityManager::class.java)
                    val caps = cm?.getNetworkCapabilities(cm.activeNetwork)
                    caps?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true &&
                        app.getSystemService(PowerManager::class.java)?.isInteractive == true &&
                        app.getSystemService(KeyguardManager::class.java)?.isKeyguardLocked == false
                },
                acquire = {
                    val wifi = app.getSystemService(WifiManager::class.java)
                    wifi?.createWifiLock(WifiManager.WIFI_MODE_FULL_LOW_LATENCY, "Hu:HP")?.let { lock ->
                        lock.setReferenceCounted(false)
                        lock.acquire()
                        if (lock.isHeld) AutoCloseable { if (lock.isHeld) lock.release() } else null
                    }
                }
            )
        }
    }
}
