package top.qyvega.hu

import java.io.Closeable
import java.io.DataInputStream
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.Socket
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.concurrent.thread

/** Relay opaque UDP payloads between the Windows test peer and the isolated
 * AVD. The production SRTP sender, receiver and address checks run unchanged.
 * The AVD binds the server side on 127.0.0.2, leaving 127.0.0.1:5900/1
 * exclusively to the production receiver, even for matching Mac ports. */
internal class LanDatagrams : Closeable {
    private val closing = AtomicBoolean()
    private val local = InetAddress.getByName("127.0.0.1")
    private val remote = InetAddress.getByName("127.0.0.2")
    private val tcp = Socket()
    private val sockets = arrayOfNulls<DatagramSocket>(2)
    private val reports = arrayOfNulls<Thread>(2)
    @Volatile private var stream: Thread? = null
    @Volatile var failed = false
        private set

    fun start() {
        tcp.connect(InetSocketAddress(local, 15927), 5000)
        tcp.tcpNoDelay = true
        val input = DataInputStream(tcp.getInputStream().buffered(65536))
        val output = tcp.getOutputStream()
        output.write("Hu UDP 1\n".toByteArray())
        stream = thread(name = "Hu QA datagrams", isDaemon = true) {
            val packet = DatagramPacket(ByteArray(4096), 0)
            try {
                while (!closing.get()) {
                    val channel = input.readUnsignedByte()
                    val source = input.readUnsignedShort()
                    val length = input.readUnsignedShort()
                    check(channel in 0..1 && source in 1024..65535 && length in 1..4096)
                    input.readFully(packet.data, 0, length)
                    val udp = sockets[channel] ?: DatagramSocket(source,remote).apply {
                        sockets[channel] = this
                        connect(local, 5900 + channel)
                        val socket = this
                        reports[channel] = thread(name = "Hu QA feedback $channel", isDaemon = true) {
                            val bytes = ByteArray(4099)
                            bytes[0] = channel.toByte()
                            val response = DatagramPacket(bytes, 3, 4096)
                            try {
                                while (!closing.get()) {
                                    response.length = 4096
                                    socket.receive(response)
                                    val n = response.length
                                    if (n == 0) continue
                                    bytes[1] = (n ushr 8).toByte()
                                    bytes[2] = n.toByte()
                                    synchronized(output) { output.write(bytes, 0, n + 3) }
                                }
                            } catch (_: Exception) {
                                if (!closing.get()) failed = true
                            }
                        }
                    }
                    check(udp.localPort == source)
                    packet.address = local
                    packet.port = 5900 + channel
                    packet.length = length
                    udp.send(packet)
                }
            } catch (_: Exception) {
                if (!closing.get()) failed = true
            } finally {
                sockets.forEach { it?.close() }
            }
        }
    }

    override fun close() {
        if (!closing.compareAndSet(false, true)) return
        tcp.close()
        stream?.join(2000)
        sockets.forEach { it?.close() }
        reports.forEach { it?.join(2000) }
        check(stream?.isAlive != true && reports.none { it?.isAlive == true })
    }
}
