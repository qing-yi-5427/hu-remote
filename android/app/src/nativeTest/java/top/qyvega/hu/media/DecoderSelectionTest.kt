package top.qyvega.hu.media

import org.junit.Assert.assertEquals
import org.junit.Test
import top.qyvega.hu.media.NativeVideo.Device

class DecoderSelectionTest {
    private val avc = Device("avc", true, false) { w,h -> w <= 3840 && h <= 2160 }
    private val hevc = Device("hevc444", true, true) { w,h -> w <= 4096 && h <= 640 }
    private val cpu = Device("software", false, false) { _,_ -> true }

    @Test fun preferSingleAvcUntilOnlyItsAlignedBandsFit() {
        fun offer(w: Int, h: Int) = NativeVideo.formats(w, h, listOf(avc), listOf(hevc)) { false }
        assertEquals(3, offer(3840, 2160))
        assertEquals(3, offer(1920, 1080))
        assertEquals(11, offer(1440, 2560))
        assertEquals(7, offer(4096, 1920))
        assertEquals(544, codedVideoHeight(2160, 4))
    }

    @Test fun autoUsesHardwareAtTheRequestedSizeWithoutInventingDecoderSupport() {
        val devices = listOf(avc, cpu)
        assertEquals(7, NativeVideo.formats(1440, 2560, devices, listOf(hevc)) { false })
        assertEquals(1, NativeVideo.formats(1440, 2560, devices, emptyList()) { false })
        assertEquals(0, NativeVideo.formats(1440, 2562, emptyList(), listOf(hevc)) { false })
        assertEquals(2, NativeVideo.formats(1440, 2562, emptyList(), listOf(hevc)) { true })
        assertEquals(1, NativeVideo.formats(4096, 1920, listOf(avc), emptyList()) { false })
    }
}
