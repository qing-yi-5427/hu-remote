package top.qyvega.hu.input

import android.annotation.SuppressLint
import android.os.Build
import android.os.SystemClock
import android.view.InputDevice
import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.ViewGroup
import android.view.WindowManager
import android.view.accessibility.AccessibilityNodeInfo
import android.view.inputmethod.EditorInfo
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.test.core.app.ActivityScenario
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/** Real WebView and Android input adapters, local synthetic RFB. No network or service enrollment. */
@RunWith(AndroidJUnit4::class)
class InputAndroidTest {
    private val instrument = InstrumentationRegistry.getInstrumentation()
    private lateinit var view: RemoteWebView

    @Test
    @SuppressLint("SetJavaScriptEnabled")
    fun hardwareKeyboardImeMouseAndSessionScope() {
        val script = instrument.targetContext.assets.open("input.js").bufferedReader().use { it.readText() }
        ActivityScenario.launch(InputTestActivity::class.java).use { scenario ->
            val loaded = CountDownLatch(1)
            val focused = CountDownLatch(1)
            scenario.onActivity { activity ->
                view = RemoteWebView(activity)
                activity.setContentView(view)
                view.settings.apply {
                    blockNetworkLoads = true
                    allowFileAccess = false
                    allowContentAccess = false
                    javaScriptEnabled = true
                }
                view.webViewClient = object : WebViewClient() {
                    override fun onPageFinished(view: WebView, url: String) { loaded.countDown() }
                }
                if (view.hasWindowFocus()) focused.countDown()
                else view.viewTreeObserver.addOnWindowFocusChangeListener { if (it) focused.countDown() }
                view.loadDataWithBaseURL("https://hu-input.invalid/", fixture(script), "text/html", "UTF-8", null)
            }
            try {
                assertTrue("Test WebView did not load", loaded.await(15,TimeUnit.SECONDS))
                assertTrue("Test window has no focus", focused.await(10,TimeUnit.SECONDS))
                assertEquals("true", js("typeof window.huInput === 'function'"))
                scenario.onActivity {
                    view.remoteInput = true
                    assertTrue(view.acceptsInput)
                    assertFalse(view.acceptsShortcuts)
                    checkKeyboard()
                }
                assertEquals("[65515,65289,-65289,-65515,65507,32,-32,-65507]", js("window.keys.splice(0)"))
                for (layout in ModifierLayout.entries) {
                    scenario.onActivity {
                        view.inputOptions = InputOptions(modifierLayout = layout)
                        for (code in listOf(KeyEvent.KEYCODE_CTRL_LEFT, KeyEvent.KEYCODE_META_LEFT,
                            KeyEvent.KEYCODE_ALT_LEFT)) {
                            assertTrue(view.handleRemoteKey(key(code)))
                            assertTrue(view.handleRemoteKey(key(KeyEvent.KEYCODE_TAB)))
                            assertTrue(view.handleRemoteKey(key(KeyEvent.KEYCODE_TAB, up = true)))
                            assertTrue(view.handleRemoteKey(key(code, up = true)))
                        }
                    }
                    val chords = layout.code.flatMap { target ->
                        val sym = when (target) {
                            'c' -> 0xffe3
                            'm' -> 0xffeb
                            'o' -> 0xffe9
                            else -> error("Invalid modifier")
                        }
                        listOf(sym, 0xff09, -0xff09, -sym)
                    }
                    assertEquals(layout.code, chords.joinToString(",", "[", "]"), js("window.keys.splice(0)"))
                }
                scenario.onActivity {
                    // A live layout change must release the *old* symbol, even without a key-up.
                    view.inputOptions = InputOptions(modifierLayout = ModifierLayout.MCO)
                    assertTrue(view.handleRemoteKey(key(KeyEvent.KEYCODE_CTRL_RIGHT)))
                    view.inputOptions = InputOptions()
                    assertTrue(view.handleRemoteKey(key(KeyEvent.KEYCODE_CTRL_RIGHT)))
                    assertTrue(view.handleRemoteKey(key(KeyEvent.KEYCODE_CTRL_RIGHT, up = true)))
                }
                assertEquals("[65516,-65516,65508,-65508]", js("window.keys.splice(0)"))
                scenario.onActivity {
                    view.inputOptions = InputOptions(keyboardPointer = true, modifierLayout = ModifierLayout.MCO)
                    checkTvKeyboardChord(KeyEvent.KEYCODE_META_LEFT, KeyEvent.KEYCODE_DPAD_LEFT, 9999)
                    checkTvKeyboardChord(KeyEvent.KEYCODE_CTRL_LEFT, KeyEvent.KEYCODE_ENTER, KeyCharacterMap.VIRTUAL_KEYBOARD)
                }
                assertEquals("[65507,65361,-65507,-65361,65515,65293,-65515,-65293]", js("window.keys.splice(0)"))
                assertEquals("[]", js("window.buttons.splice(0)"))
                scenario.onActivity {
                    for (code in listOf(KeyEvent.KEYCODE_DPAD_RIGHT, KeyEvent.KEYCODE_DPAD_CENTER)) {
                        assertTrue(view.handleRemoteKey(key(code, source = InputDevice.SOURCE_DPAD)))
                        assertTrue(view.handleRemoteKey(key(code, up = true, source = InputDevice.SOURCE_DPAD)))
                    }
                    view.inputOptions = InputOptions()
                }
                assertEquals("[]", js("window.keys.splice(0)"))
                assertEquals("[1,0]", js("window.buttons.splice(0)"))
                assertEquals("true", js("window.moves.splice(0).length > 0"))
                scenario.onActivity { checkEditor() }
                assertEquals(
                    listOf(0x1004e92,-0x1004e92,0x101f600,-0x101f600,65288,-65288,97,-97,
                        65515,99,-99,-65515).joinToString(",", "[", "]"), js("window.keys.splice(0)"),
                )
                scenario.onActivity { checkComposition() }
                val expected = listOf(97,-97,65293,-65293,65515,65289,-65515,-65289,65507,32,-32,-65507) +
                    if (Build.VERSION.SDK_INT >= 34) listOf(0x1004e92,-0x1004e92) else emptyList()
                assertEquals(expected.joinToString(",","[","]"),js("window.keys.splice(0)"))
                scenario.onActivity { checkMixedInput() }
                assertEquals(
                    listOf(65515,97,-97,-65515,113,-113,
                        104,-104,65293,-65293,120,-120,65289,-65289,
                        65513,65515,65307,-65307,-65515,-65513,122,-122)
                        .joinToString(",","[","]"),js("window.keys.splice(0)"),
                )
                js("window.moves=[]")
                scenario.onActivity { checkSystemBackCancellation() }
                assertEquals("[]", js("window.buttons.splice(0)"))
                assertEquals("[]", js("window.moves.splice(0)"))
                scenario.onActivity { checkPointer() }
                assertEquals("[4,0,1,0]",js("window.buttons.splice(0)"))
                assertEquals("[[11.25,-22.5]]",js("window.wheels.splice(0)"))
                assertEquals("true",js("window.moves.length > 0 && window.moves.every(([x,y]) => x>=0 && y>=0)"))
                js("window.order=[]")
                scenario.onActivity { checkPointerChords() }
                assertEquals("[65515,1,0,-65515,65505,1,0,-65505,1,0]",js("window.order.splice(0)"))
                assertEquals("[1,0,1,0,1,0]",js("window.buttons.splice(0)"))
                assertEquals("[65515,-65515,65505,-65505]",js("window.keys.splice(0)"))
                js("window.order=null")
                if (Build.VERSION.SDK_INT >= 34) {
                    scenario.onActivity {
                        view.inputOptions = view.inputOptions.copy(trackpadZoom = TrackpadZoom.LOCAL)
                        motion(MotionEvent.ACTION_MOVE, InputDevice.SOURCE_MOUSE, MotionEvent.TOOL_TYPE_FINGER,
                            classification=MotionEvent.CLASSIFICATION_TWO_FINGER_SWIPE,
                            axis=MotionEvent.AXIS_GESTURE_SCROLL_Y_DISTANCE, value=80f * view.resources.displayMetrics.density)
                        motion(MotionEvent.ACTION_MOVE, InputDevice.SOURCE_MOUSE, MotionEvent.TOOL_TYPE_FINGER,
                            classification=MotionEvent.CLASSIFICATION_PINCH,
                            axis=MotionEvent.AXIS_GESTURE_PINCH_SCALE_FACTOR, value=2f)
                    }
                    assertEquals("[[0,80]]",js("window.wheels.splice(0)"))
                    assertEquals("2",js("window.rfb._display.scale"))
                    assertEquals("[]",js("window.buttons.splice(0)"))
                    scenario.onActivity {
                        view.inputOptions = view.inputOptions.copy(trackpadZoom = TrackpadZoom.APP)
                        motion(MotionEvent.ACTION_MOVE, InputDevice.SOURCE_MOUSE, MotionEvent.TOOL_TYPE_FINGER,
                            classification=MotionEvent.CLASSIFICATION_PINCH,
                            axis=MotionEvent.AXIS_GESTURE_PINCH_SCALE_FACTOR, value=1.2f)
                    }
                    assertEquals("[65515,61,-61,-65515]",js("window.keys.splice(0)"))
                    assertEquals("2",js("window.rfb._display.scale"))
                    scenario.onActivity { checkClassifiedCapture() }
                    assertEquals("[65515,61,-61,-65515]",js("window.keys.splice(0)"))
                    assertEquals("[[0,8]]",js("window.wheels.splice(0)"))
                    assertEquals("[]",js("window.buttons.splice(0)"))
                }
                scenario.onActivity {
                    checkCapturedGestures()
                }
                assertEquals("[65515,61,-61,-65515,65507,65363,-65363,-65507]",js("window.keys.splice(0)"))
                assertEquals("[4,0]",js("window.buttons.splice(0)"))
                assertEquals("[]",js("window.wheels.splice(0)"))
                scenario.onActivity {
                    // The right finger leads a scroll by 20 units. Keep the entire
                    // translation when the other catches up, without injecting Cmd+=.
                    rawEvent(MotionEvent.ACTION_DOWN,1)
                    rawEvent(MotionEvent.ACTION_POINTER_DOWN,2)
                    rawEvent(MotionEvent.ACTION_MOVE,2,span=120f)
                    rawEvent(MotionEvent.ACTION_MOVE,2,dx=28f)
                    rawEvent(MotionEvent.ACTION_CANCEL,2)
                }
                assertEquals("[[-28,0]]",js("window.wheels.splice(0)"))
                assertEquals("[]",js("window.keys.splice(0)"))
                assertEquals("[]",js("window.buttons.splice(0)"))
                scenario.onActivity {
                    view.inputOptions = view.inputOptions.copy(trackpadZoom = TrackpadZoom.OFF)
                    rawEvent(MotionEvent.ACTION_DOWN,1)
                    rawEvent(MotionEvent.ACTION_POINTER_DOWN,2)
                    rawEvent(MotionEvent.ACTION_MOVE,2,dx=-60f,span=220f)
                    rawEvent(MotionEvent.ACTION_POINTER_UP,2)
                    rawEvent(MotionEvent.ACTION_UP,1)
                    if (Build.VERSION.SDK_INT >= 34) {
                        motion(MotionEvent.ACTION_MOVE, InputDevice.SOURCE_MOUSE, MotionEvent.TOOL_TYPE_FINGER,
                            classification=MotionEvent.CLASSIFICATION_PINCH,
                            axis=MotionEvent.AXIS_GESTURE_PINCH_SCALE_FACTOR, value=1.7f)
                    }
                    view.inputOptions = view.inputOptions.copy(trackpadZoom = TrackpadZoom.APP)
                }
                assertEquals("[]",js("window.wheels.splice(0)"))
                assertEquals("[]",js("window.keys.splice(0)"))
                assertEquals("[]",js("window.buttons.splice(0)"))
                if (Build.VERSION.SDK_INT >= 34) assertEquals("2",js("window.rfb._display.scale"))
                // Exercise the actual WebView/InputPipe for an Apple-capable connection.
                js("window.rfb._ardCapabilityBitmap=[0,0,1]")
                scenario.onActivity {
                    view.nativeMagnifyAvailable = true
                    rawEvent(MotionEvent.ACTION_DOWN,1)
                    rawEvent(MotionEvent.ACTION_POINTER_DOWN,2)
                    rawEvent(MotionEvent.ACTION_MOVE,2,dx=-12.5f,span=125f)
                    rawEvent(MotionEvent.ACTION_MOVE,2,dx=-13f,span=126f)
                    rawEvent(MotionEvent.ACTION_POINTER_UP,2)
                    rawEvent(MotionEvent.ACTION_UP,1)
                    rawEvent(MotionEvent.ACTION_DOWN,1)
                    rawEvent(MotionEvent.ACTION_POINTER_DOWN,2)
                    rawEvent(MotionEvent.ACTION_MOVE,2,dx=10f,span=80f)
                    rawEvent(MotionEvent.ACTION_CANCEL,2)
                }
                assertEquals("[1,2,2,4,1,2,8]",js("window.magnify.splice(0)"))
                assertEquals("[]",js("window.keys.splice(0)"))
                assertEquals("[]",js("window.buttons.splice(0)"))
                assertEquals("[]",js("window.wheels.splice(0)"))
                if (Build.VERSION.SDK_INT >= 34) {
                    scenario.onActivity { checkClassifiedCapture() }
                    assertEquals("[1,2,4]",js("window.magnify.splice(0)"))
                    assertEquals("[[0,8]]",js("window.wheels.splice(0)"))
                    assertEquals("[]",js("window.keys.splice(0)"))
                    assertEquals("2",js("window.rfb._display.scale"))
                }
                scenario.onActivity { view.nativeMagnifyAvailable = false }
                js("window.rfb._ardCapabilityBitmap=null")
                js("window.moves.splice(0)")
                scenario.onActivity {
                    view.gestureTest = true
                    assertFalse(view.remoteInput || view.acceptsShortcuts || view.acceptsInput)
                    assertFalse(view.handleRemoteKey(key(KeyEvent.KEYCODE_A)))
                    checkCapturedGestures()
                    motion(MotionEvent.ACTION_HOVER_MOVE,InputDevice.SOURCE_MOUSE,MotionEvent.TOOL_TYPE_MOUSE)
                    view.inputForeground = false
                    assertFalse(view.acceptsPointer)
                    view.inputForeground = true
                    view.gestureTest = false
                    view.remoteInput = true
                    view.onGestureObserved = {}
                }
                assertEquals("[[],[],[],[]]",js("[window.keys,window.buttons,window.moves,window.wheels]"))
                scenario.onActivity { activity ->
                    val native = ShortcutService.nativeAvailable(activity)
                    if (native) {
                        view.inputOptions = InputOptions(systemShortcuts = true)
                        assertTrue(view.acceptsShortcuts)
                        assertTrue(capturing(activity))
                    }
                    assertTrue(view.handleRemoteKey(key(KeyEvent.KEYCODE_META_LEFT)))
                    view.inputForeground = false
                    assertFalse(view.acceptsInput)
                    assertFalse(view.acceptsShortcuts)
                    if (native) assertFalse(capturing(activity))
                    assertFalse(view.handleRemoteKey(key(KeyEvent.KEYCODE_TAB)))
                    view.typeText("hidden")
                    view.inputForeground = true
                    assertTrue(view.acceptsInput)
                    view.remoteInput = false
                    if (native) assertFalse(capturing(activity))
                    assertFalse(view.handleRemoteKey(key(KeyEvent.KEYCODE_A)))
                    assertFalse(view.shortcut("Cmd+V"))
                }
                assertEquals("[65515,-65515]",js("window.keys.splice(0)"))
            } finally {
                scenario.onActivity {
                    view.remoteInput = false
                    (view.parent as? ViewGroup)?.removeView(view)
                    view.destroy()
                }
            }
        }
    }

    private fun capturing(activity: InputTestActivity): Boolean =
        WindowManager.LayoutParams::class.java.getMethod("hasKeyboardCapture").invoke(activity.window.attributes) == true

    private fun key(code: Int, up: Boolean = false, soft: Boolean = false, meta: Int = 0,
                    deviceId: Int = 9999, source: Int = InputDevice.SOURCE_KEYBOARD): KeyEvent {
        val time = SystemClock.uptimeMillis()
        return KeyEvent(time,time,if (up) KeyEvent.ACTION_UP else KeyEvent.ACTION_DOWN,code,0,meta,
            if (soft) KeyCharacterMap.VIRTUAL_KEYBOARD else deviceId,0,
            if (soft) KeyEvent.FLAG_SOFT_KEYBOARD else 0,source)
    }

    private fun checkTvKeyboardChord(modifier: Int, code: Int, deviceId: Int) {
        assertTrue(view.handleRemoteKey(key(modifier, deviceId = deviceId)))
        assertTrue(view.handleRemoteKey(key(code, deviceId = deviceId)))
        assertTrue(view.handleRemoteKey(key(modifier, up = true, deviceId = deviceId)))
        assertTrue(view.handleRemoteKey(key(code, up = true, deviceId = deviceId)))
    }

    private fun checkKeyboard() {
        assertTrue(view.dispatchKeyEventPreIme(key(KeyEvent.KEYCODE_META_LEFT)))
        assertTrue(view.dispatchKeyEventPreIme(key(KeyEvent.KEYCODE_TAB)))
        assertTrue(view.dispatchKeyEventPreIme(key(KeyEvent.KEYCODE_TAB,true)))
        assertTrue(view.dispatchKeyEventPreIme(key(KeyEvent.KEYCODE_META_LEFT,true)))
        assertTrue(view.handleRemoteKey(key(KeyEvent.KEYCODE_CAPS_LOCK)))
        assertTrue(view.handleRemoteKey(key(KeyEvent.KEYCODE_CAPS_LOCK,true)))
    }

    private fun checkEditor() {
        val editor = RemoteEditor.create(view) { view.acceptsInput }
        assertTrue(editor.setComposingText("h",1))
        assertTrue(editor.setComposingText("hu",1))
        assertTrue(editor.commitText("互😀",1))
        assertTrue(editor.finishComposingText())
        assertTrue(editor.deleteSurroundingText(1,0))
        // A synthetic unbalanced IME Shift must not pollute subsequent hardware chords.
        assertTrue(editor.sendKeyEvent(key(KeyEvent.KEYCODE_SHIFT_LEFT, soft=true)))
        assertTrue(editor.commitText("a",1))
        assertTrue(view.handleRemoteKey(key(KeyEvent.KEYCODE_META_LEFT)))
        assertTrue(view.handleRemoteKey(key(KeyEvent.KEYCODE_C)))
        assertTrue(view.handleRemoteKey(key(KeyEvent.KEYCODE_C,true)))
        assertTrue(view.handleRemoteKey(key(KeyEvent.KEYCODE_META_LEFT,true)))
        assertTrue(editor.setComposingText("discard",1))
        editor.closeConnection()
        assertFalse(editor.commitText("stale",1))
    }

    private fun checkComposition() {
        val editor = RemoteEditor.create(view) { view.acceptsInput }
        assertTrue(editor.setComposingText("a😀",1))
        assertTrue(editor.deleteSurroundingText(2,0))
        assertTrue(editor.sendKeyEvent(key(KeyEvent.KEYCODE_FORWARD_DEL,soft=true)))
        assertTrue(editor.sendKeyEvent(key(KeyEvent.KEYCODE_ENTER,soft=true)))
        assertTrue(editor.sendKeyEvent(key(KeyEvent.KEYCODE_TAB,soft=true,meta=KeyEvent.META_META_ON)))
        assertTrue(view.handleRemoteKey(key(KeyEvent.KEYCODE_SWITCH_CHARSET)))
        assertTrue(view.handleRemoteKey(key(KeyEvent.KEYCODE_SWITCH_CHARSET,up=true)))
        if (Build.VERSION.SDK_INT >= 34) {
            assertTrue(editor.setComposingText("hu",1))
            assertTrue(editor.replaceText(0,2,"互",1,null))
            assertTrue(editor.finishComposingText())
            assertFalse(editor.replaceText(0,3,"stale",1,null))
        }
        editor.closeConnection()
    }

    private fun checkMixedInput() {
        view.inputOptions = InputOptions(systemShortcuts = true)
        view.setKeyboard(true)
        val connection = checkNotNull(view.onCreateInputConnection(EditorInfo()))
        var cleared = 0
        view.onToolbarConsumed = { cleared++; view.modifier("Cmd",false) }
        view.modifier("Cmd",true)
        assertTrue(connection.commitText("Aq",1))
        assertEquals(1,cleared)

        fun hardware(code: Int, up: Boolean = false, repeat: Boolean = false) {
            val event = key(code,up)
            val sample = if (repeat) KeyEvent.changeTimeRepeat(event,event.downTime + 550L,1) else event
            assertTrue(view.dispatchKeyEventPreIme(sample))
        }
        assertTrue(connection.setComposingText("hu",1))
        hardware(KeyEvent.KEYCODE_DEL)
        hardware(KeyEvent.KEYCODE_DEL,up=true)
        hardware(KeyEvent.KEYCODE_ENTER)
        hardware(KeyEvent.KEYCODE_ENTER,up=true)
        assertTrue(connection.setComposingText("xy",1))
        assertTrue(view.shortcut("Backspace"))
        assertTrue(view.shortcut("Tab"))
        assertTrue(connection.setComposingText("a",1))
        hardware(KeyEvent.KEYCODE_DEL)
        hardware(KeyEvent.KEYCODE_DEL,repeat=true)
        hardware(KeyEvent.KEYCODE_DEL,up=true)

        // All events in this block run in one UI task, before asynchronous capture grants.
        view.toggleCapture()
        assertTrue(connection.setComposingText("discard",1))
        hardware(KeyEvent.KEYCODE_ESCAPE)
        hardware(KeyEvent.KEYCODE_ESCAPE,up=true)
        hardware(KeyEvent.KEYCODE_ALT_LEFT)
        hardware(KeyEvent.KEYCODE_META_LEFT)
        hardware(KeyEvent.KEYCODE_ESCAPE)
        hardware(KeyEvent.KEYCODE_ESCAPE,up=true)
        hardware(KeyEvent.KEYCODE_META_LEFT,up=true)
        hardware(KeyEvent.KEYCODE_ALT_LEFT,up=true)
        assertFalse(view.systemShortcutsSuspended)
        hardware(KeyEvent.KEYCODE_ESCAPE)
        hardware(KeyEvent.KEYCODE_ESCAPE,repeat=true)
        hardware(KeyEvent.KEYCODE_ESCAPE,up=true)
        assertTrue(view.systemShortcutsSuspended)
        assertFalse(view.acceptsShortcuts)
        assertTrue(connection.commitText("z",1))
        view.resumeSystemShortcuts()
        assertFalse(view.systemShortcutsSuspended)
        assertTrue(view.acceptsShortcuts)
        view.onToolbarConsumed = {}
        view.setKeyboard(false)
        view.inputOptions = InputOptions()
    }

    private fun checkSystemBackCancellation() {
        val bars = requireNotNull(view.rootWindowInsets).getInsetsIgnoringVisibility(android.view.WindowInsets.Type.systemGestures())
        val pos = IntArray(2)
        view.getLocationInWindow(pos)
        val previous = view.inputOptions
        try {
            for (relative in listOf(false, true)) {
                view.inputOptions = previous.copy(trackpad=relative)
                for (left in listOf(true, false)) {
                    // Three-button devices have no side gesture areas.
                    val inset = if (left) bars.left - pos[0] else bars.right - (view.rootView.width - pos[0] - view.width)
                    if (inset <= 0) continue
                    val down = SystemClock.uptimeMillis()
                    fun point(action: Int, ms: Long, step: Float) {
                        val x = if (left) step else view.width - step
                        val event = MotionEvent.obtain(down, down + ms, action, x, view.height / 2f, 0)
                        event.source = InputDevice.SOURCE_TOUCHSCREEN
                        try { assertTrue(view.onTouchEvent(event)) } finally { event.recycle() }
                    }
                    point(MotionEvent.ACTION_DOWN, 0, .5f)
                    point(MotionEvent.ACTION_MOVE, 25, view.width * .08f)
                    point(MotionEvent.ACTION_MOVE, 51, view.width * .15f)
                    point(MotionEvent.ACTION_CANCEL, 54, view.width * .16f)
                }
            }
        } finally {
            view.inputOptions = previous
        }
    }

    private fun checkPointer() {
        motion(MotionEvent.ACTION_HOVER_MOVE,InputDevice.SOURCE_MOUSE,MotionEvent.TOOL_TYPE_MOUSE)
        motion(MotionEvent.ACTION_DOWN,InputDevice.SOURCE_MOUSE,MotionEvent.TOOL_TYPE_MOUSE,MotionEvent.BUTTON_SECONDARY)
        motion(MotionEvent.ACTION_UP,InputDevice.SOURCE_MOUSE,MotionEvent.TOOL_TYPE_MOUSE)
        motion(MotionEvent.ACTION_SCROLL,InputDevice.SOURCE_MOUSE,MotionEvent.TOOL_TYPE_MOUSE)
        motion(MotionEvent.ACTION_HOVER_MOVE,InputDevice.SOURCE_STYLUS,MotionEvent.TOOL_TYPE_STYLUS)
        motion(MotionEvent.ACTION_DOWN,InputDevice.SOURCE_STYLUS,MotionEvent.TOOL_TYPE_STYLUS)
        motion(MotionEvent.ACTION_UP,InputDevice.SOURCE_STYLUS,MotionEvent.TOOL_TYPE_STYLUS)
    }

    private fun checkPointerChords() {
        fun press(modifiers: Int) {
            motion(MotionEvent.ACTION_DOWN,InputDevice.SOURCE_MOUSE,MotionEvent.TOOL_TYPE_MOUSE,
                MotionEvent.BUTTON_PRIMARY,meta=modifiers)
            assertFalse(view.performAccessibilityAction(AccessibilityNodeInfo.ACTION_CLICK,null))
            motion(MotionEvent.ACTION_UP,InputDevice.SOURCE_MOUSE,MotionEvent.TOOL_TYPE_MOUSE)
        }
        press(KeyEvent.META_META_ON)
        assertTrue(view.handleRemoteKey(key(KeyEvent.KEYCODE_SHIFT_LEFT)))
        press(KeyEvent.META_META_ON) // A stale pointer bit cannot change physical Shift.
        assertTrue(view.handleRemoteKey(key(KeyEvent.KEYCODE_SHIFT_LEFT,up=true)))
        assertTrue(view.performAccessibilityAction(AccessibilityNodeInfo.ACTION_CLICK,null))
    }

    @android.annotation.TargetApi(34)
    private fun checkClassifiedCapture() {
        fun point(action: Int, kind: Int = 0, axis: Int = 0, value: Float = 0f) {
            motion(action,InputDevice.SOURCE_TOUCHPAD,MotionEvent.TOOL_TYPE_FINGER,
                classification=kind,axis=axis,value=value,captured=true)
        }
        // Late classification on MOVE must cancel the raw tap. A missing classification
        // on UP must finish scrolling without turning the contact into a click.
        point(MotionEvent.ACTION_DOWN)
        point(MotionEvent.ACTION_MOVE,MotionEvent.CLASSIFICATION_TWO_FINGER_SWIPE,
            MotionEvent.AXIS_GESTURE_SCROLL_Y_DISTANCE,8f * view.resources.displayMetrics.density)
        point(MotionEvent.ACTION_UP)
        point(MotionEvent.ACTION_DOWN,MotionEvent.CLASSIFICATION_PINCH,
            MotionEvent.AXIS_GESTURE_PINCH_SCALE_FACTOR,1f)
        point(MotionEvent.ACTION_MOVE,MotionEvent.CLASSIFICATION_PINCH,
            MotionEvent.AXIS_GESTURE_PINCH_SCALE_FACTOR,1.2f)
        point(MotionEvent.ACTION_UP)
    }

    private fun checkCapturedGestures() {
        val observed = mutableListOf<String>()
        view.onGestureObserved = { observed.add(it) }
        fun down(count: Int) {
            rawEvent(MotionEvent.ACTION_DOWN,1)
            for (i in 2..count) rawEvent(MotionEvent.ACTION_POINTER_DOWN,i)
        }
        fun up(count: Int) {
            for (i in count downTo 2) rawEvent(MotionEvent.ACTION_POINTER_UP,i)
            rawEvent(MotionEvent.ACTION_UP,1)
        }
        down(2)
        up(2)
        down(2)
        // Both fingers move apart, instead of simulating the leading finger of a scroll.
        rawEvent(MotionEvent.ACTION_MOVE,2,dx=-10f,span=120f)
        up(2)
        down(3)
        rawEvent(MotionEvent.ACTION_MOVE,3,dx=-100f)
        up(3)
        assertEquals(listOf("pad.raw.1","pad.raw.2","pad.right","pad.raw.1","pad.raw.2",
            "pad.pinchOut","pad.raw.1","pad.raw.2","pad.raw.3","pad.threeLeft"),observed)
    }

    private fun rawEvent(action: Int, count: Int, dx: Float = 0f, span: Float = 100f) {
        val now = SystemClock.uptimeMillis()
        val properties = Array(count) { i ->
            MotionEvent.PointerProperties().apply { id=i; toolType=MotionEvent.TOOL_TYPE_FINGER }
        }
        val coords = Array(count) { i ->
            MotionEvent.PointerCoords().apply { x=400f + dx + i*span; y=300f }
        }
        val index = if (action == MotionEvent.ACTION_POINTER_DOWN || action == MotionEvent.ACTION_POINTER_UP)
            (count - 1) shl MotionEvent.ACTION_POINTER_INDEX_SHIFT else 0
        val e = MotionEvent.obtain(now,now,action or index,count,properties,coords,0,0,1f,1f,9999,0,
            InputDevice.SOURCE_TOUCHPAD,0)
        try { assertTrue(view.onCapturedPointerEvent(e)) } finally { e.recycle() }
    }

    private fun motion(action: Int, source: Int, tool: Int, buttons: Int = 0,
        classification: Int = 0, axis: Int = 0, value: Float = 0f, meta: Int = 0, captured: Boolean = false) {
        val now = SystemClock.uptimeMillis()
        val properties = arrayOf(MotionEvent.PointerProperties().apply { id=0; toolType=tool })
        val coords = arrayOf(MotionEvent.PointerCoords().apply {
            x = view.width * .5f
            y = view.height * .5f
            if (action == MotionEvent.ACTION_SCROLL) {
                setAxisValue(MotionEvent.AXIS_HSCROLL,.25f)
                setAxisValue(MotionEvent.AXIS_VSCROLL,.5f)
            }
            if (classification != 0) setAxisValue(axis,value)
        })
        val event = if (Build.VERSION.SDK_INT >= 34 && classification != 0) {
            checkNotNull(MotionEvent.obtain(now,now,action,1,properties,coords,meta,buttons,1f,1f,9999,0,source,0,0,classification))
        } else MotionEvent.obtain(now,now,action,1,properties,coords,meta,buttons,1f,1f,9999,0,source,0)
        try {
            val consumed = if (captured) view.onCapturedPointerEvent(event) else when (action) {
                MotionEvent.ACTION_HOVER_MOVE -> view.onHoverEvent(event)
                MotionEvent.ACTION_SCROLL -> view.onGenericMotionEvent(event)
                else -> view.onTouchEvent(event)
            }
            assertTrue(consumed)
        } finally { event.recycle() }
    }

    private fun js(expression: String): String {
        val latch = CountDownLatch(1)
        var result = ""
        instrument.runOnMainSync {
            view.evaluateJavascript(expression) { result = it; latch.countDown() }
        }
        assertTrue("WebView did not reply",latch.await(5,TimeUnit.SECONDS))
        return result
    }

    private fun fixture(module: String) = """
        <!doctype html><meta name="viewport" content="width=device-width, initial-scale=1">
        <style>body{margin:0}#screen{width:100vw;height:100vh}#desk{width:100%;height:100%}</style>
        <div id="screen"><canvas id="desk"></canvas></div>
        <script type="module">
        $module
        window.keys=[]; window.moves=[]; window.buttons=[]; window.wheels=[]; window.magnify=[];
        window.rfb=Object.assign(new EventTarget(), {
          _rfbAppleARD:true, _ardEncryptionEnabled:true, _rfbConnectionState:'connected',
          _canvas:document.getElementById('desk'), _screen:document.getElementById('screen'),
          _display:{scale:1}, _ardCurrentCursorId:0,
          _pointerPosition:(x,y)=>({x,y}),
          _sock:{flush(){},sQpushBytes(bytes){
              const v=new DataView(bytes.buffer,bytes.byteOffset,bytes.byteLength);
              for(let i=0;i<v.byteLength;i+=4+v.getUint16(i+2)){
                  if (v.getUint16(i+6)===3) window.magnify.push(v.getUint32(i+24));
              }
          }},
          sendKey:(k,code,down)=>{ window.keys.push(down?k:-k); window.order?.push(down?k:-k); },
          _handleMouseMove:(x,y)=>window.moves.push([x,y]),
          _handleMouseButton:(x,y,b)=>{ window.buttons.push(b); window.order?.push(b); },
          _handleWheel:e=>window.wheels.push([e.deltaX,e.deltaY])
        });
        installInput({connected:true,rfb:window.rfb});
        </script>
    """.trimIndent()
}
