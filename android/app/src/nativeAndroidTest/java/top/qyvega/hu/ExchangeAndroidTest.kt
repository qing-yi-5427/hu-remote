package top.qyvega.hu

import androidx.test.core.app.ActivityScenario
import org.junit.Assert.*
import top.qyvega.hu.input.InputTarget

class ExchangeAndroidTest : ExchangeCases() {
    private var deliver: (() -> Unit)? = null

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
