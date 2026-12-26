package top.qyvega.hu

import android.content.ContextWrapper
import android.os.SystemClock
import android.util.Base64
import androidx.test.core.app.ActivityScenario
import androidx.test.platform.app.InstrumentationRegistry
import com.jcraft.jsch.JSch
import com.jcraft.jsch.JSchException
import com.jcraft.jsch.KeyPair
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Assume.assumeTrue
import org.junit.Test
import java.io.ByteArrayOutputStream
import java.io.DataInputStream
import java.net.Socket
import java.security.MessageDigest
import java.util.UUID

/** Requires the explicitly enabled loopback peer from android/tests/ssh_fixture.py. */
class TunnelAndroidTest {
    private val profile = Profile(
        host = "127.0.0.1", port = 5900, user = "fixture",
        ssh = true, sshPort = InstrumentationRegistry.getArguments().getString("huSshPort", "15922").toInt(),
        mode = "share"
    )

    private fun command(text: String = "STATUS"): JSONObject =
        Socket(profile.host, profile.sshPort).use { socket ->
            socket.soTimeout = 8000
            socket.getOutputStream().write(("HUQA/1 " + text + "\n").toByteArray())
            val line = socket.getInputStream().bufferedReader().readLine()
            requireNotNull(line) { "Start the local SSH test peer and reverse TCP 15922" }
            JSONObject(line)
        }

    private fun verifyForward(tunnel: Tunnel) {
        Socket(profile.host, tunnel.port).use { socket ->
            socket.soTimeout = 6000
            val input = DataInputStream(socket.getInputStream())
            fun read(size: Int) = ByteArray(size).also { input.readFully(it) }.toString(Charsets.UTF_8)
            assertEquals("RFB 003.889\n", read(12))
            socket.getOutputStream().write("Hu-echo".toByteArray())
            assertEquals("Hu-loopback", read(11))
        }
    }

    private fun attempts(stats: JSONObject) =
        stats.getInt("none") + stats.getInt("password") + stats.getInt("publicKey")

    @Test fun unreachableDirectAndSecondaryUseVerifiedTunnelOnlyWhenEnabled() {
        val args=InstrumentationRegistry.getArguments()
        assumeTrue(args.getString("huSshFixture")=="true" && args.getString("huMacFixture")=="true")
        assertTrue(isTestEmulator())
        val app=InstrumentationRegistry.getInstrumentation().targetContext
        val target=profile.copy(mode="highperf",ssh=false,sshFallback=true,remember=true,
            fallback="127.0.0.1",fallbackPort=15901)
        val host=command("RESET").getString("server")
        command("ARD")
        val vault=Vault(app)
        Tunnel.trust(app,target,host)
        try {
            ActivityScenario.launch(MainActivity::class.java).use { scenario ->
                scenario.onActivity { it.prefs.set("sync",false); it.open(target,Login("fixture-pass")) }
                val deadline=SystemClock.elapsedRealtime()+19000
                var connected=false
                do {
                    SystemClock.sleep(90)
                    scenario.onActivity { connected=it.session?.ready==true }
                } while (!connected && SystemClock.elapsedRealtime()<deadline)
                scenario.onActivity {
                    val s=requireNotNull(it.session)
                    assertTrue("Didn't switch to SSH",s.route.ssh)
                    assertEquals("virtual",s.route.session)
                    assertTrue("No virtual desktop on SSH",connected)
                    assertEquals(target,s.profile)
                    assertEquals(target,vault.profiles().single { v -> v.id==target.id })
                    assertEquals("fixture-pass",vault.load(target).password)
                    assertTrue(runCatching { vault.load(target.forTunnel()) }.isFailure)
                    s.end()
                    it.prefs.set("sync",true)
                }
            }
            assertEquals(1,command().getInt("forwarded"))
        } finally {
            vault.delete(target.id)
            Tunnel.trust(app,target,null)
            command("RESET")
        }
    }

    @Test
    fun verifyFirstContactChangedKeyPasswordPrivateKeyAndReconnect() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("huSshFixture") == "true")
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val namespace = "test-ssh-" + UUID.randomUUID()
        val context = object : ContextWrapper(app) {
            override fun getSharedPreferences(name: String?, mode: Int) =
                app.getSharedPreferences(namespace, mode)
        }
        val login = Login("fixture-pass")

        fun rejected(candidate: Login = login): Throwable =
            runCatching { Tunnel.open(context, profile, candidate).close() }.exceptionOrNull()
                ?: error("Test tunnel unexpectedly opened")

        try {
            val first = command("RESET")
            val unknown = rejected()
            assertTrue(unknown is UnknownKey)
            assertEquals(first.getString("server"), (unknown as UnknownKey).fingerprint)
            assertEquals(0, attempts(command()))
            Tunnel.trust(context, profile, unknown.fingerprint)

            val running = Tunnel.open(context, profile, login)
            running.use {
                assertTrue(it.isConnected)
                verifyForward(it)
                verifyForward(it)
            }
            assertFalse(running.isConnected)
            val accepted = command()
            assertEquals(2, accepted.getInt("forwarded"))
            assertEquals(1, accepted.getInt("passwordAccepted"))
            assertTrue(rejected(Login("invalid-test-password")) is JSchException)
            assertTrue(command().getInt("rejected") > 0)

            // Include both a traditional PEM key and modern OpenSSH's
            // encrypted Ed25519 format. Neither key ever touches disk.
            for (kind in listOf(KeyPair.RSA, KeyPair.ED25519)) {
                val pair = if (kind == KeyPair.RSA) KeyPair.genKeyPair(JSch(), kind, 2048)
                           else KeyPair.genKeyPair(JSch(), kind)
                try {
                    val digest = MessageDigest.getInstance("SHA-256").digest(pair.publicKeyBlob)
                    command("ALLOW " + Base64.encodeToString(digest, Base64.NO_WRAP or Base64.NO_PADDING))
                    val pass = "hu-fixture-key"
                    val key = ByteArrayOutputStream().also {
                        if (kind == KeyPair.ED25519) pair.writeOpenSSHv1PrivateKey(it, pass.toByteArray())
                        else pair.writePrivateKey(it, pass.toByteArray())
                    }.toByteArray()
                    val withKey = Login(privateKey = key, passphrase = pass)
                    try {
                        Tunnel.open(context, profile, withKey).use(::verifyForward)
                    } finally {
                        withKey.erase()
                    }
                } finally {
                    pair.dispose()
                }
            }
            val keyStats = command()
            assertTrue(keyStats.getInt("publicKey") > 0)
            assertEquals(4, keyStats.getInt("forwarded"))
            val changed = command("ROTATE")
            val optional = profile.copy(ssh = false, sshFallback = true, mode = "highperf")
            assertTrue(runCatching {
                Tunnel.open(context, optional.forTunnel(), login).close()
            }.exceptionOrNull() is ChangedKey)
            assertTrue(runCatching {
                Tunnel.trust(context, optional, changed.getString("server"))
            }.exceptionOrNull() is ChangedKey)
            assertTrue(rejected() is ChangedKey)
            assertEquals(attempts(changed), attempts(command()))
            Tunnel.trust(context, profile, null)
            val reset = rejected()
            assertTrue(reset is UnknownKey)
            assertEquals(changed.getString("server"), (reset as UnknownKey).fingerprint)
            assertEquals(attempts(changed), attempts(command()))
            Tunnel.trust(context, profile, reset.fingerprint)
            Tunnel.open(context, profile, login).use(::verifyForward)
            val final = command()
            assertEquals(5, final.getInt("forwarded"))
            assertEquals(0, final.getInt("denied"))
        } finally {
            app.deleteSharedPreferences(namespace)
        }
    }
}
