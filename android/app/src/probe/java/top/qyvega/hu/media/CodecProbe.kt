package top.qyvega.hu.media

import android.app.Activity
import android.app.Instrumentation
import android.app.KeyguardManager
import android.content.pm.PackageManager
import android.os.BatteryManager
import android.os.Build
import android.os.Bundle
import android.os.PowerManager
import android.os.SystemClock
import org.json.JSONObject
import top.qyvega.hu.BuildConfig
import top.qyvega.hu.SessionNative
import java.io.DataInputStream
import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicInteger
import kotlin.math.ceil

/** Self-instrumenting diagnostic APK. Only synthetic local packets and surfaces.
 * Real devices must remain locked and non-interactive throughout the sample. */
class CodecProbe : Instrumentation() {
    private var mode = ""
    private var stage = "start"
    private var wallStart = 0L
    private val result = JSONObject()
    private val emulator = Build.HARDWARE in listOf("goldfish", "ranchu")
    private val power by lazy { targetContext.getSystemService(PowerManager::class.java) }
    private val lock by lazy { targetContext.getSystemService(KeyguardManager::class.java) }
    private var checked = 0L

    override fun onCreate(arguments: Bundle?) {
        mode = arguments?.getString("case").orEmpty()
        start()
    }

    private fun guard(force: Boolean = false) {
        val now = SystemClock.elapsedRealtime()
        if (emulator || (!force && now - checked < 50)) return
        checked = now
        if (power.isInteractive || !lock.isKeyguardLocked ||
            power.currentThermalStatus >= PowerManager.THERMAL_STATUS_MODERATE) {
            stage = "device-active-or-warm"
            error("Stop")
        }
    }

    @Suppress("DEPRECATION")
    private fun verifyIsolation() {
        val name = targetContext.packageName
        check(BuildConfig.DEBUG && name == "top.qyvega.hu.nativeqa.probe.debug")
        val info = targetContext.packageManager.getPackageInfo(name,
            PackageManager.GET_PERMISSIONS or PackageManager.GET_ACTIVITIES or PackageManager.GET_SERVICES or
                PackageManager.GET_RECEIVERS or PackageManager.GET_PROVIDERS)
        check(info.requestedPermissions.isNullOrEmpty() && info.activities.isNullOrEmpty() &&
            info.receivers.isNullOrEmpty() && info.providers.isNullOrEmpty() && info.services.isNullOrEmpty())
        guard(true)
        if (!emulator) {
            val battery = targetContext.getSystemService(BatteryManager::class.java)
            check(battery.getIntProperty(BatteryManager.BATTERY_PROPERTY_CAPACITY) in 30..100)
        }
        result.put("api", Build.VERSION.SDK_INT).put("emulator", emulator)
            .put("is64Bit", android.os.Process.is64Bit())
    }

    override fun onStart() {
        val ok = runCatching {
            stage = "isolation"
            verifyIsolation()
            stage = "jni"
            System.loadLibrary("huaac")
            val logical = SessionNative.displaySize("1920x1080@1", 1920, 1080, 1.0, 1920, 1080, 0, 0)
            check(logical == ((1920L shl 24) or (1080L shl 8) or 1L))
            result.put("jni", true)
            guard(true)
            wallStart = SystemClock.elapsedRealtime()
            stage = "select"
            when (mode) {
                "audio", "audio-clean", "audio-bursts", "audio-restart" -> audio()
                "1080" -> video(1920, 1080, 1)
                "p3" -> video(1920, 1080, 1, true)
                "stripes" -> video(1920, 1080, 4)
                "tablet" -> video(3408, 2272, 1)
                "tablet4" -> video(3408, 2272, 4)
                "uhd" -> video(3840, 2160, 1)
                "uhd4" -> video(3840, 2160, 4)
                "matrix-legacy", "matrix-avc", "matrix-hevc420", "matrix-hevc444", "matrix-planes" -> {
                    stage = "matrix"
                    MatrixProbe(mode, targetContext.assets, result) { guard() }.run()
                }
                "hevc420" -> video(1920, 1080, 4, hevc = 420)
                "hardware444" -> video(1920, 1080, 4, hevc = 444)
                "hardware444-uhd" -> video(3840, 2160, 4, hevc = 444)
                "inline444-p3", "parallel444-p3", "planes444-p3" -> video(640, 384, 4, hevc = 444)
                "hevc444", "inline444", "parallel444", "planes444" -> video(1920, 1080, 4, hevc = 444)
                "hevc-uhd", "inline444-uhd", "parallel444-uhd", "planes444-uhd" -> video(3840, 2160, 4, hevc = 444)
                else -> error("Unsupported mode")
            }
            guard(true)
            stage = "done"
        }.isSuccess
        // Restrict results to sample counters and fixed stage labels. Never
        // include device names, package listings, exceptions or adb arguments.
        if (wallStart != 0L) result.put("elapsedMs",SystemClock.elapsedRealtime()-wallStart)
        result.put("stage", stage).put("passed", ok)
        finish(if (ok) Activity.RESULT_OK else Activity.RESULT_CANCELED, Bundle().apply {
            putString("huProbe", result.toString())
        })
    }

    private fun audio() {
        stage = "audio"
        val silence = byteArrayOf(0, 0x68, 0x34, 0)
        val count = AtomicInteger()
        val errors = AtomicInteger()
        val gaps = when (mode) {
            "audio-clean" -> emptyMap()
            "audio-bursts" -> mapOf(17 to 2, 32 to 1, 40 to 1, 71 to 4, 109 to 50)
            else -> mapOf(40 to 1)
        }
        val concealed = gaps.values.sum().toLong()
        val sink = object : PcmOutput {
            override fun pcm(packet: ByteArray) {
                if (packet.size != PcmClock.HEADER + 480 * 2 * 2) errors.incrementAndGet()
                count.incrementAndGet()
            }
            override fun mute(value: Boolean) = Unit
            override fun flush() = Unit
            override fun close() = Unit
        }
        var injected = false
        AacPlayback(targetContext, { token, input, _ ->
            if (mode == "audio-restart" && token == -40 && input != null && !injected) {
                injected = true
                error("Synthetic input loss")
            }
            input?.put(silence)
            silence.size
        }, { if (it.startsWith("5 ")) errors.incrementAndGet() }, { errors.incrementAndGet() },
            audio = sink).use { decoder ->
            repeat(150) {
                guard()
                decoder.submit(-1-it, (gaps[it] ?: 0) * PcmClock.SAMPLES, silence.size)
                SystemClock.sleep(10)
            }
            val wait = SystemClock.elapsedRealtime()
            while (decoder.decoded < 150L && errors.get() == 0 && SystemClock.elapsedRealtime()-wait < 500) {
                guard()
                SystemClock.sleep(2)
            }
            result.put("hardware", decoder.hardware).put("decoded", decoder.decoded)
                .put("concealed", decoder.silenceFrames).put("pcmFrames", count.get())
                .put("audioErrors", errors.get()).put("dropped", decoder.dropped)
                .put("audioFailure",decoder.lastCodecFailure).put("audioRestarts",decoder.restarts)
            if (mode == "audio-restart") check(injected && decoder.restarts > 0 && decoder.decoded == 150L)
            check(decoder.backend == "MediaCodec" && errors.get() == 0 && decoder.decoded == 150L &&
                decoder.dropped == 0L && decoder.silenceFrames == concealed && count.get().toLong() == decoder.decoded + concealed)
        }
    }

    private fun video(w: Int, h: Int, stripes: Int, p3: Boolean = stripes > 1, hevc: Int = 0) {
        stage = "asset"
        val type = if (stripes == 4) "stripes" else if (p3) "p3" else "full"
        val suffix = if (w == 1920) "" else "-$w" + "x$h"
        val fixture = if (hevc == 0) "media-$type$suffix.bin" else "media-hevc$hevc-${w}x$h.bin"
        if (hevc != 0) result.put("hevc", hevc)
        val units = targetContext.assets.open(fixture).use {
            val input = DataInputStream(it.buffered())
            List(60 * stripes) {
                ByteArray(input.readInt().also { n -> check(n in 1..4_194_304) }).also { input.readFully(it) }
            }.also { check(input.read() == -1) }
        }
        guard(true)
        result.put("width", w).put("height", h).put("stripes", stripes)
        val error = AtomicInteger()
        val hardware = AtomicInteger(-1)
        val lowLatency = AtomicInteger()
        val commits = AtomicInteger()
        val submitNs = LongArray(370)
        val commitNs = LongArray(submitNs.size)
        val decoded = AtomicInteger()
        lateinit var decoder: VideoDecoder
        val verifyP3 = mode.endsWith("-p3")
        val metadata = AtomicInteger()
        val compatibility = AtomicInteger()
        val parallel = AtomicInteger()
        val retained = AtomicInteger()
        val retain = mode.startsWith("planes")
        val overlap = retain || mode.startsWith("parallel")
        val feed = object : VideoFeed {
            override val planeSlots = retain
            override fun engine(): VideoEngine {
                if (mode.startsWith("hardware") || hevc == 420) return VideoEngine()
                if (mode.startsWith("inline") || overlap) {
                    val codec = Hevc444(w, h, overlap)
                    if (!verifyP3) return VideoEngine(planar = codec)
                    return VideoEngine(planar = object : PlanarDecoder by codec {
                        private fun checked(token: Int, image: IntArray): Int {
                            if (token > 0) {
                                check(image[6] == 12 && image[7] == 13 && image[8] == 1 && image[9] == 0)
                                metadata.incrementAndGet()
                            }
                            return token
                        }

                        override fun decode(feed: VideoFeed, token: Int, size: Int, image: IntArray) =
                            checked(codec.decode(feed, token, size, image), image)
                        override fun poll(image: IntArray) = checked(codec.poll(image), image)
                    })
                }
                return NativeVideo.engine(hevc != 0, w, h, stripes)
            }

            override fun fill(token: Int, input: ByteBuffer): Int {
                val data = units[(token - 1) % units.size]
                input.put(data)
                return data.size
            }

            override fun decoded(token: Int, width: Int, height: Int) {
                check(width == w && height == if (stripes == 1) h else ((h + 63) / 64) * 16)
                check(token == decoded.incrementAndGet())
                if (token % stripes != 0) return
                val order = IntArray(2 + 2 * stripes)
                order[0] = token / stripes
                order[1] = height
                repeat(stripes) { i ->
                    order[2 + 2*i] = i
                    order[3 + 2*i] = token - stripes + 1 + i
                }
                decoder.present(order)
            }

            override fun committed(serial: Int) {
                commitNs[serial - 1] = System.nanoTime()
                check(serial == commits.incrementAndGet())
            }

            override fun retired(token: Int) = error("Unexpected reference-only output")
        }
        stage = "surface"
        ProbeTexture().use { texture ->
            val surface = texture.open(w, h)
            stage = "codec"
            val prior = MediaLifetime.avcEnds.get()
            val flags = (if (p3) 2 else 0) or (if (hevc == 0) 0 else 16)
            decoder = VideoDecoder(w, h, stripes, flags, { message ->
                val values = message.split(' ')
                when (values[0]) {
                    "1" -> {
                        lowLatency.set(values[2].toInt())
                        compatibility.set(values.getOrNull(8)?.toInt() ?: 0)
                        parallel.set(values.getOrNull(9)?.toInt() ?: 0)
                        retained.set(values.getOrNull(10)?.toInt() ?: 0)
                        hardware.set(values[1].toInt())
                    }
                    "5" -> error.set(values[1].toInt())
                }
            }, null, false, feed)
            try {
                decoder.start(surface)
                val started = SystemClock.elapsedRealtime()
                while (hardware.get() == -1 && error.get() == 0) {
                    guard()
                    check(SystemClock.elapsedRealtime() - started < 5000)
                    SystemClock.sleep(2)
                }
                result.put("hardware", hardware.get() == 1).put("lowLatency", lowLatency.get() == 1)
                    .put("planarHevc", compatibility.get() == 1).put("parallelHevc", parallel.get() == 1)
                    .put("planeSlots", retained.get() == 1)
                if (mode.startsWith("inline") || overlap) {
                    check(compatibility.get() == 1 && (parallel.get() == 1) == overlap && (retained.get() == 1) == retain)
                }
                check(error.get() == 0)
                stage = "decode"
                val start = System.nanoTime()
                var submitted = 0
                while (true) {
                    guard()
                    val elapsed = System.nanoTime() - start
                    if (elapsed >= 5_100_000_000L) break
                    texture.consume()
                    check(error.get() == 0)
                    // Identical stream and 3-picture bound to CodecAndroidTest.
                    if (submitted - commits.get() < 3 && elapsed * 60 >= submitted * 1_000_000_000L) {
                        submitNs[submitted] = System.nanoTime()
                        repeat(stripes) { row ->
                            val i = submitted * stripes + row
                            decoder.decode(i+1, i % units.size == 0, units[i % units.size].size)
                        }
                        submitted++
                    } else SystemClock.sleep(1)
                }
                val elapsed = (System.nanoTime() - start) / 1_000_000L
                val shown = commits.get()
                result.put("ms", elapsed).put("submitted", submitted).put("commits", shown)
                    .put("latched", texture.latched).put("decoded", decoded.get())
                    .put("commitsHz", shown * 1_000_000L / elapsed / 1000.0)
                check(shown >= 30 && elapsed >= 5000 && texture.latched > 0 && error.get() == 0)
                describe("submitToCommit", List(shown) { commitNs[it] - submitNs[it] })
                describe("commitGap", List(shown - 1) { commitNs[it+1] - commitNs[it] })
                stage = "drain"
                while (commits.get() < submitted && System.nanoTime() - start < 6_100_000_000L) {
                    guard()
                    texture.consume()
                    SystemClock.sleep(1)
                }
                result.put("drained", commits.get())
                check(commits.get() == submitted && error.get() == 0)
                stage = "markers"
                texture.consume()
                val mask = texture.markerMask(w, stripes, hevc == 444, verifyP3)
                if (verifyP3) {
                    check(metadata.get() == submitted * stripes)
                    result.put("p3ToSrgb", true).put("p3Pictures", metadata.get())
                }
                if (hevc == 444) result.put("chroma444",true)
                result.put("markerMask", mask)
                check(mask == (1 shl stripes) - 1)
                stage = "release"
            } finally {
                decoder.close()
                val stop = SystemClock.elapsedRealtime()
                while (MediaLifetime.avcEnds.get() == prior && SystemClock.elapsedRealtime() - stop < 2000) {
                    SystemClock.sleep(2)
                }
                result.put("codecError", error.get()).put("releaseErrors", MediaLifetime.releaseErrors.get())
                check(MediaLifetime.avcEnds.get() == prior + 1 && MediaLifetime.releaseErrors.get() == 0)
            }
        }
    }

    private fun describe(key: String, nanos: List<Long>) {
        val sorted = nanos.sorted()
        for (q in intArrayOf(50,95,99)) {
            val us = sorted[ceil(sorted.size * q / 100.0).toInt() - 1] / 1000
            result.put(key + "P" + q + "Ms", us / 1000.0)
        }
    }
}
