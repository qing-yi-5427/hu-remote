package top.qyvega.hu

import android.os.SystemClock
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.View
import androidx.test.core.app.ActivityScenario
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test

class SessionDockAndroidTest {
    private fun MainActivity.control(name: String): View? {
        val views = arrayListOf<View>()
        root.findViewsWithText(views,t(name),View.FIND_VIEWS_WITH_CONTENT_DESCRIPTION)
        return views.firstOrNull { it.isShown && it.contentDescription == t(name) }
    }

    private fun MainActivity.drag(name: String, dx: Int, dy: Int, cancel: Boolean = false) {
        val v = requireNotNull(control(name))
        val pos = IntArray(2)
        v.getLocationInWindow(pos)
        val x = pos[0] + v.width/2f
        val y = pos[1] + v.height/2f
        val start = SystemClock.uptimeMillis()
        fun point(action: Int, offset: Float) {
            val event = MotionEvent.obtain(start,start + (offset*50).toLong(),action,
                x + dp(dx)*offset,y + dp(dy)*offset,0)
            try { assertTrue(window.decorView.dispatchTouchEvent(event)) }
            finally { event.recycle() }
        }
        point(MotionEvent.ACTION_DOWN,0f)
        point(MotionEvent.ACTION_MOVE,.8f)
        point(if (cancel) MotionEvent.ACTION_CANCEL else MotionEvent.ACTION_UP,1f)
    }

    @Test fun pullDownMoreTimeoutAndTwoStepBack() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("huMacFixture")=="true")
        assertTrue(isTestEmulator())
        val runner = InstrumentationRegistry.getInstrumentation()
        val profile = Profile(host="127.0.0.1",port=15900,user="fixture",mode="share",label="Dock")
        Relay.forget(runner.targetContext,profile.host,profile.port)
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            fun await(label: String, condition: (MainActivity) -> Boolean) {
                val deadline = SystemClock.uptimeMillis() + 12000
                do {
                    var ok = false
                    scenario.onActivity { ok = condition(it) }
                    if (ok) return
                    SystemClock.sleep(75)
                } while (SystemClock.uptimeMillis() < deadline)
                fail(label)
            }
            fun connect(observe: Boolean) {
                scenario.onActivity { a ->
                    a.prefs.set("sync",false)
                    a.open(profile.copy(readOnly=observe),Login("fixture-pass"))
                }
                await("small grip at launch") {
                    it.session?.ready == true && it.hasWindowFocus() &&
                        it.control("会话工具")?.isLaidOut == true && it.control("更多") == null
                }
            }
            connect(false)
            scenario.onActivity { a ->
                a.drag("会话工具",0,42,cancel=true)
                assertNull(a.control("更多"))
                a.drag("会话工具",64,2)
                assertNull(a.control("更多"))
                a.drag("会话工具",1,42)
                assertNotNull(a.control("更多"))
                assertTrue(a.dialogs.isEmpty())
                assertTrue(a.control("收起工具栏")!!.performClick())
                assertNull(a.control("更多"))
            }
            runner.sendKeyDownUpSync(KeyEvent.KEYCODE_BACK)
            await("Back opens tools without dialog") { it.control("更多") != null && it.dialogs.isEmpty() }
            scenario.onActivity { assertTrue(it.control("更多")!!.performClick()) }
            await("More opens details") { a -> a.dialogs.any { it.isShowing } }
            runner.sendKeyDownUpSync(KeyEvent.KEYCODE_BACK)
            await("Back dismisses only the dialog") { it.hasWindowFocus() && it.dialogs.isEmpty() && it.session?.ready==true }
            scenario.onActivity { it.session!!.showTools() }
            await("automatic collapse") { it.control("会话工具") != null && it.control("更多") == null }
            runner.sendKeyDownUpSync(KeyEvent.KEYCODE_BACK)
            await("Back expands again") { it.control("断开连接") != null && it.dialogs.isEmpty() }
            runner.sendKeyDownUpSync(KeyEvent.KEYCODE_BACK)
            await("second Back disconnects") { it.session == null && it.dialogs.isEmpty() }
            connect(true)
            scenario.onActivity { a ->
                a.drag("会话工具",0,45)
                assertNull(a.control("软键盘"))
                assertTrue(a.control("断开连接")!!.performClick())
                assertNull(a.session)
                assertTrue(a.dialogs.isEmpty())
                a.prefs.set("sync",true)
            }
        }
    }
}
