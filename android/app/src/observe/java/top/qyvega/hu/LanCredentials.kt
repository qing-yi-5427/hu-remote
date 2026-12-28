package top.qyvega.hu

import android.os.Build
import android.os.SystemClock
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import java.io.Closeable
import java.io.File

internal fun qaEmulator() = Build.HARDWARE in listOf("goldfish", "ranchu")

/** Only a debug instrumented QA emulator may open this FIFO. The writer is
 * run-as under the same Android uid, with a pipe type check on the opened fd.
 * No secret ever travels through a launch argument or an ordinary file. */
internal class LanCredentials private constructor(
    val name: String,
    val secret: ByteArray,
    val pin: ByteArray,
) : Closeable {
    override fun close() {
        secret.fill(0)
        pin.fill(0)
    }

    companion object {
        fun receive(pipe: File): LanCredentials {
            check(BuildConfig.DEBUG && qaEmulator())
            val block = ByteArray(160)
            Os.mkfifo(pipe.absolutePath, 0x180) // 0600
            try {
                val fd = Os.open(pipe.absolutePath, OsConstants.O_RDWR or OsConstants.O_NONBLOCK or
                    OsConstants.O_CLOEXEC or OsConstants.O_NOFOLLOW, 0)
                try {
                    check(OsConstants.S_ISFIFO(Os.fstat(fd).st_mode))
                    val end = SystemClock.elapsedRealtime() + 15_000
                    var n = 0
                    while (n < block.size) {
                        check(SystemClock.elapsedRealtime() < end)
                        try {
                            n += Os.read(fd, block, n, block.size - n).also { check(it > 0) }
                        } catch (e: ErrnoException) {
                            if (e.errno != OsConstants.EAGAIN) throw e
                            SystemClock.sleep(25)
                        }
                    }
                    val user = block[0].toInt()
                    val pass = block[1].toInt()
                    check(user in 1..63 && pass in 1..63)
                    return LanCredentials(String(block, 34, user, Charsets.UTF_8),
                        block.copyOfRange(97, 97 + pass), block.copyOfRange(2, 34))
                } finally {
                    Os.close(fd)
                }
            } finally {
                block.fill(0)
                check(pipe.delete())
            }
        }
    }
}
