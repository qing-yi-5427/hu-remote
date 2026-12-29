package top.qyvega.hu

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class ProfileRoutingTest {
    private val direct = Profile(
        id = "lab", host = "Fixture.Local", user = "fixture",
        fallback = "Backup.invalid", sshHost = "Secure.invalid", sshUser = "operator",
        mode = "highperf", remember = true,
    )

    @Test fun oldCredentialBindingsStayUnchanged() {
        for (forced in listOf(false, true)) {
            val p = direct.copy(ssh = forced)
            val old = listOf("lab", "fixture.local", 5900, "", "fixture", "account",
                "backup.invalid", 5900, forced, "secure.invalid", "operator", 22)
                .joinToString("") { "$" + it.toString().length + ":" + it }
            assertEquals(old, p.binding())
            assertEquals(forced, p.usesSsh)
            assertFalse(p.canFallbackToSsh)
        }
    }

    @Test fun standardFallbackIsLocalToTheDirectHighPerformanceRoute() {
        assertTrue(direct.allowStandardFallback && direct.canFallbackToStandard)
        val strict = direct.copy(allowStandardFallback = false)
        assertFalse(strict.canFallbackToStandard)
        assertEquals(direct.binding(), strict.binding())
        assertEquals("highperf", strict.session)
        assertTrue(direct.copy(codec = "auto", sshFallback = true).canFallbackToStandard)
        assertFalse(direct.copy(codec = "hevc").canFallbackToStandard)
        assertFalse(direct.copy(ssh = true).canFallbackToStandard)
        assertFalse(direct.copy(mode = "virtual").canFallbackToStandard)
        assertFalse(direct.copy(auth = "control").canFallbackToStandard)
        assertFalse(direct.copy(auth = "observe").canFallbackToStandard)
    }

    @Test fun optionalTunnelStartsDirectAndDoesNotChangeSavedMode() {
        val p = direct.copy(sshFallback = true)
        assertTrue(p.usesSsh && p.canFallbackToSsh)
        assertFalse(p.ssh)
        assertEquals("highperf", p.session)
        val running = p.forTunnel()
        assertTrue(running.ssh && !running.canFallbackToSsh)
        assertEquals("virtual", running.session)
        assertEquals("share", p.copy(mode = "share").forTunnel().session)
        assertEquals("highperf", p.session)
        assertNotEquals(direct.binding(), p.binding())
        assertNotEquals(running.binding(), p.binding())
        assertNotEquals(p.copy(sshPort = 2222).binding(), p.binding())
        assertEquals(p.copy(mode = "share").binding(), p.binding())
    }

    @Test fun forcedSshHasPriorityAndRequestsNeverEnableFallback() {
        val forced = direct.copy(ssh = true, sshFallback = true)
        assertFalse(forced.canFallbackToSsh)
        assertEquals("virtual", forced.session)
        assertEquals(direct.copy(ssh = true).binding(), forced.binding())
        for (auth in listOf("observe", "control")) {
            val p = direct.copy(auth = auth, sshFallback = true)
            assertFalse(p.usesSsh || p.canFallbackToSsh)
            assertTrue(runCatching { p.forTunnel() }.isFailure)
        }
    }
}
