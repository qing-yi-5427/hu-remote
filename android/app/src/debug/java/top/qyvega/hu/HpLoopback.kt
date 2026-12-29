package top.qyvega.hu

import android.os.SystemClock
import org.json.JSONArray
import org.json.JSONObject
import top.qyvega.hu.media.MediaLifetime
import java.io.Closeable
import java.io.DataInputStream
import java.io.File
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.Socket
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

/**
 * Debug-only HP peer adapter. adb reverse supports TCP only. Carry encrypted
 * test datagrams through it, then exercise the production UDP receiver on
 * loopback and carry its signed RTCP back to the local Python test peer.
 */
object HpLoopback {
    const val REPORT = "hp-loopback.json"
    private const val SETTLE_MS = 2200L
    private val sinkCounters = listOf("submitted", "referenceOnly", "skippedBeforeDecode", "catchUps", "supersededOutputs",
        "audioDeliveryGaps", "videoDeliveryGaps", "submitGaps")
    private val relayCounters = listOf("audioRejected", "videoRejected", "rejectedOtherPort",
        "configurations", "relayCommits", "audioBatches", "videoBatches", "singleVideoBatches",
        "audioReceiveGaps", "videoReceiveGaps", "audioReceiveGapsBlocked", "videoReceiveGapsBlocked")
    private val minimum = mapOf("commits" to 30, "audioFrames" to 60, "videoPackets" to 31,
        "audioPackets" to 60, "feedback" to 10, "batches" to 1)

    @JvmStatic
    fun start(activity: MainActivity) = startCycles(activity, 1)

    @JvmStatic
    @JvmOverloads
    fun startCycles(activity: MainActivity, count: Int, runNumber: Int = 0, windows: Int = 1,
                    size: String = "1920x1080") {
        require(size in listOf("1920x1080", "2728x1818", "3408x2272", "3840x2160"))
        require(count in 1..20 && windows in 1..12)
        require(runNumber >= 0)
        val result = activity.filesDir.resolve(REPORT)
        check(!result.exists() || result.delete())
        val tmp = result.resolveSibling("$REPORT.part")
        check(!tmp.exists() || tmp.delete())
        val completed = JSONArray()
        fun advance() {
            runOne(activity, windows, size) { sample ->
                sample.put("cycle", completed.length() + 1)
                completed.put(sample)
                if (!sample.has("error") && completed.length() < count) {
                    // A process crash on a later reconnect must not erase
                    // earlier diagnostics. This path never signals success.
                    tmp.appendText(JSONObject().put("runNumber", runNumber)
                        .put("sample", sample).toString() + "\n")
                    advance()
                } else {
                    // No partial success report if the process dies during a
                    // later teardown. Keep the single-run report compatible.
                    val report = if (count == 1) sample else JSONObject(sample.toString())
                        .put("requestedCycles", count).put("cycles", completed)
                    tmp.writeText(report.put("runNumber", runNumber).put("pid", android.os.Process.myPid()).toString())
                    if (!tmp.renameTo(result)) tmp.delete()
                }
            }
        }
        advance()
    }

    // Poll snapshots, never packet data. Network totals arrive asynchronously
    // and may describe an earlier poll, so include their age and sample number.
    private class Progress {
        private val events = mutableListOf<JSONObject>()
        private val anchors = mutableSetOf<JSONObject>()
        private var previous: JSONObject? = null
        private var renderer = ""
        private var switches = 0
        private var resets = 0
        private var rejected = 0L
        private var relayErrors = 0L
        private var audioErrors = 0L
        var overflow = false
            private set
        private val generations = listOf("hpGeneration", "reofferGeneration", "sinkGeneration", "audioGeneration",
            "videoChanges", "audioChanges")
        private val counters = listOf("pictures", "commits", "decoded", "updates", "videoPackets", "audioPackets",
            "audioFrames", "feedback", "batches", "rejected", "relayErrors", "audioErrors")
        private val fields = generations + counters + sinkCounters + relayCounters + listOf("elapsedPollMs", "streaming", "reoffering", "renderer",
            "rendererConfirmed", "sampleVisible", "processingQueueSize", "oldestQueuedAgeMs", "pendingCommits",
            "peakBatchFeedUs", "peakBatchFlushUs", "peakBatchChannel", "peakBatchAccepted",
            "audioBurstHits", "videoBurstHits",
            "audioReceiveGapPeakUs", "videoReceiveGapPeakUs",
            "audioDeliveryGapPeakUs", "videoDeliveryGapPeakUs", "submitGapPeakUs",
            "audioQueuePeakBytes", "videoQueuePeakBytes",
            "relaySample", "relayAgeMs", "peakBatchUs", "peakFlushUs", "receiveRetries", "assemblyStalls")

        val clean get() = rejected == 0L && relayErrors == 0L && audioErrors == 0L

        fun observe(current: JSONObject): Boolean {
            rejected = maxOf(rejected, current.optLong("rejected"))
            relayErrors = maxOf(relayErrors, current.optLong("relayErrors"))
            audioErrors = maxOf(audioErrors, current.optLong("audioErrors"))
            val output = current.optString("renderer")
            val changed = output.isNotEmpty() && output != renderer
            if (changed) {
                if (renderer.isNotEmpty()) switches++
                renderer = output
            }
            val old = previous
            val valid = old != null && !changed && old.optBoolean("streaming") && current.optBoolean("streaming") &&
                old.optBoolean("sampleVisible") && current.optBoolean("sampleVisible") &&
                !old.optBoolean("reoffering") && !current.optBoolean("reoffering") &&
                generations.all { old.has(it) && old.optLong(it) == current.optLong(it, -1) } &&
                counters.none { old.has(it) && current.has(it) && current.optLong(it) < old.optLong(it) }
            // Bound long runs without dropping renderer transitions, window
            // starts or evidence of progress before a reoffer.
            if (events.size == 80) {
                val discard = events.indexOfFirst { it !in anchors }
                if (discard < 0) {
                    overflow = true
                    return false
                }
                events.removeAt(discard)
            }
            val point = JSONObject().put("deltaValid", valid)
            for (key in fields) if (current.has(key)) point.put(key, current.opt(key))
            events.add(point)
            if (changed || (current.optBoolean("streaming") && current.optLong("commits") > 0 &&
                    (old == null || !old.optBoolean("streaming") || old.optLong("commits") == 0L ||
                        old.optInt("sinkGeneration") != current.optInt("sinkGeneration")))) anchors.add(point)
            previous = current
            return valid
        }

        fun startWindow() { anchors.add(events.last()) }
        fun invalidate() { resets++ }

        fun verifyTail(last: JSONObject, tail: JSONObject) {
            val continuous = observe(tail)
            val after = tail.optLong("relayRequestedAt", -1) - last.getLong("at")
            last.put("finalRelaySample", tail.getLong("relaySample")).put("finalRelayAfterMs", after)
            val failed = last.getJSONArray("failed")
            if (!continuous || after < 0 || overflow) failed.put("media-stats")
            // Preserve all reject evidence without adding port-mismatch subsets
            // to the total again. Keep rate and presentation endpoints fixed.
            val required = listOf("rejected", "relayErrors", "audioErrors")
            for (key in required + listOf("audioRejected", "videoRejected", "rejectedOtherPort")) {
                if (key !in required && !last.has(key) && !tail.has(key)) continue
                val count = tail.optLong(key, -1)
                if (count != 0L) failed.put(key)
                val previous = last.optLong(key)
                if (count > previous && last.has(key + "Delta"))
                    last.put(key + "Delta", last.getLong(key + "Delta") + count - previous)
                if (count >= 0) last.put(key, maxOf(previous, count))
            }
        }

        fun record(result: JSONObject) {
            result.put("observations", JSONArray(events)).put("rendererSwitches", switches).put("invalidWindows", resets)
                .put("maxRejected", rejected).put("maxRelayErrors", relayErrors).put("maxAudioErrors", audioErrors)
                .put("sampleValid", result.has("sampleMs"))
        }
    }

    internal fun lifetime() = with(MediaLifetime) {
        mapOf("avcStarts" to avcStarts.get(), "avcEnds" to avcEnds.get(),
            "audioStarts" to audioStarts.get(), "audioEnds" to audioEnds.get(),
            "finalUnderruns" to finalUnderruns.get(), "releaseErrors" to releaseErrors.get(),
            "trackErrors" to trackErrors.get(), "trackReopens" to trackReopens.get(),
            "codecErrors" to codecErrors.get(), "surfaceLosses" to surfaceLosses.get())
    }

    // Run off the UI thread after teardown. Never export thread names, file
    // paths, socket addresses or a process-wide error from a previous cycle.
    internal fun audit(before: Map<String, Int>, link: Link): JSONObject {
        val tasks = File("/proc/self/task").listFiles()
        val media = setOf("Hu AVC", "Hu Video", "Hu AAC", "Hu audio", "hu-relay", "hu-udp", "hu-present", "hu-media", "hu-hevc")
        val names = tasks?.mapNotNull { runCatching { it.resolve("comm").readText().trim() }.getOrNull() }
        val portsFree = runCatching {
            val local = InetAddress.getByName("127.0.0.1")
            DatagramSocket(5900, local).use { DatagramSocket(5901, local).use { true } }
        }.getOrDefault(false)
        val result = JSONObject().put("threads", tasks?.size ?: -1)
            .put("fds", File("/proc/self/fd").list()?.size ?: -1)
            .put("mediaThreads", names?.takeIf { it.isNotEmpty() }?.count { it in media } ?: -1)
            .put("portsFree", portsFree).put("linkWorkers", link.workers.get())
            .put("nativeHeap", android.os.Debug.getNativeHeapAllocatedSize())
        lifetime().forEach { (key, n) -> result.put(key, n - before.getValue(key)) }
        if (result.getInt("codecErrors") > 0) result.put("lastCodecError", MediaLifetime.lastCodecError.get())
        return result
    }

    private fun runOne(activity: MainActivity, windows: Int, size: String, complete: (JSONObject) -> Unit) {
        val before = lifetime()
        val samples = JSONArray()
        val profile = Profile(host="127.0.0.1", port=15910, user="fixture",
            mode="highperf", resolution="$size@1", codec="h264")
        val link = Link()
        var testSession: RemoteSession? = null
        val finished = AtomicBoolean()
        val started = SystemClock.elapsedRealtime()
        var readyAt = 0L
        var peakPollRoundTripMs = -1L
        var maxPollGapMs = 0L
        var previousPoll = 0L
        var baseline: JSONObject? = null
        var sampleStartNs = 0L
        var last = JSONObject().put("stage", "opening")
        val progress = Progress()

        fun finish(error: String?) {
            if (!finished.compareAndSet(false, true)) return
            activity.main.removeCallbacksAndMessages(finished)
            progress.record(last)
            last.put("windows", samples).put("maxPollGapMs", maxPollGapMs)
            last.put("tunnelVideo", link.videoSummary())
            if (peakPollRoundTripMs >= 0) last.put("peakPollRoundTripMs", peakPollRoundTripMs)
            if (error != null) last.put("error", error)
            // Let the profile callback return before detaching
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
                    if (activity.io.isShutdown) {
                        if (!last.has("error")) last.put("error", "activity-unavailable")
                        complete(last.put("released", false))
                        return@postDelayed
                    }
                    activity.io.execute {
                        val resources = runCatching { audit(before, link) }.getOrElse { JSONObject() }
                        val released = resources.optBoolean("portsFree") &&
                            listOf("mediaThreads", "linkWorkers", "releaseErrors").all { resources.getInt(it) == 0 } &&
                            listOf("avc", "audio").all { name ->
                                val starts = resources.getInt(name + "Starts")
                                starts > 0 && starts == resources.getInt(name + "Ends")
                            }
                        activity.main.post {
                            last.put("resources", resources).put("released", released)
                            if (!released && !last.has("error")) last.put("error", "resource-release")
                            complete(last)
                        }
                    }
                }, SETTLE_MS)
            }
        }

        val poll = object : Runnable {
            override fun run() {
                if (finished.get()) return
                val now = SystemClock.elapsedRealtime()
                if (previousPoll != 0L) maxPollGapMs = maxOf(maxPollGapMs, now - previousPoll)
                previousPoll = now
                val s = testSession
                if (s == null || activity.session !== s || activity.isDestroyed) return finish("session-ended")
                if (s.web != null) {
                    if (s.ready && readyAt == 0L) readyAt = SystemClock.elapsedRealtime()
                    val sentAt = if (s.ready) SystemClock.elapsedRealtime() else null
                    val (submittedNs, sampleVideo) = link.videoSnapshot()
                    val tail = samples.length() == windows
                    readHpStats(s, tail) { value ->
                        if (finished.get()) return@readHpStats
                        // Includes the viewer callback and return to the main
                        // thread. Excludes polling cadence and JSON parsing.
                        val returnedAt = SystemClock.elapsedRealtime()
                        if (sentAt != null) peakPollRoundTripMs = maxOf(peakPollRoundTripMs, returnedAt - sentAt)
                        val observed = runCatching { JSONObject(value) }.getOrElse {
                            JSONObject().put("stage","viewer").put("ready",s.ready)
                        }
                        observed.put("elapsedPollMs", returnedAt - started)
                        // Keep the last picture window fixed while its trailing POST completes.
                        // Multiple JS evaluations may already be in flight on a busy WebView.
                        if (samples.length() == windows) {
                            if (observed.optString("stage") == "stats-failed")
                                return@readHpStats finish("media-stats")
                            val serial = observed.optLong("relaySample")
                            if (serial <= last.getLong("relaySample")) return@readHpStats
                            progress.verifyTail(last, observed)
                            samples.put(windows - 1, JSONObject(last.toString()))
                            val valid = last.getJSONArray("failed").length() == 0
                            return@readHpStats finish(if (valid) null else "media-verification")
                        }
                        last = observed
                        if (!progress.observe(last) && baseline != null) {
                            // A decoder or audio sink can restart from zero. A new
                            // five-second window never erases a previous rejection.
                            progress.invalidate()
                            baseline = null
                        }
                        if (progress.overflow) return@readHpStats finish("observation-limit")
                        if (last.optString("stage")=="import-failed") return@readHpStats finish("import")
                        if (last.optString("stage")=="stats-failed") return@readHpStats finish("media-stats")
                        if (!s.ready || !last.optBoolean("streaming") || !last.optBoolean("sampleVisible") ||
                            last.optBoolean("reoffering") ||
                            !last.has("rejected") || !last.has("relayErrors")) return@readHpStats
                        val initial = baseline
                        if (initial == null) {
                            if (SystemClock.elapsedRealtime() - readyAt > 1700 && last.optInt("commits") > 0) {
                                progress.startWindow()
                                baseline = last
                                sampleStartNs = link.beginVideoWindow()
                            }
                            return@readHpStats
                        }
                        val elapsed = last.optLong("at") - initial.optLong("at")
                        if (elapsed < 5000) return@readHpStats
                        last.put("sampleMs", elapsed).put("sampleStartMs", initial.getLong("elapsedPollMs"))
                        // Device-monotonic inner bounds for SurfaceFlinger. Kept
                        // only in the debug file, never in exported tablet reports.
                        last.put("sampleStartNs", sampleStartNs).put("sampleEndNs", submittedNs)
                        // A queued WebView poll can belong to an older window.
                        if (sampleVideo != null && sampleVideo.startNs == sampleStartNs && submittedNs > sampleStartNs) {
                            last.put("sampleTunnelVideo", sampleVideo.report(submittedNs))
                        }
                        fun increase(field: String) = last.optLong(field) - initial.optLong(field)
                        for (field in listOf("pictures","decoded","commits","audioFrames","updates")) {
                            last.put(field+"Hz", 10000L * increase(field) / elapsed / 10.0)
                        }
                        for (field in sinkCounters + relayCounters) {
                            if (initial.has(field) && last.has(field) && increase(field) >= 0)
                                last.put(field + "Delta", increase(field))
                        }
                        if (initial.optLong("audioUnderruns", -1) >= 0 && last.optLong("audioUnderruns", -1) >= 0) {
                            last.put("initialUnderruns", initial.getLong("audioUnderruns"))
                                .put("underrunsDelta", increase("audioUnderruns"))
                        }
                        // A frozen stream may still have a large cumulative
                        // count from warm-up. Require progress in the sample.
                        val failed = JSONArray()
                        for (key in listOf("streaming", "encrypted", "virtual", "nativeSrtp", "audioRunning"))
                            if (!last.optBoolean(key)) failed.put(key)
                        for ((key, required) in minimum) {
                            val delta = increase(key)
                            last.put(key + "Delta", delta)
                            if (initial.optLong(key, -1) < 0 || delta < required) failed.put(key)
                        }
                        for (key in listOf("rejected", "relayErrors", "audioErrors"))
                            if (last.optLong(key, -1) != 0L) failed.put(key)
                        for (key in listOf("audioRejected", "videoRejected"))
                            if (last.has(key) && last.optLong(key, -1) != 0L) failed.put(key)
                        if (increase("relaySample") <= 0 || last.optLong("relayAgeMs", elapsed) >= elapsed)
                            failed.put("media-stats")
                        if (last.optString("decoder") != "MediaCodec") failed.put("decoder")
                        if (last.optString("audioOutput") != "AudioTrack") failed.put("audioOutput")
                        if (!progress.clean) failed.put("prior-errors")
                        last.put("failed", failed).put("window", samples.length() + 1).put("sampleValid", true)
                        // The top-level summary retains the last window for
                        // existing callers. Avoid a circular JSON reference.
                        samples.put(JSONObject(last.toString()))
                        if (failed.length() > 0) finish("media-verification")
                        else if (samples.length() == windows) {
                            activity.main.removeCallbacks(this)
                            activity.main.postDelayed(this, finished, 30)
                        } else {
                            progress.startWindow()
                            baseline = last
                            sampleStartNs = link.beginVideoWindow()
                        }
                    }
                }
                if (!finished.get()) activity.main.postDelayed(this, finished, 350)
            }
        }

        activity.main.postDelayed({ finish("timeout") }, finished, 26_000L + 7_000L * (windows - 1))
        link.workers.incrementAndGet()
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
                link.workers.decrementAndGet()
            }
        }
    }

    // Arrival means a complete TCP datagram read, before forwarding to UDP.
    // Only intervals with both endpoints inside the window count. The whole
    // cycle includes intentional silence and reoffers from its first packet.
    internal data class VideoGaps(
        var startNs: Long = 0L, var previousNs: Long = 0L, var packets: Int = 0,
        var peakNs: Long = 0L, var gapsGe25ms: Int = 0, var gapsGt50ms: Int = 0
    ) {
        fun add(now: Long) {
            if (packets > 0) {
                val gap = now - previousNs
                if (gap >= 25_000_000L) gapsGe25ms++
                if (gap > 50_000_000L) gapsGt50ms++
                peakNs = maxOf(peakNs, gap)
            } else if (startNs == 0L) startNs = now
            previousNs = now
            packets++
        }

        fun report(endNs: Long): JSONObject {
            val result = JSONObject().put("packets", packets).put("gapsGe25ms", gapsGe25ms).put("gapsGt50ms", gapsGt50ms)
            if (packets > 1) result.put("peakGapUs", peakNs / 1000.0)
            val elapsed = endNs - startNs
            if (startNs != 0L && elapsed > 0) {
                result.put("durationMs", elapsed / 1_000_000.0)
                    .put("packetsPerSecond", packets * 1_000_000_000L / elapsed)
            }
            return result
        }
    }

    internal class Link : Closeable {
        val workers = AtomicInteger()
        private val local = InetAddress.getByName("127.0.0.1")
        private val socket = Socket()
        private val channels = arrayOfNulls<DatagramSocket>(2)
        private lateinit var stream: DataInputStream
        private val video = VideoGaps()
        private var sample: VideoGaps? = null

        // Keep poll snapshots and packet timestamps on the same side of
        // each boundary. No per-packet allocation, history or payload access.
        @Synchronized private fun videoArrived() {
            val now = System.nanoTime()
            video.add(now)
            sample?.add(now)
        }

        @Synchronized fun beginVideoWindow(): Long {
            val start = System.nanoTime()
            sample = VideoGaps(start)
            return start
        }

        @Synchronized fun videoSnapshot() = System.nanoTime() to sample?.copy()

        @Synchronized fun videoSummary() = video.report(System.nanoTime())

        fun connect(port: Int = 15911) {
            require(port == 15911 || port == 15935)
            socket.connect(InetSocketAddress(local, port), 4000)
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
                workers.incrementAndGet()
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
                    } finally {
                        workers.decrementAndGet()
                    }
                }
            }
            while (!socket.isClosed) {
                val ch = stream.readUnsignedByte()
                val n = stream.readUnsignedShort()
                check(ch in 0..1 && n in 22..1500)
                stream.readFully(incoming.data, 0, n)
                if (ch == 1) videoArrived()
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
}
