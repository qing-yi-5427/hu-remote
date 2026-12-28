package top.qyvega.hu

import android.app.Activity
import android.app.Instrumentation
import android.content.Intent
import android.os.Bundle
import android.os.SystemClock
import android.view.WindowManager
import android.widget.FrameLayout
import org.json.JSONArray
import org.json.JSONObject
import top.qyvega.hu.input.InputTestActivity
import top.qyvega.hu.media.DesktopSurface
import top.qyvega.hu.media.NativePlayback
import top.qyvega.hu.media.NativeVideo
import top.qyvega.hu.media.PcmOutput
import java.io.File
import java.security.MessageDigest
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import kotlin.concurrent.thread

/** Explicit, read-only instrumentation on the disposable AVD. No profile
 * persistence, input listener, clipboard integration, screenshots or speakers. */
class LanObserve : Instrumentation() {
    private lateinit var params: Bundle
    private var stage = "isolation"
    private val result = JSONObject()

    override fun onCreate(arguments: Bundle?) {
        params = arguments ?: Bundle.EMPTY
        start()
    }

    override fun onStart() {
        val ok = runCatching {
            check(BuildConfig.DEBUG && qaEmulator())
            check(targetContext.packageName == "top.qyvega.hu.nativeqa.debug")
            val nonce = checkNotNull(params.getString("ticket")).also { check(it.matches(Regex("[0-9a-f]{24}"))) }
            val mode = checkNotNull(params.getString("mode"))
            val seconds = checkNotNull(params.getString("seconds")).toInt()
            val size = checkNotNull(params.getString("size"))
            check(mode in setOf("original","standard","h264","hevc","auto") && seconds in 5..45)
            check(size in setOf("1920x1080","3840x2160"))
            val dir = targetContext.cacheDir.resolve("qa-$nonce")
            check(dir.mkdir())
            val digest = MessageDigest.getInstance("SHA-256").digest("127.0.0.2\n15926".toByteArray())
            val pin = dir.resolve(digest.joinToString("") { "%02x".format(it.toInt() and 255) })
            val pipe = dir.resolve("input")
            try {
                stage = "pipe"
                LanCredentials.receive(pipe).use { login ->
                    check(pin.createNewFile())
                    pin.writeBytes(login.pin)
                    check(pin.length() == 32L)
                    stage = "route"
                    observe(dir, login, mode, seconds, size)
                }
            } finally {
                if (pipe.exists()) check(pipe.delete())
                if (pin.exists()) check(pin.delete())
                check(dir.delete())
            }
            stage = "done"
        }.isSuccess
        result.put("stage",stage).put("passed",ok)
        finish(if (ok) Activity.RESULT_OK else Activity.RESULT_CANCELED,
            Bundle().apply { putString("huLan",result.toString()) })
    }

    private fun observe(dir: File, login: LanCredentials, mode: String, seconds: Int, size: String) {
        val hp = mode in setOf("h264", "hevc", "auto")
        val options = JSONObject().put("user", login.name).put("auth","account").put("mode",when {
            hp -> "highperf"
            mode == "standard" -> "virtual"
            else -> "share"
        }).put("codec",if (hp) mode else "h264")
            .put("readOnly",true).put("observing",true).put("reduced",false)
        val (width,height) = size.split('x').map(String::toInt)
        if (mode != "original") options.put("virtualSize",JSONArray().put(width).put(height).put(1))
        val settings = JSONObject().put("identityDir",dir.absolutePath)
            .put("host","127.0.0.2").put("port",15926)
        val start = SystemClock.elapsedRealtime()
        val profile = Observation(hp, start)
        val tunnel = if (hp) LanDatagrams() else null
        var worker: Thread? = null
        val handle = RelayNative.start(settings.toString())
        try {
            stage = "activity"
            profile.open(handle)
            stage = "tunnel"
            tunnel?.start()
            stage = "login"
            worker = thread(name = "Hu QA observe", isDaemon = true) {
                val code = runCatching {
                    SessionNative.run(handle,1,NativeVideo.settings(options),login.secret,profile)
                }.getOrDefault(5)
                profile.ended.set(code)
            }
            var began = 0L
            while (true) {
                val now = SystemClock.elapsedRealtime()
                check(profile.ended.get() < 0 && !profile.failed.get() && tunnel?.failed != true)
                if (profile.connected.get()) {
                    check(!SessionNative.writable(handle,1))
                    stage = if (hp) "video" else "desktop"
                }
                if (profile.shown.get()) {
                    stage = "sample"
                    if (began == 0L) {
                        began = now
                        result.put("sampleStartNs", System.nanoTime())
                    }
                    if (now - began >= seconds * 1000L) break
                } else check(now - start <= 30_000L)
                SystemClock.sleep(100)
            }
            result.put("sampleEndNs", System.nanoTime())
            result.put("sampleMs", SystemClock.elapsedRealtime()-began)
            stage = "verify"
            check(profile.connected.get() && !profile.failed.get() && profile.ended.get() < 0)
            val stats = profile.record()
            if (hp) {
                check(stats.optBoolean("streaming") && stats.optBoolean("sampleVisible") &&
                    stats.optBoolean("nativeSrtp") && stats.optBoolean("encrypted"))
                check(stats.optInt("width") == width && stats.optInt("height") == height)
                val actual = stats.optString("codec")
                check(actual in setOf("h264", "hevc") && (mode == "auto" || mode == actual))
                check(stats.optInt("commits",0) > 0)
                check(stats.optInt("decoderErrors") == 0 && stats.optInt("videoChanges") == 0)
                check(stats.optInt("assemblyStalls",-1) == 0 && stats.optInt("rejected",-1) == 0)
            } else {
                check(profile.renders.get() > 0 && SessionNative.isDesktop(handle,1))
                if (mode == "standard") check(profile.w == width && profile.h == height)
            }
            stage = "release"
        } finally {
            try {
                profile.record()
                result.put("sessionCode",profile.ended.get())
            } finally {
                try {
                    RelayNative.close(handle)
                    profile.stop()
                } finally {
                    tunnel?.close()
                    worker?.join(5000)
                    check(worker?.isAlive != true)
                }
            }
        }
    }

    private inner class Observation(private val hp: Boolean, private val start: Long) : NativeEvents {
        private var activity: Activity? = null
        @Volatile private var desktop: DesktopSurface? = null
        @Volatile private var playback: NativePlayback? = null
        val failed = AtomicBoolean()
        val shown = AtomicBoolean()
        val connected = AtomicBoolean()
        val ended = AtomicInteger(-1)
        val renders = AtomicInteger()
        private val displays = AtomicInteger()
        @Volatile var w = 0
        @Volatile var h = 0
        @Volatile private var firstMs = -1L
        @Volatile private var authMs = -1L

        private fun reveal(width: Int, height: Int) {
            w = width
            h = height
            if (!shown.get()) firstMs = SystemClock.elapsedRealtime()-start
            shown.set(true)
        }

        fun open(handle: Long) {
            val screen = startActivitySync(Intent(targetContext,InputTestActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_EXCLUDE_FROM_RECENTS))
            activity = screen
            runOnMainSync {
                screen.window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
                val parent = FrameLayout(screen)
                screen.setContentView(parent)
                if (hp) {
                    playback = NativePlayback(screen, parent, handle, 1, { 0 },
                        { x,y,_ -> reveal(x,y) }, { failed.set(true) }, { failed.set(true) },
                        audioOutput = { object : PcmOutput {
                            override fun pcm(packet: ByteArray) = Unit
                            override fun mute(value: Boolean) = Unit
                            override fun flush() = Unit
                            override fun close() = Unit
                        } })
                } else {
                    desktop = DesktopSurface(screen,handle,1,::reveal,{ failed.set(true) },true).apply {
                        measure = { _,_,_ -> renders.incrementAndGet() }
                        parent.addView(this,-1,-1)
                    }
                }
            }
            waitForIdleSync()
        }

        override fun frame() {
            if (hp) failed.set(true) else desktop?.requestRender()
        }

        override fun media(generation: Long, kind: Int, first: Int, second: Int, third: Int, words: IntArray?) {
            playback?.command(generation,kind,first,second,third,words)
        }

        override fun event(kind: Int, number: Long, text: String?, bytes: ByteArray?) {
            when (kind) {
                1 -> {
                    authMs = SystemClock.elapsedRealtime() - start
                    connected.set(true)
                }
                8 -> displays.set(JSONArray(text).length())
                16 -> activity?.runOnUiThread { playback?.state(number.toInt()) }
            }
        }

        fun record(): JSONObject {
            var data = JSONObject()
            runOnMainSync { playback?.stats()?.let { data = it } }
            result.put("authMs",authMs).put("firstMs",firstMs).put("displays",displays.get())
                .put("width",w).put("height",h).put("renders",renders.get())
            if (hp && data.optBoolean("rendererConfirmed") && data.has("renderer")) {
                result.put("directLayer", data.getString("renderer") == "SurfaceView")
            }
            when (data.optString("codec")) {
                "h264" -> result.put("payloadType",123)
                "hevc" -> result.put("payloadType",100)
            }
            for (key in SUMMARY) {
                val value = data.opt(key)
                if (value is Number || value is Boolean) result.put(key,value)
            }
            return data
        }

        fun stop() {
            runOnMainSync {
                playback?.close()
                desktop?.stop()
                playback = null
                desktop = null
                activity?.finishAndRemoveTask()
            }
        }
    }

    companion object {
        private val SUMMARY = """streaming sampleVisible nativeSrtp encrypted width height stripes hardware lowLatency planarHevc decoderFailure
            commits submitted decoded updates videoChanges audioFrames audioConcealed audioErrors decoderErrors
            referenceOnly catchUps peakPending assemblyStalls rejected beforeKey keyPictures assemblySkipped
            lost drops assemblyMalformed assemblyP95Ms receiveRetries videoRejected audioRejected
            processingQueueSize pendingCommits backlog audioQueueDrops relayErrors audioRestarts
            packetToCommitP50Ms packetToCommitP95Ms packetToCommitP99Ms decoderP95Ms surfaceP95Ms""".trimIndent()
            .split(Regex("\\s+"))
    }
}
