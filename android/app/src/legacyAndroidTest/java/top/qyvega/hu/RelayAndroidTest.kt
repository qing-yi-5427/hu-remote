package top.qyvega.hu

import android.content.ContextWrapper
import android.util.Log
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.DataInputStream
import java.io.File
import java.io.IOException
import java.io.OutputStream
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.ServerSocket
import java.net.Socket
import java.net.URI
import java.nio.ByteBuffer
import java.security.KeyPairGenerator
import javax.crypto.Cipher
import javax.crypto.Mac
import javax.crypto.spec.IvParameterSpec
import javax.crypto.spec.SecretKeySpec
import kotlin.experimental.xor

/** Exercise the packaged JNI library and its private trust store on loopback. */
class RelayAndroidTest {
    private val host = "127.0.0.1"

    @Test
    fun verifyOriginIdentityAndBidirectionalTransport() {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val temp = java.nio.file.Files.createTempDirectory(app.cacheDir.toPath(), "relay-qa-").toFile()
        val context = object : ContextWrapper(app) {
            override fun getNoBackupFilesDir(): File = temp
        }
        try {
            ServerSocket(0, 1, InetAddress.getByName(host)).use { destination ->
                destination.soTimeout = 5000
                val port = destination.localPort
                Relay.start(context, host, port, allowSshFallback = true).use { relay ->
                    val url = URI(relay.baseUrl)
                    assertEquals(host, url.host)
                    assertTrue(url.path.matches(Regex("/[a-f0-9]{32}/")))
                    assertEquals(404, post(url, "media-stats", origin = "https://example.invalid"))
                    assertEquals(200, post(url, "media-stats"))
                    assertEquals(503, post(url, "host-identity"))
                    Socket(host, url.port).use { ws ->
                        val input = upgrade(ws, url, "wire", "binary")
                        val output = ws.getOutputStream()
                        destination.accept().use { peer ->
                            peer.soTimeout = 5000
                            peer.getOutputStream().write(byteArrayOf(42))
                            assertArrayEquals(byteArrayOf(42), frame(input))
                            assertEquals(200, post(url, "route-info"))
                            val generator = KeyPairGenerator.getInstance("RSA").apply { initialize(2048) }
                            val first = generator.generateKeyPair().public.encoded
                            val second = generator.generateKeyPair().public.encoded
                            assertEquals(403, post(url, "host-identity"))
                            assertEquals(204, post(url, "host-identity", first))
                            assertEquals(204, post(url, "host-identity", first))
                            assertEquals(403, post(url, "host-identity", second))
                            assertFalse(relay.claimSshFallback())
                            Relay.forget(context, host, port)
                            assertEquals(204, post(url, "host-identity", second))
                            send(output, byteArrayOf(6))
                            assertEquals(6, peer.getInputStream().read())
                            relay.close()
                            try {
                                assertEquals(-1, peer.getInputStream().read())
                            } catch (_: java.net.SocketException) {
                                // The socket may reset instead of EOF.
                            }
                        }
                    }
                }
            }
        } finally {
            temp.deleteRecursively()
        }
    }

    @Test
    fun optionalSshIsClaimableOnlyAfterNativeDialFailure() {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val local = InetAddress.getByName(host)
        val port = ServerSocket(0, 1, local).use { it.localPort }
        val p = Profile(host = host, port = port, sshFallback = true)
        assertEquals(p, Profile.fromJson(p.toJson()))
        val previous = p.toJson().also { it.remove("sshFallback") }
        assertEquals(p.copy(sshFallback = false), Profile.fromJson(previous))
        assertFalse(Profile.fromJson(p.toJson().put("ssh", true)).canFallbackToSsh)
        for (allowed in listOf(false, true)) {
            val relay = Relay.start(app, host, port, allowSshFallback = allowed)
            relay.use {
                assertFalse(relay.claimSshFallback())
                val url = URI(relay.baseUrl)
                Socket(host, url.port).use { wire ->
                    val input = upgrade(wire, url, "wire", "binary")
                    assertEquals(0x88, input.readUnsignedByte())
                    assertEquals(6, input.readUnsignedByte())
                    assertEquals(4101, input.readUnsignedShort())
                    assertEquals(allowed, relay.claimSshFallback())
                    assertFalse(relay.claimSshFallback())
                }
            }
            assertFalse(relay.claimSshFallback())
        }
    }

    @Test
    fun nativeSrtpIngressDeliversAuthenticatedBatches() = verifyMedia(host)

    @Test
    fun nativeSrtpIpv6Loopback() = verifyMedia("::1")

    private fun verifyMedia(remote: String) {
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        // The WebView origin stays on IPv4. Both the ARD control peer and
        // authenticated UDP media must follow the negotiated address family.
        val local = InetAddress.getByName(remote)
        ServerSocket(0, 1, local).use { target ->
            target.soTimeout = 5000
            Relay.start(context, remote, target.localPort).use { relay ->
                val url = URI(relay.baseUrl)
                Socket(host, url.port).use { wire ->
                    val input = upgrade(wire, url, "wire", "binary")
                    target.accept().use { peer ->
                        peer.getOutputStream().write(byteArrayOf(42))
                        assertArrayEquals(byteArrayOf(42), frame(input))
                        Socket(host, url.port).use { media ->
                            val batches = upgrade(media, url, "media", "ard-media-native-v2")
                            DatagramSocket(0, local).use { source ->
                                source.connect(local, 5901)
                                ingress(media.getOutputStream(), batches, source)
                            }
                        }
                    }
                }
            }
        }
    }

    private fun ingress(output: OutputStream, input: DataInputStream, source: DatagramSocket) {
        val master = ByteArray(46) { (it + 1).toByte() }
        send(output, byteArrayOf(3, 0, 0, 0, 1) + master + master + master + master)
        assertArrayEquals(byteArrayOf(4, 0, 0, 0, 1), frame(input))
        send(output, byteArrayOf(6, 0, 0, 0, 1))
        val payload = 1200
        val burst = 24
        val warm = 6
        val measured = 80
        // Precompute fixtures outside the timed section. Each sample sends
        // one burst, then waits for the last verified packet of that burst.
        val fixtures = packets(master, (warm + measured) * burst, payload)
        val samples = LongArray(measured)
        var total = 0
        var batches = 0
        repeat(warm + measured) { group ->
            val start = System.nanoTime()
            repeat(burst) { i ->
                val packet = fixtures[group * burst + i]
                source.send(DatagramPacket(packet, packet.size))
            }
            while (total < (group + 1) * burst) {
                val bytes = ByteBuffer.wrap(frame(input))
                check(bytes.get().toInt() == 5 && bytes.int == 0)
                while (bytes.hasRemaining()) {
                    check(bytes.int == 1 && bytes.get().toInt() == 1)
                    check(bytes.short.toInt() == 12 + payload)
                    val p = bytes.position()
                    check(bytes.getShort(p + 2).toInt() == total)
                    check(bytes.getInt(p + 12) == total && bytes.get(p + 11 + payload).toInt() == 42)
                    bytes.position(p + 12 + payload)
                    total++
                }
                if (group >= warm) batches++
            }
            if (group >= warm) samples[group - warm] = System.nanoTime() - start
        }
        assertEquals(fixtures.size, total)
        samples.sort()
        val rate = measured * burst * payload * 8000L / samples.sum()
        val p95 = samples[measured * 95 / 100 - 1] / 1000
        Log.i("HuRelayQA", "packets=${measured * burst} payload=$payload batches=$batches " +
            "burst=$burst p95Us=$p95 throughputMbps=$rate ipv6=${source.inetAddress is java.net.Inet6Address}")
    }

    // Independent JCA producer, following the synthetic SRTP wire fixture.
    private fun packets(master: ByteArray, count: Int, size: Int): Array<ByteArray> {
        val aes = Cipher.getInstance("AES/CTR/NoPadding")
        fun derive(label: Int, n: Int): ByteArray {
            val iv = master.copyOfRange(32, 46).copyOf(16)
            iv[7] = iv[7] xor label.toByte()
            aes.init(Cipher.ENCRYPT_MODE, SecretKeySpec(master, 0, 32, "AES"), IvParameterSpec(iv))
            return aes.doFinal(ByteArray(n))
        }
        val key = SecretKeySpec(derive(0, 32), "AES")
        val mac = Mac.getInstance("HmacSHA1").apply { init(SecretKeySpec(derive(1, 20), "HmacSHA1")) }
        val salt = derive(2, 14)
        val payload = ByteBuffer.wrap(ByteArray(size) { 42 })
        return Array(count) { index ->
            val iv = ByteBuffer.allocate(16).putInt(4, 5391).putShort(12, index.toShort()).array()
            for (i in salt.indices) iv[i] = iv[i] xor salt[i]
            aes.init(Cipher.ENCRYPT_MODE, key, IvParameterSpec(iv))
            val body = ByteBuffer.allocate(size + 22).apply {
                putShort(0x807b.toShort())
                putShort(index.toShort())
                putInt(index * 400)
                putInt(5391)
                put(aes.doFinal(payload.putInt(0, index).array()))
            }
            mac.update(body.array(), 0, size + 12)
            body.put(mac.doFinal(ByteArray(4)), 0, 10).array()
        }
    }

    private fun upgrade(socket: Socket, url: URI, path: String, protocol: String): DataInputStream {
        socket.soTimeout = 5000
        socket.tcpNoDelay = true
        val upgrade = "GET ${url.path}$path HTTP/1.1\r\n" +
            "Host: ${url.authority}\r\nOrigin: http://${url.authority}\r\n" +
            "Connection: Upgrade\r\nUpgrade: websocket\r\n" +
            "Sec-WebSocket-Version: 13\r\n" +
            "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n" +
            "Sec-WebSocket-Protocol: $protocol\r\n\r\n"
        socket.getOutputStream().write(upgrade.toByteArray())
        return DataInputStream(socket.getInputStream().buffered()).also { assertEquals(101, status(it)) }
    }

    private fun send(output: OutputStream, bytes: ByteArray) {
        val mask = byteArrayOf(1, 2, 3, 4)
        val length = if (bytes.size < 126) byteArrayOf((128 + bytes.size).toByte())
            else byteArrayOf(254.toByte(), (bytes.size shr 8).toByte(), bytes.size.toByte())
        val body = ByteArray(bytes.size) { bytes[it] xor mask[it % 4] }
        output.write(byteArrayOf(0x82.toByte()) + length + mask + body)
    }

    private fun frame(input: DataInputStream): ByteArray {
        check(input.readUnsignedByte() == 0x82)
        val n = when (val size = input.readUnsignedByte()) {
            126 -> input.readUnsignedShort()
            127 -> input.readLong().also { check(it in 1..65536) }.toInt()
            else -> size
        }
        return ByteArray(n).also { input.readFully(it) }
    }

    private fun post(
        url: URI, name: String, data: ByteArray = byteArrayOf(),
        origin: String = "http://${url.authority}"
    ): Int = Socket(host, url.port).use { client ->
        client.soTimeout = 5000
        val head = "POST ${url.path}$name HTTP/1.1\r\n" +
            "Host: ${url.authority}\r\nOrigin: $origin\r\nContent-Length: ${data.size}\r\n" +
            "Connection: close\r\n\r\n"
        client.getOutputStream().apply {
            write(head.toByteArray())
            write(data)
        }
        status(DataInputStream(client.getInputStream()))
    }

    private fun status(input: DataInputStream): Int {
        val response = StringBuilder()
        while (response.length < 8192) {
            response.append(input.readUnsignedByte().toChar())
            if (response.endsWith("\r\n\r\n")) return response.substring(9, 12).toInt()
        }
        throw IOException("Invalid local HTTP response")
    }
}
