package top.qyvega.hu

import android.os.SystemClock
import org.json.JSONArray
import org.json.JSONObject
import java.io.Closeable
import java.io.DataInputStream
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.Socket
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Debug-only HP peer adapter. adb reverse supports TCP only. Carry encrypted
 * test datagrams through it, then exercise the production UDP receiver on
 * loopback and carry its signed RTCP back to the local Python test peer.
 */
object HpLoopback {
    const val REPORT = "hp-loopback.json"
    private const val SETTLE_MS = 2200L

    @JvmStatic
    fun start(activity: MainActivity) = startCycles(activity, 1)

    @JvmStatic
    fun startCycles(activity: MainActivity, count: Int) {
        require(count in 1..20)
        val result = activity.filesDir.resolve(REPORT)
        result.delete()
        val tmp = result.resolveSibling("$REPORT.part")
        tmp.delete()
        val completed = JSONArray()
        fun advance() {
            runOne(activity) { sample ->
                completed.put(sample)
                if (!sample.has("error") && completed.length() < count) {
                    advance()
                } else {
                    // No partial success report if the process dies during a
                    // later teardown. Keep the single-run report compatible.
                    val report = if (count == 1) sample else JSONObject(sample.toString())
                        .put("requestedCycles", count).put("cycles", completed)
                    tmp.writeText(report.toString())
                    if (!tmp.renameTo(result)) tmp.delete()
                }
            }
        }
        advance()
    }

    private fun runOne(activity: MainActivity, complete: (JSONObject) -> Unit) {
        val profile = Profile(host="127.0.0.1", port=15910, user="fixture",
            mode="highperf", resolution="1920x1080@1", codec="h264")
        val link = Link()
        var testSession: RemoteSession? = null
        val finished = AtomicBoolean()
        val started = SystemClock.elapsedRealtime()
        var readyAt = 0L
        var baseline: JSONObject? = null
        var last = JSONObject().put("stage", "opening")

        fun finish(error: String?) {
            if (!finished.compareAndSet(false, true)) return
            activity.main.removeCallbacksAndMessages(finished)
            if (error != null) last.put("error", error)
            // Let Chromium return from evaluateJavascript before detaching
            // the WebView. Also catch delayed renderer/process teardown faults
            // by waiting after end() before reporting or opening a new session.
            activity.main.post {
                val s = testSession
                if (s != null && activity.session === s) s.end()
                else if (!last.has("error")) last.put("error", "session-ended")
                val ended = SystemClock.elapsedRealtime()
                link.close()
                activity.main.postDelayed({
                    val now = SystemClock.elapsedRealtime()
                    last.put("elapsedMs", now - started).put("settledMs", now - ended)
                    if (!last.has("error") && (activity.isDestroyed || activity.isFinishing ||
                            !activity.foreground || activity.session != null)) {
                        last.put("error", "activity-unavailable")
                    }
                    complete(last)
                }, SETTLE_MS)
            }
        }

        val poll = object : Runnable {
            override fun run() {
                if (finished.get()) return
                val s = testSession
                if (s == null || activity.session !== s || activity.isDestroyed) return finish("session-ended")
                if (s.web != null) {
                    if (s.ready && readyAt == 0L) readyAt = SystemClock.elapsedRealtime()
                    s.web?.evaluateJavascript(INSTALL) { value ->
                        if (finished.get()) return@evaluateJavascript
                        last = runCatching { JSONObject(value) }.getOrElse {
                            JSONObject().put("stage","javascript").put("ready",s.ready)
                        }
                        if (last.optString("stage")=="import-failed") return@evaluateJavascript finish("import")
                        if (!s.ready || !last.optBoolean("streaming")) return@evaluateJavascript
                        val initial = baseline
                        if (initial == null) {
                            if (SystemClock.elapsedRealtime() - readyAt > 1700 && last.optInt("commits") > 0)
                                baseline = last
                            return@evaluateJavascript
                        }
                        val elapsed = last.optLong("at") - initial.optLong("at")
                        if (elapsed < 5000) return@evaluateJavascript
                        last.put("sampleMs", elapsed)
                        fun increase(field: String) = last.optLong(field) - initial.optLong(field)
                        for (field in listOf("pictures","decoded","commits","audioFrames","updates")) {
                            last.put(field+"Hz", 10000L * increase(field) / elapsed / 10.0)
                        }
                        // A frozen stream may still have a large cumulative
                        // count from warm-up. Require progress in the sample.
                        val passed = last.optBoolean("streaming") && last.optBoolean("encrypted") &&
                            last.optBoolean("virtual") && last.optBoolean("nativeSrtp") &&
                            increase("commits") >= 30 && increase("audioFrames") >= 60 &&
                            increase("videoPackets") > 30 && increase("audioPackets") >= 60 &&
                            increase("feedback") >= 10 && last.optInt("rejected") == 0 &&
                            last.optInt("relayErrors") == 0 && increase("batches") > 0 &&
                            last.optInt("audioErrors") == 0 && last.optBoolean("audioRunning")
                        finish(if (passed) null else "media-verification")
                    }
                }
                if (!finished.get()) activity.main.postDelayed(this, finished, 350)
            }
        }

        activity.main.postDelayed({ finish("timeout") }, finished, 26_000)
        activity.io.execute {
            try {
                link.connect()
                Relay.forget(activity, profile.host, profile.port)
                activity.main.post {
                    if (finished.get()) return@post
                    if (!activity.foreground || activity.session != null) return@post finish("activity-unavailable")
                    // Exchange latches this value at creation. Keep the real
                    // clipboard out of the test, then restore the preference.
                    val previous = activity.prefs.flag("sync", true)
                    activity.prefs.set("sync", false)
                    try {
                        activity.open(profile, Login("fixture-pass"))
                    } finally {
                        activity.prefs.set("sync", previous)
                    }
                    testSession = activity.session
                    activity.main.post(poll)
                }
                link.pump(activity)
            } catch (_: Exception) {
                activity.main.post { finish("media-link") }
            } finally {
                link.close()
            }
        }
    }

    private class Link : Closeable {
        private val local = InetAddress.getByName("127.0.0.1")
        private val socket = Socket()
        private val channels = arrayOfNulls<DatagramSocket>(2)
        private lateinit var stream: DataInputStream

        fun connect() {
            socket.connect(InetSocketAddress(local, 15911), 4000)
            socket.soTimeout = 8000
            socket.tcpNoDelay = true
            stream = DataInputStream(socket.getInputStream().buffered(65536))
            val handshake = "HUHP/1".toByteArray() + ByteArray(4)
            repeat(2) { ch ->
                val udp = DatagramSocket(0, local)
                channels[ch] = udp
                udp.connect(local, 5900 + ch)
                handshake[6 + ch*2] = (udp.localPort ushr 8).toByte()
                handshake[7 + ch*2] = udp.localPort.toByte()
            }
            socket.getOutputStream().write(handshake)
            val answer = ByteArray(6).also { stream.readFully(it) }
            check(answer.contentEquals("READY\n".toByteArray()))
            socket.soTimeout = 20_000
        }

        fun pump(activity: MainActivity) {
            val output = socket.getOutputStream()
            val incoming = DatagramPacket(ByteArray(1500), 1500)
            channels.forEachIndexed { channel, source ->
                val udp = requireNotNull(source)
                activity.io.execute {
                    val bytes = ByteArray(4099)
                    bytes[0] = channel.toByte()
                    val packet = DatagramPacket(bytes, 3, 4096)
                    try {
                        while (!udp.isClosed) {
                            packet.length = 4096
                            udp.receive(packet)
                            if (packet.length == 0) continue
                            bytes[1] = (packet.length ushr 8).toByte()
                            bytes[2] = packet.length.toByte()
                            synchronized(output) { output.write(bytes, 0, packet.length + 3) }
                        }
                    } catch (_: Exception) {
                        close()
                    }
                }
            }
            while (!socket.isClosed) {
                val ch = stream.readUnsignedByte()
                val n = stream.readUnsignedShort()
                check(ch in 0..1 && n in 22..1500)
                stream.readFully(incoming.data, 0, n)
                incoming.length = n
                // DatagramSocket.send can set a connected packet's address
                // and port on first use. Reset both when switching channels.
                incoming.address = local
                incoming.port = 5900 + ch
                channels[ch]!!.send(incoming)
            }
        }

        override fun close() {
            channels.forEach { it?.close() }
            runCatching { socket.close() }
        }
    }

    private const val INSTALL = """
        (() => {
        if (window.huHpRead) return window.huHpRead();
        if (!location.href.startsWith('http://127.0.0.1:')) return {stage:'document'};
        window.huHpRead = () => ({stage:'importing'});
        const moduleUrl = new URL('noVNC/app/ui.js', location.href).href;
        import(moduleUrl).then(({default:UI}) => {
            let network = {}, pending = false;
            window.huHpRead = () => {
                if (!pending) {
                    pending = true;
                    void fetch('media-stats', {method:'POST'}).then(r=>r.json()).then(v=>network=v)
                        .catch(() => {}).finally(() => pending = false);
                }
                const r = UI.rfb, h = r?._ardHp, p = h?._sink?.stats, a = h?._audio;
                if (!h || !p) return {stage:'waiting', hasRfb:!!r, hasMedia:!!h};
                return {
                    stage:'measuring',
                    at:Math.round(performance.now()), streaming:h.state==='streaming',
                    encrypted:!!r._ardEncryptionEnabled, virtual:r._ardReportedVirtual===true,
                    nativeSrtp:h._ws?.protocol==='ard-media-native-v2',
                    width:h.video?.width, height:h.video?.height, stripes:h.video?.stripes,
                    decoder:p.decoder, renderer:p.renderer, decoded:p.decoded, commits:p.commits,
                    dropped:p.dropped, updates:p.surfaceUpdates ?? p.paintedRefreshes,
                    surfaceP95Ms:p.surfaceP95Ms, pictures:h.stats.pictures,
                    inputP95Ms:p.inputP95Ms, submitToCommitP95Ms:p.submitToCommitP95Ms,
                    audioQueueMs:a?._sink?.playbackStats?.queuedMs,
                    audioWorkerMs:a?._sink?.playbackStats?.workerMs,
                    audioStartupTrimMs:a?._sink?.playbackStats?.startupTrimMs,
                    audioClockAdjustedMs:a?._sink?.playbackStats?.clockAdjustedMs,
                    audioCorrecting:a?._sink?.playbackStats?.correcting,
                    audioUnderruns:a?._sink?.playbackStats?.underruns,
                    audioDroppedSamples:a?._sink?.playbackStats?.droppedSamples,
                    videoPackets:h.stats.videoPackets, audioPackets:h.stats.audioPackets,
                    audioFrames:a?.stats.frames, audioConcealed:a?.stats.concealed,
                    audioRunning:!!a?._sink?.running, audioErrors:a?._decoder?.stats?.errors,
                    batches:network.batches, feedback:network.feedbackReports, rejected:network.rejected,
                    relayErrors:network.errors, peakBatchPackets:network.peakBatchPackets,
                    peakBatchUs:network.peakBatchUs, peakFlushUs:network.peakFlushUs
                };
            };
        }).catch(() => { window.huHpRead = () => ({stage:'import-failed'}); });
        return {stage:'requested'};
        })()
    """
}
