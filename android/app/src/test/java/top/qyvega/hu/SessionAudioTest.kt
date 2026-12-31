package top.qyvega.hu

import org.junit.Assert.*
import org.junit.Test

class SessionAudioTest {
    @Test fun aRedialUsesTheToolbarChoiceEvenAfterExplicitUnmute() {
        val output = mutableListOf<Boolean>()
        val first = SessionAudio(muteOnConnect = true) { output.add(it) }
        assertTrue(first.playbackMuted)
        assertTrue(output.isEmpty())
        first.sync()
        first.muted = false
        val next = SessionAudio(muteOnConnect = true, resumeMuted = first.muted) { output.add(it) }
        assertFalse(next.playbackMuted)
        next.sync()
        assertEquals(listOf(true, false, false), output)
    }

    @Test fun firstConnectionAndReconnectWhileStoppedStaySilentUntilResume() {
        val output = mutableListOf<Boolean>()
        val audio = SessionAudio { output.add(it) }
        audio.background(allowed = false)
        assertTrue(audio.playbackMuted) // The player inherits this before its first frame.
        audio.sync() // First player became ready after onStop.
        audio.sync() // A replacement player became ready.
        assertFalse(audio.muted)
        assertEquals(listOf(true, true, true), output)
        audio.resume(ready = true)
        assertFalse(output.last())
    }

    @Test fun resumingDuringRedialCannotUnmuteAnUnreadyPlayerOrUndoManualMute() {
        for (allow in listOf(true, false)) {
            val output = mutableListOf<Boolean>()
            val audio = SessionAudio { output.add(it) }
            audio.muted = true // Toolbar mute or permanent audio focus loss.
            audio.background(allowed = allow)
            output.clear()
            audio.resume(ready = false)
            assertTrue(audio.playbackMuted)
            assertTrue(output.isEmpty())
            audio.sync()
            audio.resume(ready = true)
            assertEquals(listOf(true, true), output)
            audio.muted = false
            assertFalse(output.last())
        }
    }

    @Test fun allowingBackgroundPlaybackKeepsTheCurrentAndReplacementPlayerAudible() {
        val output = mutableListOf<Boolean>()
        val audio = SessionAudio { output.add(it) }
        audio.sync()
        audio.background(allowed = true)
        assertFalse(audio.playbackMuted)
        audio.sync()
        assertEquals(listOf(false, false), output)
    }
}
