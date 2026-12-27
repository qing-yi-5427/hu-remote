package top.qyvega.hu.media

import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.os.Looper
import android.os.SystemClock
import androidx.test.core.app.ActivityScenario
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test
import top.qyvega.hu.MainActivity
import top.qyvega.hu.isTestEmulator
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

/** Use two distinct focus listeners in a disposable emulator. PCM is silent. */
class RemoteAudioAndroidTest {
    @Test fun transientLossResumesButPermanentLossRequiresExplicitUnmute() {
        assumeTrue(isTestEmulator())
        val instrument = InstrumentationRegistry.getInstrumentation()
        val context = instrument.targetContext
        val manager = context.getSystemService(AudioManager::class.java)
        val playing = AtomicBoolean()
        val failed = AtomicBoolean()
        val interrupted = AtomicInteger()
        val silence = ByteArray(PcmClock.HEADER + PcmClock.BYTES)
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            lateinit var audio: RemoteAudio
            scenario.onActivity {
                audio = RemoteAudio(context, { reply ->
                    if (reply.startsWith("5 ")) failed.set(true)
                    if (reply.startsWith("9 ")) playing.set(reply.split(' ')[5] == "1")
                }) {
                    if (Looper.myLooper() != Looper.getMainLooper()) failed.set(true)
                    interrupted.incrementAndGet()
                }
            }
            fun feed() {
                instrument.runOnMainSync { audio.pcm(silence) }
                SystemClock.sleep(10)
                assertFalse("AudioTrack failed or callback on wrong thread", failed.get())
            }
            fun expectPlaying(expected: Boolean) {
                val deadline = SystemClock.elapsedRealtime() + 6000
                while (playing.get() != expected && SystemClock.elapsedRealtime() < deadline) feed()
                assertEquals("Expected playback state", expected, playing.get())
            }
            fun interrupt(gain: Int) {
                val other = AudioFocusRequest.Builder(gain)
                    .setAudioAttributes(AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).build())
                    .setOnAudioFocusChangeListener { }
                    .build()
                assertEquals(AudioManager.AUDIOFOCUS_REQUEST_GRANTED, manager.requestAudioFocus(other))
                try {
                    expectPlaying(false)
                } finally {
                    manager.abandonAudioFocusRequest(other)
                }
            }
            try {
                expectPlaying(true)
                interrupt(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT)
                expectPlaying(true)
                assertEquals(0, interrupted.get())
                interrupt(AudioManager.AUDIOFOCUS_GAIN)
                instrument.runOnMainSync { audio.flush() }
                repeat(35) { feed() }
                assertFalse("A stream reset must not steal focus", playing.get())
                assertEquals(1, interrupted.get())
                instrument.runOnMainSync { audio.mute(false) }
                expectPlaying(true)
                assertEquals(1, interrupted.get())
            } finally {
                instrument.runOnMainSync { audio.close() }
            }
        }
    }
}
