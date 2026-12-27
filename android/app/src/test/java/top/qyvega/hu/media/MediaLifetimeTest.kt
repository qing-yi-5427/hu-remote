package top.qyvega.hu.media

import org.junit.Test

class MediaLifetimeTest {
    @Test fun eglTeardownSkipsUnownedResourcesAndContinuesAfterEachFailure() {
        val before = MediaLifetime.releaseErrors.get()
        val released = mutableListOf<String>()
        MediaLifetime.releaseEgl(false) { throw AssertionError("context was never bound") }
        MediaLifetime.releaseEgl(true) {
            released.add("surface")
            false
        }
        MediaLifetime.releaseEgl(true) {
            released.add("context")
            error("driver failure")
        }
        MediaLifetime.releaseEgl(true) { released.add("thread") }
        MediaLifetime.releaseEgl(true) { released.add("display") }
        check(released == listOf("surface", "context", "thread", "display"))
        check(MediaLifetime.releaseErrors.get() == before + 2)
    }

    @Test fun textureWrapperReleasedOnceEvenWhenCloseOvertakesStart() {
        val released = mutableListOf<Any>()
        val surface = DecoderSurface<Any> { released.add(it) }
        val first = Any()
        val duplicate = Any()
        val queued = Any()
        val refused = Any()
        check(surface.take(first, closed = false))
        check(!surface.take(first, closed = false))
        check(!surface.take(duplicate, closed = false))
        check(released == listOf(duplicate))
        surface.close()
        surface.close()
        check(!surface.take(queued, closed = true))
        surface.reject(refused)
        check(released == listOf(duplicate, first, queued, refused))
    }

    @Test fun holderRetainsBorrowedSurfaceAcrossCloseAndRejectedStarts() {
        val borrowed = DecoderSurface<Any>(null)
        val holder = Any()
        check(borrowed.take(holder, closed = false))
        check(!borrowed.take(holder, closed = false))
        borrowed.close()
        check(!borrowed.take(holder, closed = true))
        borrowed.reject(holder)
    }

    @Test fun failedAttachmentRollsBackWithoutMaskingOriginalFailure() {
        val before = MediaLifetime.releaseErrors.get()
        val failure = IllegalArgumentException("attach")
        var rolledBack = 0
        val thrown = runCatching {
            MediaLifetime.initialize<Unit>({
                rolledBack++
                error("detach")
            }) { throw failure }
        }.exceptionOrNull()
        check(thrown === failure && rolledBack == 1)
        check(MediaLifetime.releaseErrors.get() == before + 1)
        check(MediaLifetime.initialize({ rolledBack++ }) { 42 } == 42 && rolledBack == 1)
    }
}
