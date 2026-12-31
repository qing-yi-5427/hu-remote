package top.qyvega.hu

import android.content.ClipData
import android.content.ClipboardManager
import androidx.test.core.app.ActivityScenario
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test
import top.qyvega.hu.input.InputTarget

class ExchangeAndroidTest : ExchangeCases() {
    private var deliver: (() -> Unit)? = null

    @Test fun pasteImmediatelyAfterLocalCopy() {
        val args = InstrumentationRegistry.getArguments()
        assumeTrue(args.getString("huMacFixture") == "true" && args.getString("huSyntheticClipboard") == "true")
        assertTrue(isTestEmulator())
        val host = Profile(host="127.0.0.1", port=15900, user="fixture", mode="share", label="Hu Loopback")
        val clip = ctx.getSystemService(ClipboardManager::class.java)
        Relay.forget(ctx, host.host, host.port)
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            scenario.onActivity { it.prefs.set("sync", true); it.open(host, Login("fixture-pass")) }
            scenario.until("foreground original display") {
                it.hasWindowFocus() && it.session?.web?.acceptsInput == true && it.session?.exchange?.permitted == true
            }
            scenario.onActivity {
                val web = checkNotNull(it.session?.web)
                // A fast Cmd+C, Cmd+V on the Mac must still work when the
                // tablet clipboard is empty and the copy reply is in flight.
                clip.clearPrimaryClip()
                assertTrue(web.shortcut("Cmd+C"))
                var allowed = false
                checkNotNull(web.pipe.target).beforePaste { ok -> allowed = ok }
                assertTrue(allowed)
                // One UI turn. The system copy is current, its listener cannot have run.
                clip.setPrimaryClip(ClipData.newPlainText("fixture", "Hu·paste\n新副本 📋"))
                assertTrue(web.shortcut("Cmd+V"))
            }
            // The peer asks twice only if V followed the fresh text. A single
            // refill completes the exchange and triggers a normal change notice.
            scenario.until("new text before paste and exactly one refill") {
                clip.primaryClip?.getItemAt(0)?.text?.toString() == "Hu·paste-ok"
            }
            scenario.onActivity {
                val session = checkNotNull(it.session)
                val exchange = session.exchange
                val value = "Hu→Mac"
                clip.setPrimaryClip(ClipData.newPlainText("fixture", value))
                exchange.syncLocal(false)
                val first = checkNotNull(exchange.textRefillPermit())
                assertTrue(first(value))
                assertFalse(first("different"))
                exchange.onFocusLost()
                exchange.onFocus()
                assertFalse(first(value))
                val current = checkNotNull(exchange.textRefillPermit())
                assertTrue(current(value))
                clip.setPrimaryClip(ClipData.newPlainText("fixture", "Hu·paste-private"))
                assertFalse(current(value))
                exchange.setClipboardSync(false)
                assertNull(exchange.textRefillPermit())
                assertTrue(session.web!!.shortcut("Cmd+V"))
                session.command("remote")
            }
            scenario.until("manual read still works with sync off") {
                clip.primaryClip?.getItemAt(0)?.text?.toString() in setOf("Hu·paste-ok", "Hu→Mac")
            }
            scenario.onActivity {
                clip.clearPrimaryClip()
                it.prefs.set("sync", true)
                it.session!!.end()
            }
        }
    }

    override fun checkpoint(scenario: ActivityScenario<MainActivity>, step: Step) {
        val focused = step != Step.DELIVER_BLURRED
        scenario.until("input focus") {
            val web = it.session?.web ?: return@until false
            web.isShown && web.hasWindowFocus() == focused && (!focused || web.acceptsInput)
        }
        scenario.onActivity { activity ->
            val pipe = checkNotNull(activity.session?.web).pipe
            when (step) {
                Step.READY -> Unit
                Step.DELAY -> {
                    // Delay exactly one issued shortcut immediately before JNI.
                    // Keep real Android focus changes, clipboard events and ARD.
                    val target = checkNotNull(pipe.target)
                    pipe.target = object : InputTarget by target {
                        private var id = 0L
                        override fun copy(id: Long, accepted: Boolean) {
                            assertTrue(accepted)
                            this.id = id
                        }
                        override fun keys(edges: IntArray): Boolean {
                            if (99 !in edges) return target.keys(edges)
                            pipe.target = target
                            check(id != 0L && deliver == null)
                            deliver = {
                                target.copy(id, true)
                                assertTrue(target.keys(edges))
                            }
                            return true
                        }
                    }
                }
                Step.DELIVER_BLURRED, Step.DELIVER_FOCUSED -> checkNotNull(deliver).also { deliver = null }.invoke()
            }
        }
    }
}
