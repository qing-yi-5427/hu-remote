package top.qyvega.hu

import org.junit.Assert.*
import org.junit.Test
import java.util.concurrent.CountDownLatch
import java.util.concurrent.FutureTask
import java.util.concurrent.TimeUnit

class ContentAccessTest {
    @Test fun readOnlyAndAReplacementConnectionCannotReviveQueuedWrites() {
        val access = ContentAccess()
        val legacy = checkNotNull(access.snapshot())
        access.rotate()
        assertFalse(access.valid(legacy))
        access.replace(null)
        assertNull(access.snapshot())
        access.replace { true }
        val first = checkNotNull(access.snapshot())
        access.replace(null)
        access.replace { true }
        assertFalse(access.valid(first))
        assertTrue(access.valid(checkNotNull(access.snapshot())))
    }

    @Test fun shapeChangesDoNotInterruptTheGrantButNativeRevocationIsImmediate() {
        val access = ContentAccess()
        var allowed = true
        access.replace { allowed }
        val captured = checkNotNull(access.snapshot())
        assertSame(captured, access.snapshot())
        allowed = false
        assertNull(access.snapshot())
        assertFalse(access.valid(captured))
    }

    @Test fun revocationDuringAProviderCheckCannotDeliverAnOldAcknowledgment() {
        val access = ContentAccess()
        val started = CountDownLatch(1)
        val release = CountDownLatch(1)
        var onWorker = false
        access.replace {
            if (onWorker) {
                started.countDown()
                check(release.await(3, TimeUnit.SECONDS))
            }
            true
        }
        val captured = checkNotNull(access.snapshot())
        onWorker = true
        val result = FutureTask { access.valid(captured) }
        Thread(result).start()
        try {
            assertTrue(started.await(3, TimeUnit.SECONDS))
            access.replace { true }
        } finally { release.countDown() }
        assertFalse(result.get(3, TimeUnit.SECONDS))
    }
}
