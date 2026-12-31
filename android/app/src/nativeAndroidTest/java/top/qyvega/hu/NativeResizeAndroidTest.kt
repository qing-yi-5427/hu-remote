package top.qyvega.hu

import android.os.Bundle
import android.os.SystemClock
import android.view.KeyEvent
import android.view.View
import android.widget.FrameLayout
import androidx.test.core.app.ActivityScenario
import androidx.test.platform.app.InstrumentationRegistry
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test
import top.qyvega.hu.input.MagnifyPhase
import top.qyvega.hu.input.RemoteInputView
import top.qyvega.hu.media.MediaLifetime
import java.io.IOException
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.concurrent.thread

/** Real UI, scheduling, media decoder, UDP and encrypted wire. Only the
 * peer, picture content and key/pointer actions are synthetic. */
class NativeResizeAndroidTest {
    private val recovery = InstrumentationRegistry.getArguments().getString("huRecoverPlayback") == "true"
    private val profile = Profile(host = "127.0.0.1", port = 15934, user = "fixture",
        mode = "highperf", resolution = if (recovery) "1920x1080@1" else "window", codec = "h264",
        muteOnConnect = recovery)

    // Optional UI milestones on the Android monotonic clock. No network or
    // status writes until after the interaction, including on partial failure.
    private val tracing = InstrumentationRegistry.getArguments().getString("huResizeTrace") == "true"
    private val timeline = mutableListOf<Long>()
    private fun mark() {
        if (tracing) timeline.add(SystemClock.elapsedRealtimeNanos())
    }

    private fun RemoteInputView.snapshot() = (pipe.target as Viewer).mediaSnapshot()

    private fun ActivityScenario<MainActivity>.until(
        stage: String,
        ready: (RemoteInputView, JSONObject) -> Boolean,
    ) {
        val deadline = SystemClock.elapsedRealtime() + 12_000
        while (SystemClock.elapsedRealtime() < deadline) {
            var complete = false
            onActivity { a ->
                val control = checkNotNull(a.session)
                val view = control.web
                if (control.ready && view != null) complete = ready(view, view.snapshot())
            }
            if (complete) return
            SystemClock.sleep(20)
        }
        fail("Missing resize stage " + stage)
    }

    private fun ActivityScenario<MainActivity>.picture(width: Int, height: Int, previous: Long): Long {
        var generation = 0L
        until("picture " + width) { view, state ->
            generation = state.optLong("sinkGeneration", 0L)
            val bounds = view.pipe.geometry.bounds
            generation > previous && view.acceptsInput && !state.getBoolean("geometryPending") &&
                state.optBoolean("streaming") && state.optBoolean("sampleVisible") &&
                state.optBoolean("rendererConfirmed") && state.optBoolean("encrypted") &&
                state.optBoolean("nativeSrtp") && state.optString("decoder") == "MediaCodec" &&
                state.optLong("commits") > 4 && state.optInt("decoderErrors", -1) == 0 &&
                state.optInt("width") == width && state.optInt("height") == height &&
                bounds != null && bounds.pixelsWide == width && bounds.pixelsHigh == height
        }
        return generation
    }

    private fun ActivityScenario<MainActivity>.exercise() {
        mark()
        val original = picture(1920, 1080, 0)
        mark()
        lateinit var initialApproval: (String) -> Boolean
        onActivity { a ->
            val view = checkNotNull(a.session?.web)
            initialApproval = checkNotNull((view.pipe.target as Viewer).confirmTyping())
            view.pipe.move(.5f, .5f, false)
            view.pipe.button(1)
            mark()
            view.layoutParams = FrameLayout.LayoutParams(1280, 720)
        }
        until("drag") { view, _ -> view.width == 1280 && view.height == 720 }
        // Hold beyond two debounce intervals. The peer rejects an early
        // display request or an artificial release during this drag.
        SystemClock.sleep(700)
        onActivity { a ->
            val view = checkNotNull(a.session?.web)
            assertFalse(view.snapshot().getBoolean("geometryPending"))
            assertTrue(view.pipe.dragging)
            view.pipe.button(0)
            mark()
        }
        until("pending") { _, state -> state.optBoolean("geometryPending") }
        mark()
        onActivity { a ->
            val view = checkNotNull(a.session?.web)
            assertTrue(view.acceptsInput)
            assertTrue(checkNotNull(a.session).exchange.permitted)
            assertNull((view.pipe.target as Viewer).confirmTyping())
            view.pipe.move(.3f, .3f, false)
            view.pipe.button(1)
            view.pipe.wheel(0f, 3f)
            view.pipe.magnify(MagnifyPhase.BEGIN, 1.05f)
            // The peer withholds its first answer until these two edges.
            for (edge in listOf(KeyEvent.ACTION_DOWN, KeyEvent.ACTION_UP)) {
                assertTrue(view.handleRemoteKey(KeyEvent(edge, KeyEvent.KEYCODE_F8)))
            }
        }
        mark()
        val unchanged = picture(1920, 1080, original)
        mark()
        onActivity { a ->
            val view = checkNotNull(a.session?.web)
            // Same dimensions, new stream. Keep F8 working during resize,
            // but do not transfer the old confirmation to this picture.
            view.pipe.move(.2f, .2f, false)
            view.pipe.button(0)
            assertTrue(view.pipe.canTypeConfirmed)
            assertFalse(initialApproval("stale"))
        }
        val replacement = picture(1280, 720, unchanged)
        mark()
        onActivity { a ->
            val view = checkNotNull(a.session?.web)
            assertNotNull((view.pipe.target as Viewer).confirmTyping())
            view.pipe.move(.5f, .5f, false)
            assertEquals(640, view.pipe.geometry.remoteX)
            assertEquals(360, view.pipe.geometry.remoteY)
            view.pipe.button(1)
            view.pipe.button(0)
            // Less than the original 24-point threshold.
            view.layoutParams = FrameLayout.LayoutParams(1302, 720)
        }
        until("small change") { view, _ -> view.width == 1302 }
        SystemClock.sleep(600)
        onActivity { a ->
            val view = checkNotNull(a.session?.web)
            val state = view.snapshot()
            assertTrue(state.getBoolean("streaming"))
            assertFalse(state.getBoolean("geometryPending"))
            assertEquals(replacement, state.getLong("sinkGeneration"))
            assertTrue(checkNotNull(a.session).exchange.permitted)
            assertNotNull((view.pipe.target as Viewer).confirmTyping())
            mark()
            val change = checkNotNull((view.pipe.target as Viewer).windowControl())
            assertTrue(change(true))
            view.layoutParams = FrameLayout.LayoutParams(1024, 720)
        }
        // A large split-screen change still updates local input geometry.
        // The peer rejects any new request after the confirmed 1280x720.
        until("held size") { view, _ -> view.width == 1024 }
        SystemClock.sleep(550)
        onActivity { a ->
            val view = checkNotNull(a.session?.web)
            val state = view.snapshot()
            assertFalse(state.getBoolean("geometryPending"))
            assertEquals(replacement, state.getLong("sinkGeneration"))
            assertTrue(view.acceptsInput)
            assertEquals(1280, checkNotNull(view.pipe.geometry.bounds).pixelsWide)
        }
    }

    private fun ActivityScenario<MainActivity>.withMedia(link: HpLoopback.Link, last: Boolean, run: () -> Unit) {
        lateinit var activity: MainActivity
        onActivity { activity = it }
        link.connect(15935)
        val failed = AtomicBoolean()
        val pump = thread(name = "hu-resize-test") {
            try { link.pump(activity) } catch (_: IOException) {
                // EOF and close race at teardown. The host also requires its
                // media worker to stop and validates all input and feedback.
            } catch (_: Exception) { failed.set(true) }
        }
        try {
            run()
        } finally {
            try {
                if (last) onActivity { it.session?.end() }
            } finally {
                link.close()
                pump.join(2500)
                assertFalse(pump.isAlive || failed.get())
            }
        }
    }

    private fun runSession(scenario: ActivityScenario<MainActivity>, link: HpLoopback.Link) {
        scenario.withMedia(link, last = !recovery) {
            val starts = MediaLifetime.audioStarts.get()
            scenario.onActivity { it.open(profile, Login("fixture-pass")) }
            if (!recovery) {
                scenario.exercise()
                return@withMedia
            }
            scenario.picture(1920, 1080, 0)
            scenario.onActivity { a ->
                val session = checkNotNull(a.session)
                assertTrue(session.playbackMuted)
                assertEquals(starts, MediaLifetime.audioStarts.get())
                session.showTools()
                val views = arrayListOf<View>()
                val label = a.t("恢复声音")
                a.root.findViewsWithText(views, label, View.FIND_VIEWS_WITH_CONTENT_DESCRIPTION)
                assertTrue(views.single { it.contentDescription == label }.performClick())
                assertFalse(session.playbackMuted)
            }
            scenario.until("unmuted before disconnect") { _, state ->
                state.optBoolean("audioRunning") && state.optInt("audioErrors", -1) == 0
            }
            val deadline = SystemClock.elapsedRealtime() + 7500
            var interrupted = false
            while (!interrupted && SystemClock.elapsedRealtime() < deadline) {
                scenario.onActivity { interrupted = !checkNotNull(it.session).ready }
                if (!interrupted) SystemClock.sleep(30)
            }
            assertTrue(interrupted)
        }
        // The first UDP destination disappears on disconnect. Use a fresh
        // bridge for the new login, with independent feedback and ports.
        if (recovery) HpLoopback.Link().use { next ->
            scenario.withMedia(next, last = true) {
                scenario.picture(1920, 1080, 0)
                scenario.until("restarted audio") { _, state ->
                    state.optLong("hpGeneration") == 2L && state.optBoolean("audioRunning") &&
                        state.optString("audioOutput") == "AudioTrack" &&
                        state.optLong("commits") >= 60 && state.optInt("audioErrors", -1) == 0
                }
            }
        }
    }

    @Test fun activeDragAndUnchangedAnswerDoNotLoseTheResize() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("huResizeFixture") == "true")
        assertTrue(BuildConfig.DEBUG && isTestEmulator())
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        val prefs = Preferences(context)
        val sync = prefs.flag("sync", true)
        val discover = prefs.flag("discover", false)
        val reconnect = prefs.flag("reconnect", true)
        val before = HpLoopback.lifetime()
        // The isolated debug APK alone owns this class and JNI export. Do not
        // load the native library into the AndroidTest class loader.
        val clock = if (InstrumentationRegistry.getArguments().getString("huResizeClock") == "true") {
            check(tracing && context.packageName in setOf(
                "top.qyvega.hu.nativeqa.resizeclock.debug", "top.qyvega.hu.nativeqa.resizeclock.candidate.debug"
            ))
            Class.forName("top.qyvega.hu.ResizeClock", true, context.classLoader).also {
                check(it.getMethod("begin").invoke(null) == true)
            }
        } else null
        try {
            prefs.set("sync", false)
            prefs.set("discover", false)
            prefs.set("reconnect", recovery)
            Relay.forget(context, profile.host, profile.port)
            HpLoopback.Link().use { link ->
                ActivityScenario.launch(MainActivity::class.java).use { runSession(it, link) }
                SystemClock.sleep(2200)
                val audit = HpLoopback.audit(before, link)
                assertTrue(audit.getBoolean("portsFree"))
                for (field in listOf("linkWorkers", "mediaThreads", "releaseErrors", "codecErrors", "trackErrors")) {
                    assertEquals(field, 0, audit.getInt(field))
                }
                for (kind in listOf("avc", "audio")) {
                    val starts = audit.getInt(kind + "Starts")
                    assertTrue(starts > 0)
                    assertEquals(starts, audit.getInt(kind + "Ends"))
                }
            }
        } finally {
            prefs.set("sync", sync)
            prefs.set("discover", discover)
            prefs.set("reconnect", reconnect)
            Relay.forget(context, profile.host, profile.port)
            if (tracing && timeline.isNotEmpty()) {
                val offsets = timeline.joinToString("/") { ((it - timeline.first()) / 1000L).toString() }
                InstrumentationRegistry.getInstrumentation().sendStatus(2, Bundle().apply {
                    putString("huResizeV1", offsets)
                })
            }
            if (clock != null) {
                val values = LongArray(36)
                if (clock.getMethod("take", LongArray::class.java).invoke(null, values) == true) {
                    InstrumentationRegistry.getInstrumentation().sendStatus(2, Bundle().apply {
                        putString("huFeedbackV1", values.joinToString("/"))
                    })
                }
            }
        }
    }
}
