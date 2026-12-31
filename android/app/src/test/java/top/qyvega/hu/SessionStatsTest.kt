package top.qyvega.hu

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class SessionStatsTest {
    private fun sample(vararg fields: Pair<String, Any?>) = SessionStats(mapOf(*fields)::get)
    private fun SessionStats.text() = describe { it }

    @Test fun receivePauseHintIsLocalAndOnlyForHighPerformanceVideo() {
        val hp = sample("codec" to "hevc", "receivePauses" to true)
        assertTrue("网线" in hp.text())
        assertEquals(mapOf("codec" to "hevc"), hp.report)
        assertFalse("网线" in sample("codec" to "standard", "receivePauses" to true).text())
        assertFalse("网线" in sample("codec" to "h264", "receivePauses" to false).text())
    }

    @Test fun onlyACurrentPlaybackFailureSuggestsUnmuting() {
        val down = sample("codec" to "h264", "audioUnavailable" to true)
        assertTrue("恢复声音" in down.text())
        assertEquals(true, down.report["audioUnavailable"])
        val up = sample("codec" to "hevc", "audioUnavailable" to false, "audioErrors" to 1)
        assertFalse("恢复声音" in up.text())
        assertFalse("audioUnavailable" in sample("codec" to "standard", "audioUnavailable" to true).report)
    }

    @Test fun longCallbackWindowsAndMediaRejectionStaySeparateFromNetworkLoss() {
        val hp = sample("codec" to "h264", "mediaRejected" to 0, "lost" to 7,
            "surfaceIntervals" to 120, "surfaceLong" to 3)
        assertTrue("媒体拒收   0" in hp.text())
        assertTrue("丢包   7" in hp.text())
        assertTrue("回调间隔超过 50 毫秒   3/120" in hp.text())
        for ((n, total) in listOf(1 to 0, 3 to 2, -1 to 9, 1 to 121, 1.5 to 10, null to 10)) {
            val bad = sample("codec" to "h264", "mediaRejected" to "0",
                "surfaceLong" to n, "surfaceIntervals" to total)
            assertEquals(mapOf("codec" to "h264"), bad.report)
        }
        val classic = sample("codec" to "standard", "mediaRejected" to 9,
            "surfaceLong" to 2, "surfaceIntervals" to 9)
        assertEquals(mapOf("codec" to "standard"), classic.report)
    }

    @Test fun onlyConcreteStandardQualityPresetsReachDiagnostics() {
        val gray = sample("codec" to "standard", "quality" to "gray")
        assertTrue("16 阶灰度" in gray.text())
        assertEquals("gray", gray.report["quality"])
        for (value in listOf("private", "auto", "highperf")) {
            assertFalse("quality" in sample("codec" to "standard", "quality" to value).report)
        }
        assertFalse("quality" in sample("codec" to "hevc", "quality" to "gray").report)
    }

    @Test fun standardCountsIncludeIdleSecondsAndExcludeLegacyVideoPlaceholders() {
        for (n in listOf(0, 13)) {
            val stats = sample("codec" to "standard", "standardUpdates" to n, "width" to 1920, "height" to 1080,
                "encrypted" to false, "fps" to 0, "surfaceHz" to 0, "surfaceP95Ms" to 0, "drops" to 0,
                "lost" to 0, "packets" to 0, "backlog" to 0, "decoder" to "private", "audioUnderruns" to 0)
            assertEquals(mapOf("codec" to "standard", "standardUpdates" to n, "width" to 1920,
                "height" to 1080, "encrypted" to false), stats.report)
            assertEquals("1920 × 1080   ·   标准模式\n\n最近 1 秒的桌面更新   $n 次\n\n加密会话   关", stats.text())
        }
    }

    @Test fun onlyAnActiveStandardPlaneReportsNativeRendering() {
        val active = sample("codec" to "standard", "nativeRaw" to true)
        assertTrue("SurfaceView" in active.text())
        assertEquals(true, active.report["nativeRaw"])
        for (value in listOf(false, 1, "true", null)) {
            assertFalse("nativeRaw" in sample("codec" to "standard", "nativeRaw" to value).report)
        }
        assertFalse("nativeRaw" in sample("codec" to "h264", "nativeRaw" to true).report)
    }

    @Test fun unavailableAndInvalidAreDifferentFromZero() {
        val missing = sample("codec" to "standard")
        assertEquals("标准模式\n\n最近 1 秒的桌面更新   —\n\n加密会话   —", missing.text())
        for (bad in listOf(null, -1, 1.5, "0", false, Double.NaN, Double.POSITIVE_INFINITY, Long.MAX_VALUE)) {
            val stats = sample("codec" to "standard", "standardUpdates" to bad, "encrypted" to "false",
                "width" to 0, "height" to -1)
            assertEquals(missing.text(), stats.text())
            assertEquals(mapOf("codec" to "standard"), stats.report)
        }
    }

    @Test fun highPerformanceRetainsMeasuredZeroAndFractionalTiming() {
        val stats = sample("codec" to "hevc", "standardUpdates" to 12, "fps" to 60, "surfaceHz" to 59.8,
            "surfaceP95Ms" to 16.65, "submitToCommitP95Ms" to 7, "audioQueueMs" to 51,
            "audioUnderruns" to 0, "drops" to 2, "lost" to 0, "packets" to 123, "backlog" to 1)
        assertFalse("standardUpdates" in stats.report)
        assertEquals(59.8, stats.report["surfaceHz"])
        assertEquals(16.65, stats.report["surfaceP95Ms"])
        assertEquals(2, stats.report["drops"])
        assertEquals(123, stats.report["packets"])
        val text = stats.text()
        for (expected in listOf("HEVC", "60 /s", "59.8 Hz", "P95 7 ms", "51 ms", "欠载 0", "丢包   0", "解码积压   1"))
            assertTrue(expected, expected in text)
        assertFalse("桌面更新" in text)
    }

    @Test fun partialNativeSamplesDoNotSynthesizeAbsentMetrics() {
        val stats = sample("codec" to "h264", "surfaceHz" to 30, "surfaceP95Ms" to null,
            "audioUnderruns" to 1, "fps" to "private", "lost" to -1, "encrypted" to true)
        assertEquals("H264\n\n视频输出回调   30 Hz\n\n欠载 1\n\n加密会话   开", stats.text())
        assertEquals(mapOf("codec" to "h264", "surfaceHz" to 30, "audioUnderruns" to 1,
            "encrypted" to true), stats.report)
    }

    @Test fun namesDecodePathAndAdaptiveRequestsOnlyForLocalDisplay() {
        val stats = sample("codec" to "hevc", "hardware" to false, "decoder" to "FFmpeg", "adaptiveLevel" to 1)
        assertTrue("软件解码" in stats.text() && "较低分辨率" in stats.text())
        assertEquals(mapOf("codec" to "hevc", "adaptiveLevel" to 1), stats.report)
        val stable = sample("codec" to "h264", "hardware" to true, "decoder" to "MediaCodec", "adaptiveLevel" to 0)
        assertTrue("硬件解码" in stable.text() && "较低分辨率" !in stable.text())
        val recovered = sample("codec" to "h264", "audioSlowFallback" to true, "skippedBeforeDecode" to 14)
        assertTrue("兼容解码器" in recovered.text() && "兼容解码器" !in stable.text())
        assertTrue("为追上实时画面跳过的帧   14" in recovered.text() && "为追上实时画面跳过的帧" !in stable.text())
        assertEquals(mapOf("codec" to "h264"), recovered.report)
        assertFalse("软件解码" in sample("codec" to "h264", "decoder" to "MediaCodec").text())
    }

    @Test fun recoveryReasonsAreBoundedAndOnlyExplainMatchingStreams() {
        val recovered = sample("codec" to "h264", "recoveryAttempts" to 2, "lastTrigger" to 1, "autoH264Trigger" to 5)
        assertTrue("自动改用 H.264   ·   视频解码失败" in recovered.text())
        assertTrue("尝试恢复画面   2 次   ·   最近原因   画面数据不完整" in recovered.text())
        assertEquals(mapOf("codec" to "h264", "recoveryAttempts" to 2, "lastTrigger" to "assembly-gap",
            "autoH264Trigger" to "decoder"), recovered.report)
        for (mode in listOf("standard", "hevc", "h264")) {
            val ignored = sample("codec" to mode, "recoveryAttempts" to 0, "lastTrigger" to "private",
                "autoH264Trigger" to if (mode == "h264") 999 else 5)
            assertEquals(sample("codec" to mode).text(), ignored.text())
            assertEquals(mapOf("codec" to mode), ignored.report)
        }
    }

    @Test fun unknownCodecAndLocalDecoderCannotLeakIntoReport() {
        val stats = sample("codec" to "private", "decoder" to "local decoder", "host" to "private",
            "user" to "private", "clipboard" to "private", "adaptiveLevel" to 1, "audio" to true,
            "reduced" to false, "encrypted" to "private")
        assertEquals(mapOf("codec" to "unknown", "adaptiveLevel" to 1, "audio" to true, "reduced" to false),
            stats.report)
        assertTrue("local decoder" in stats.text())
        assertFalse("private" in stats.text())
        assertEquals("未知\n\n加密会话   —", sample().text())
    }
}
