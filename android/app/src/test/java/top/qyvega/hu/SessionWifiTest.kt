package top.qyvega.hu

import org.junit.Test

class SessionWifiTest {
    private val hp = mapOf("codec" to "h264", "encrypted" to true, "fps" to 0)

    @Test fun lowLatencyIsOnByDefaultAndHonorsTheExistingPreference() {
        val saved = mutableMapOf<String, Boolean>()
        fun enabled() = readLowLatencyWifi { key, default -> saved.getOrDefault(key, default) }

        check(enabled())
        saved["lowLatencyWifi"] = false
        check(!enabled())
        saved["lowLatencyWifi"] = true
        check(enabled())
    }

    private class Radio {
        var available = true
        var requests = 0
        var releases = 0
        val policy = SessionWifi({ available }) {
            requests++
            AutoCloseable { releases++ }
        }
    }

    @Test fun aStaticHpDesktopStaysReadyWithoutLockChurn() {
        val radio = Radio()
        val wifi = radio.policy
        wifi.sync(true, true, null)
        wifi.sync(true, true, hp + ("codec" to "unknown"))
        wifi.sync(true, true, hp + ("codec" to "standard"))
        wifi.sync(true, true, hp + ("encrypted" to false))
        wifi.sync(false, true, hp)
        wifi.sync(true, false, hp)
        check(radio.requests == 0)
        repeat(60) { wifi.sync(true, true, hp) }
        wifi.sync(true, true, hp + ("fps" to 60))
        check(radio.requests == 1 && radio.releases == 0)
        wifi.sync(true, true, hp + ("codec" to "standard"))
        check(radio.releases == 1)
    }

    @Test fun focusPipLockNetworkAndDisconnectReleaseImmediatelyOnTransition() {
        val radio = Radio()
        val wifi = radio.policy
        val hevc = hp + ("codec" to "hevc")
        wifi.sync(true, true, hevc)
        wifi.sync(true, false, hevc) // No focus, app locked, paused or in PiP.
        wifi.pause()
        check(radio.releases == 1)
        wifi.sync(true, true, hevc)
        radio.available = false // Screen locked, off or no longer on Wi-Fi.
        wifi.sync(true, true, hevc)
        check(radio.releases == 2)
        radio.available = true
        wifi.sync(true, true, hp)
        wifi.sync(false, true, hp)
        check(radio.releases == 3)
        wifi.sync(true, true, hp)
        wifi.close()
        wifi.close()
        wifi.sync(true, true, hp) // Stale stats after teardown.
        check(radio.requests == 4 && radio.releases == 4)
    }

    @Test fun denialMissingServiceAndTransportErrorsAreOptional() {
        for (failure in listOf(null, SecurityException(), UnsupportedOperationException())) {
            var attempts = 0
            val wifi = SessionWifi({ true }) {
                attempts++
                if (failure != null) throw failure
                null
            }
            repeat(8) { wifi.sync(true, true, hp) }
            wifi.close()
            check(attempts == 1)
        }
        val blocked = SessionWifi({ throw SecurityException() }) { throw AssertionError("unexpected request") }
        blocked.sync(true, true, hp)
        blocked.close()
    }

    @Test fun aFailedReleaseCannotStackRequestsAndTeardownRetries() {
        var requests = 0
        var attempts = 0
        val wifi = SessionWifi({ true }) {
            requests++
            AutoCloseable { if (++attempts == 1) throw SecurityException() }
        }
        wifi.sync(true, true, hp)
        wifi.pause()
        wifi.pause()
        wifi.sync(true, true, hp)
        check(attempts == 1)
        wifi.close()
        wifi.close()
        check(requests == 1 && attempts == 2)
    }

    @Test fun finalCloseRetriesItsOwnFirstFailureOnlyOnce() {
        var attempts = 0
        val wifi = SessionWifi({ true }) {
            AutoCloseable { if (++attempts == 1) throw SecurityException() }
        }
        wifi.sync(true, true, hp)
        wifi.close()
        check(attempts == 2)
        wifi.close()
        wifi.pause()
        check(attempts == 2)
    }

    @Test fun persistentReleaseFailuresAreBoundedEvenWithRepeatedLifecycleEvents() {
        for (pauseFirst in listOf(false, true)) {
            var attempts = 0
            val wifi = SessionWifi({ true }) {
                AutoCloseable { attempts++; throw SecurityException() }
            }
            wifi.sync(true, true, hp)
            if (pauseFirst) repeat(3) { wifi.pause() }
            check(attempts == if (pauseFirst) 1 else 0)
            repeat(3) { wifi.close(); wifi.pause() }
            check(attempts == 2)
        }
    }

    @Test fun aReentrantCloseDuringPauseCannotNestReleasesOrAcquireAgain() {
        var requests = 0
        var attempts = 0
        var nested = false
        lateinit var wifi: SessionWifi
        wifi = SessionWifi({ true }) {
            requests++
            AutoCloseable {
                if (++attempts == 1) {
                    wifi.sync(true, true, hp)
                    wifi.close()
                    nested = attempts != 1
                    throw SecurityException()
                }
            }
        }
        wifi.sync(true, true, hp)
        wifi.pause()
        wifi.close()
        check(!nested && requests == 1 && attempts == 2)
    }
}
