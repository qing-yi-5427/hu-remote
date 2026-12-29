package top.qyvega.hu

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.ext.SdkExtensions
import android.util.Base64
import com.jcraft.jsch.HostKey
import com.jcraft.jsch.HostKeyRepository
import com.jcraft.jsch.JSch
import com.jcraft.jsch.Session
import com.jcraft.jsch.UserInfo
import java.io.Closeable
import java.io.IOException
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.Inet4Address
import java.net.Inet6Address
import java.net.InetAddress
import java.security.MessageDigest
import java.util.ArrayDeque

data class Nearby(val service: String, val ip: String, val port: Int)

internal enum class DiscoveryState { SEARCHING, EMPTY, OFFLINE, UNAVAILABLE }

/** Keep the first usable address of each family. A link-local IPv6 literal
 * without an interface cannot identify a destination on a multi-homed tablet. */
internal fun preferredServiceAddress(all: List<InetAddress>): String? = all.asSequence()
    .filterNot { it.isAnyLocalAddress || it.isLoopbackAddress || it.isMulticastAddress }
    .filterNot { it is Inet6Address && it.isLinkLocalAddress && it.scopeId == 0 }
    .minByOrNull { when {
        it is Inet4Address -> 0
        !it.isLinkLocalAddress -> 1
        else -> 2
    } }?.hostAddress

/** The picker owns this observer. Never reuse IPs from the previous network. */
internal class Discovery(context: Context, private val update: (List<Nearby>,DiscoveryState) -> Unit) : Closeable {
    private val app=context.applicationContext
    private val cm=app.getSystemService(ConnectivityManager::class.java)
    private val main=Handler(Looper.getMainLooper())
    private var closed=false
    private var watching=false
    private val local = mutableSetOf<Network>()
    private var scanning = emptySet<Network>()
    private var scan:NsdScan?=null
    private var retries=0
    private val retry=Runnable { refresh(reset=false) }
    private val listener=object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(new:Network) {
            if (!closed && local.add(new) && new !in scanning) refresh()
        }
        override fun onLost(old:Network) {
            local.remove(old)
            if (!closed && old in scanning) refresh()
        }
    }
    fun start() {
        // A local Wi-Fi network may have no Internet while mobile data or a
        // VPN owns the default route. Observe LANs without changing routing.
        val request=NetworkRequest.Builder().addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
            .addTransportType(NetworkCapabilities.TRANSPORT_ETHERNET).build()
        watching=runCatching { cm.registerNetworkCallback(request,listener,main) }.isSuccess
        refresh()
    }
    fun refresh(reset:Boolean=true) {
        if (closed) return
        main.removeCallbacks(retry)
        if (reset) retries=0
        scan?.close()
        scan=null
        val active=cm.activeNetwork
        val caps=cm.getNetworkCapabilities(active)
        scanning=local.toSet()
        if (active!=null && caps!=null && (caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ||
                caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET))) scanning=scanning+active
        if (scanning.isEmpty()) {
            update(emptyList(),DiscoveryState.OFFLINE)
            return
        }
        update(emptyList(),DiscoveryState.SEARCHING)
        val current=NsdScan(app, {
            update(it,if (it.isEmpty()) DiscoveryState.EMPTY else DiscoveryState.SEARCHING)
        }) {
            update(emptyList(),DiscoveryState.UNAVAILABLE)
            if (!closed && retries++<3) main.postDelayed(retry,5000)
        }
        scan=current
        current.start()
    }
    override fun close() {
        closed=true
        main.removeCallbacks(retry)
        if (watching) runCatching { cm.unregisterNetworkCallback(listener) }
        local.clear()
        scanning=emptySet()
        scan?.close()
        scan=null
    }
}

/** Android 11 NSD can resolve only one discovered service at a time. */
@Suppress("DEPRECATION")
private class NsdScan(context: Context, update: (List<Nearby>) -> Unit, private val failed:()->Unit) : Closeable {
    private val nsd = context.getSystemService(NsdManager::class.java)
    // Android manages multicast reception for foreground discovery from T
    // extension 7. On older releases hold a lock only while the picker scans.
    private val multicast = if (Build.VERSION.SDK_INT < 33 ||
        SdkExtensions.getExtensionVersion(Build.VERSION_CODES.TIRAMISU) < 7)
        runCatching { context.applicationContext.getSystemService(WifiManager::class.java)
            ?.createMulticastLock("Hu:Discovery") }.getOrNull() else null
    private var closed = false
    private val listener = DiscoveryResults(update, { close(); failed() }) { info, callback ->
        nsd.resolveService(info, callback)
    }

    fun start() {
        listener.start()
        runCatching { multicast?.acquire() }
        runCatching { nsd.discoverServices("_rfb._tcp.", NsdManager.PROTOCOL_DNS_SD, listener) }
            .onFailure { close(); failed() }
    }

    override fun close() {
        if (closed) return
        closed = true
        listener.close()
        runCatching { nsd.stopServiceDiscovery(listener) }
        runCatching { if (multicast?.isHeld == true) multicast.release() }
    }
}

/** Serialize NSD lookups on the main thread. Each announcement supersedes
 * any pending result or retry for the same name. */
@Suppress("DEPRECATION")
internal class DiscoveryResults(
    private val update: (List<Nearby>) -> Unit,
    private val failed: () -> Unit,
    private val resolve: (NsdServiceInfo, NsdManager.ResolveListener) -> Unit
) : NsdManager.DiscoveryListener, Closeable {
    private val main = Handler(Looper.getMainLooper())
    private class Lookup(val service: NsdServiceInfo, var retried: Boolean = false)
    private val queue = ArrayDeque<String>()
    private val live = mutableMapOf<String, Lookup>()
    private val found = mutableMapOf<String, Nearby>()
    private var busy = false
    private var closed = false
    private val noResults = Runnable { if (!closed && found.isEmpty()) update(emptyList()) }
    private fun emit() {
        main.removeCallbacks(noResults)
        update(found.values.sortedBy { it.service })
    }

    fun start() { main.postDelayed(noResults, 6000) }

    override fun onDiscoveryStarted(type: String) = Unit
    override fun onDiscoveryStopped(type: String) = Unit
    override fun onStartDiscoveryFailed(type: String, code: Int) { main.post { if (!closed) failed() } }
    override fun onStopDiscoveryFailed(type: String, code: Int) = Unit
    override fun onServiceLost(info: NsdServiceInfo) {
        main.post {
            if (closed) return@post
            live.remove(info.serviceName)
            queue.remove(info.serviceName)
            if (found.remove(info.serviceName) != null) emit()
        }
    }
    override fun onServiceFound(info: NsdServiceInfo) {
        main.post {
            val name = info.serviceName
            if (closed || name.isNullOrBlank() || (live.size >= 128 && name !in live)) return@post
            live[name] = Lookup(info)
            if (name !in queue) queue.add(name)
            next()
        }
    }

    private fun next() {
        if (busy || closed) return
        val name = queue.poll() ?: return
        val lookup = live.getValue(name)
        busy = true
        val resolver = object : NsdManager.ResolveListener {
            override fun onResolveFailed(info: NsdServiceInfo, code: Int) {
                main.post {
                    // An older resolution may still be winding down after a refresh.
                    // Try this announcement once more, without delaying other Macs.
                    if (live[name] === lookup && !lookup.retried) {
                        lookup.retried = true
                        main.postDelayed({
                            if (live[name] === lookup) { queue.add(name); next() }
                        }, 750)
                    }
                    busy = false
                    next()
                }
            }
            override fun onServiceResolved(info: NsdServiceInfo) {
                main.post {
                    val ip = preferredServiceAddress(if (Build.VERSION.SDK_INT >= 34) info.hostAddresses
                        else listOfNotNull(info.host))
                    if (live[name] === lookup && !ip.isNullOrBlank() && info.port in 1..65535) {
                        val device = Nearby(name, ip, info.port)
                        if (found.put(name, device) != device) emit()
                    }
                    busy = false
                    next()
                }
            }
        }
        runCatching { resolve(lookup.service, resolver) }
            .onFailure { resolver.onResolveFailed(lookup.service, 0) }
    }

    override fun close() {
        closed = true
        main.removeCallbacksAndMessages(null)
        queue.clear()
        live.clear()
        found.clear()
    }
}

fun wake(address: String) {
    val data = wakePacket(address)
    DatagramSocket().use {
        it.broadcast = true
        val target = InetAddress.getByName("255.255.255.255")
        repeat(3) { _ -> it.send(DatagramPacket(data, data.size, target, 9)) }
    }
}

class UnknownKey(val fingerprint: String) : IOException()
class ChangedKey : IOException()

/** Key exchange must finish before the SSH library can send authentication data.
 * Reject the first connection; reconnect only after the displayed fingerprint is approved. */
private class Pins(private val trusted: String?) : HostKeyRepository {
    var rejected: IOException? = null
    override fun check(host: String, key: ByteArray): Int {
        val fingerprint = "SHA256:" + Base64.encodeToString(MessageDigest.getInstance("SHA-256").digest(key),
            Base64.NO_WRAP or Base64.NO_PADDING)
        if (trusted == fingerprint) return HostKeyRepository.OK
        rejected = if (trusted == null) UnknownKey(fingerprint) else ChangedKey()
        return HostKeyRepository.CHANGED
    }
    override fun add(hostkey: HostKey, ui: UserInfo?) = Unit
    override fun remove(host: String?, type: String?) = Unit
    override fun remove(host: String?, type: String?, key: ByteArray?) = Unit
    override fun getKnownHostsRepositoryID() = "Hu"
    override fun getHostKey() = emptyArray<HostKey>()
    override fun getHostKey(host: String?, type: String?) = emptyArray<HostKey>()
}

class Tunnel private constructor(private val js: JSch, private val session: Session, val port: Int) : Closeable {
    val isConnected: Boolean get() = session.isConnected

    override fun close() {
        session.disconnect()
        js.removeAllIdentity()
    }

    companion object {
        private fun name(p: Profile) = "[${p.tunnelHost.lowercase()}]:${p.sshPort}"
        @Synchronized
        fun trust(context: Context, p: Profile, fingerprint: String?) {
            val store = context.getSharedPreferences("ssh", Context.MODE_PRIVATE)
            val key = name(p)
            // A stale first-contact prompt cannot replace a pin accepted in
            // another connection. Only the explicit reset passes null.
            if (fingerprint != null) {
                val current = store.getString(key, null)
                if (current != null && current != fingerprint) throw ChangedKey()
            }
            check(store.edit().putString(key, fingerprint).commit())
        }

        fun open(context: Context, p: Profile, login: Login): Tunnel {
            val pins = Pins(context.getSharedPreferences("ssh", Context.MODE_PRIVATE).getString(name(p), null))
            val js = JSch()
            js.hostKeyRepository = pins
            val session = js.getSession(p.tunnelUser, p.tunnelHost, p.sshPort)
            try {
                session.setConfig("StrictHostKeyChecking", "yes")
                session.setConfig("HashKnownHosts", "no")
                if (login.privateKey != null) {
                    session.setConfig("PreferredAuthentications", "publickey")
                    val key = login.privateKey.clone()
                    val phrase = login.passphrase.takeIf { it.isNotEmpty() }?.toByteArray()
                    try { js.addIdentity("hu", key, null, phrase) }
                    finally { key.fill(0); phrase?.fill(0) }
                } else {
                    session.setConfig("PreferredAuthentications", "password")
                    // JSch copies this buffer into its own session storage.
                    val password = login.password.toByteArray()
                    try { session.setPassword(password) }
                    finally { password.fill(0) }
                }
                session.serverAliveInterval = 15_000
                session.serverAliveCountMax = 3
                session.connect(12_000)
                return Tunnel(js, session, session.setPortForwardingL("127.0.0.1", 0, "127.0.0.1", p.port))
            } catch (e: Exception) {
                session.disconnect()
                js.removeAllIdentity()
                throw pins.rejected ?: e
            }
        }
    }
}
