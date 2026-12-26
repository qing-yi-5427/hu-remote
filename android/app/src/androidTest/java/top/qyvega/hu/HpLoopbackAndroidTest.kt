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
        val cycles = args.getString("huHpCycles", "1").toInt()
        require(cycles in 1..20)
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val report = app.filesDir.resolve(HpLoopback.REPORT)
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            scenario.onActivity { HpLoopback.startCycles(it, cycles) }
            val deadline = SystemClock.elapsedRealtime() + 32_000L * cycles
            while (!report.isFile && SystemClock.elapsedRealtime() < deadline) SystemClock.sleep(100)
            assertTrue("HP loopback did not produce a report", report.isFile)
            val result = JSONObject(report.readText())
            assertFalse(result.optString("error"), result.has("error"))
            val reports = result.optJSONArray("cycles")
            assertEquals(cycles, reports?.length() ?: 1)
            repeat(cycles) { i ->
                val sample = reports?.getJSONObject(i) ?: result
                assertFalse(sample.optString("error"), sample.has("error"))
                assertTrue(sample.getBoolean("nativeSrtp"))
                assertTrue(sample.getBoolean("encrypted"))
                assertTrue(sample.getInt("sampleMs") >= 5000)
                assertTrue(sample.getInt("settledMs") >= 2200)
            }
        }
    }
}
