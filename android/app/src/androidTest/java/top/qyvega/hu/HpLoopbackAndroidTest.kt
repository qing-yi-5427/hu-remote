package top.qyvega.hu

import android.os.SystemClock
import androidx.test.core.app.ActivityScenario
import androidx.test.platform.app.InstrumentationRegistry
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Assume.assumeTrue
import org.junit.Test

/** Requires hp_fixture.py and adb reverse of TCP 15910 and 15911. */
class HpLoopbackAndroidTest {
    @Test
    fun encryptedVirtualScreenWithSrtpVideoAndSound() {
        val args = InstrumentationRegistry.getArguments()
        assumeTrue(args.getString("huHpFixture") == "true")
        val software = args.getString("huHpSoftware") == "true"
        configureTestPlayback(software, args.getString("huHpStartMs", "100").toInt(),
            panelVote = args.getString("huHpPanelVote") == "true")
        try {
            run(software)
        } finally {
            configureTestPlayback(false)
        }
    }

    private fun run(software: Boolean) {
        val args = InstrumentationRegistry.getArguments()
        val cycles = args.getString("huHpCycles", "1").toInt()
        val windows = args.getString("huHpWindows", "1").toInt()
        val runNumber = args.getString("huHpRun", "0").toInt()
        require(cycles in 1..20 && windows in 1..12)
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val report = app.filesDir.resolve(HpLoopback.REPORT)
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            scenario.onActivity { HpLoopback.startCycles(it, cycles, runNumber, windows, args.getString("huHpSize", "1920x1080")) }
            val deadline = SystemClock.elapsedRealtime() + (32_000L + (windows - 1) * 7_000L) * cycles
            while (!report.isFile && SystemClock.elapsedRealtime() < deadline) SystemClock.sleep(100)
            assertTrue("HP loopback did not produce a report", report.isFile)
            val result = JSONObject(report.readText())
            assertEquals(runNumber, result.getInt("runNumber"))
            assertFalse(result.optString("error"), result.has("error"))
            val reports = result.optJSONArray("cycles")
            assertEquals(cycles, reports?.length() ?: 1)
            repeat(cycles) { i ->
                val sample = reports?.getJSONObject(i) ?: result
                assertFalse(sample.optString("error"), sample.has("error"))
                assertEquals(i + 1, sample.getInt("cycle"))
                assertTrue(sample.getBoolean("sampleValid"))
                assertTrue(sample.getBoolean("sampleVisible"))
                assertEquals(0L, sample.getLong("maxRejected"))
                assertEquals(0L, sample.getLong("maxRelayErrors"))
                assertEquals(0L, sample.getLong("maxAudioErrors"))
                val observations = sample.getJSONArray("observations")
                assertTrue(observations.length() in 2..80)
                val renderers = (0 until observations.length()).mapNotNull { index ->
                    val point = observations.getJSONObject(index)
                    assertEquals(point.optBoolean("rendererConfirmed"), point.has("renderer"))
                    if (point.has("renderer")) point.getString("renderer") else null
                }
                assertEquals(renderers.zipWithNext().count { it.first != it.second }, sample.getInt("rendererSwitches"))
                assertTrue(sample.getInt("sinkGeneration") > 0)
                assertTrue(sample.getBoolean("nativeSrtp"))
                assertTrue(sample.getBoolean("encrypted"))
                assertTrue(sample.getInt("sampleMs") >= 5000)
                assertTrue(sample.getInt("settledMs") >= 2200)
                assertTrue(sample.getBoolean("released"))
                val audit = sample.getJSONObject("resources")
                assertTrue(audit.getBoolean("portsFree"))
                for (key in listOf("mediaThreads", "linkWorkers", "releaseErrors")) assertEquals(0, audit.getInt(key))
                for (kind in listOf("avc", "audio")) {
                    assertTrue(audit.getInt(kind + "Starts") > 0)
                    assertEquals(audit.getInt(kind + "Starts"), audit.getInt(kind + "Ends"))
                }
                val segments = sample.getJSONArray("windows")
                assertEquals(windows, segments.length())
                val last = segments.getJSONObject(windows - 1)
                assertTrue(last.getLong("finalRelaySample") > last.getLong("relaySample"))
                assertTrue(last.getLong("finalRelayAfterMs") >= 0)
                assertEquals(sample.getLong("finalRelaySample"), last.getLong("finalRelaySample"))
                repeat(windows) { j ->
                    val window = segments.getJSONObject(j)
                    assertEquals(j + 1, window.getInt("window"))
                    assertTrue(window.getInt("sampleMs") >= 5000)
                    assertEquals(0, window.getJSONArray("failed").length())
                    for (key in listOf("rejected", "relayErrors", "audioErrors")) assertEquals(0, window.getInt(key))
                    for (key in listOf("sampleValid", "sampleVisible", "streaming", "encrypted",
                            "virtual", "nativeSrtp", "audioRunning")) assertTrue(window.getBoolean(key))
                    assertFalse(window.getBoolean("reoffering"))
                    assertEquals("MediaCodec", window.getString("decoder"))
                    assertEquals("AudioTrack", window.getString("audioOutput"))
                    if (software) assertEquals("FFmpeg", window.getString("audioBackend"))
                }
            }
        }
    }
}
