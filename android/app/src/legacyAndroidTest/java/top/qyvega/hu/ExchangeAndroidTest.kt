package top.qyvega.hu

import android.os.SystemClock
import androidx.test.core.app.ActivityScenario
import org.junit.Assert.*
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

class ExchangeAndroidTest : ExchangeCases() {
    override fun checkpoint(scenario: ActivityScenario<MainActivity>, step: Step) {
        fun awaitJs(expression: String) {
            val deadline=SystemClock.elapsedRealtime()+3000
            do {
                val done=CountDownLatch(1)
                var result: String?=null
                scenario.onActivity { activity ->
                    activity.session!!.web!!.evaluateJavascript(expression) {
                        result=it
                        done.countDown()
                    }
                }
                assertTrue("renderer timeout",done.await(3,TimeUnit.SECONDS))
                if (result=="true") return
                assertEquals(expression,"false",result)
                SystemClock.sleep(16)
            } while (SystemClock.elapsedRealtime()<deadline)
            fail("WebView condition timed out: $expression")
        }

        // Delay only the copy key batch. Let the real window and WebView
        // lose focus before delivering the original arguments, without
        // stubbing the focus APIs, clipboard, renderer or transport.
        val ready="document.hasFocus() && !document.hidden && typeof window.huInput === 'function'"
        val gate = """
            (() => {
                if (!($ready)) return false;
                const original = window.huInput;
                window.huInput = (kind, ...args) => {
                    if (kind !== 'keys' || !args[0].includes(99)) return original(kind, ...args);
                    window.huInput = original;
                    window.deliverCopy = () => {
                        delete window.deliverCopy;
                        original(kind, ...args);
                        return true;
                    };
                };
                return true;
            })()
        """.trimIndent()
        val deliver="typeof window.deliverCopy === 'function' && window.deliverCopy()"
        awaitJs(when (step) {
            Step.READY -> ready
            Step.DELAY -> gate
            Step.DELIVER_BLURRED -> "!document.hasFocus() && !document.hidden && $deliver"
            Step.DELIVER_FOCUSED -> "$ready && $deliver"
        })
    }
}
