package top.qyvega.hu.input

import android.annotation.SuppressLint
import android.app.Activity
import android.app.KeyguardManager
import android.content.Context
import android.content.res.Configuration
import android.graphics.Rect
import android.hardware.input.InputManager
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import android.text.InputType
import android.view.InputDevice
import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.PointerIcon
import android.view.View
import android.view.WindowInsets
import android.view.accessibility.AccessibilityNodeInfo
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager

/** Session choices only. Never carry pressed keys, an editor or a live capture between viewers. */
internal class CaptureChoices {
    var shortcutsSuspended = false
    var pointer: Boolean? = null // null follows the trackpad preference

    fun lostControl() {
        // An explicit release survives a reconnect. A one-off lock must not reacquire by itself.
        if (pointer == true) pointer = null
    }
}

/** Connected, controllable viewer only. All public input methods run on the Android UI thread. */
open class RemoteInputView(context: Context) : PlatformInputView(context) {
    internal val pipe = createInputPipe { gestureTest }
    private val keyboard = MacKeyboard(pipe::keys, KeyCharacterMap::getDeadChar)
    private val localKeys = LocalKeys()
    private val pointer = RemotePointer(this, pipe)
    private val devices = context.getSystemService(InputManager::class.java)
    private val ime = context.getSystemService(InputMethodManager::class.java)
    private val keyguard = context.getSystemService(KeyguardManager::class.java)
    internal val keyboardCapture = KeyboardCapture(context)
    private var editor: RemoteEditor? = null
    private var active = false
    private var keyboardRequested = false
    private var keyboardWasVisible = false
    private var keyboardAuto = false
    // Chromium can still be finishing the old connection when a session
    // becomes ready. Ask after the next traversal and retry a cancelled
    // first show once, never after an actual keyboard dismissal.
    private val showKeyboard = Runnable {
        if (keyboardRequested && !keyboardWasVisible && acceptsInput && active && hasFocus()) {
            ime?.showSoftInput(this, if (keyboardAuto) InputMethodManager.SHOW_IMPLICIT else 0)
        }
    }
    private val retryKeyboard = Runnable {
        if (keyboardRequested && !keyboardWasVisible && acceptsInput && active && hasFocus() &&
            rootWindowInsets?.isVisible(WindowInsets.Type.ime()) != true) {
            if (editor == null) ime?.restartInput(this)
            showKeyboard.run()
        }
    }
    private var keyboardInset = 0
    private var suppliedInset: Int? = null
    private var captureExitKey = -1
    internal var captureChoices = CaptureChoices()
        set(value) {
            check(!remoteInput && !gestureTest)
            field = value
        }
    private var captureRequested = false
    private var captureReleasing = false
    private var retryCapture = false
    private var ready = false

    var onRemoteMenu: () -> Unit = {}
    internal var onCopy: () -> Long
        get() = pipe.onCopy
        set(value) { pipe.onCopy = value }
    var onKeyboardVisibility: (Boolean) -> Unit = {}
    var onInputReset: () -> Unit = {}
    var onToolbarConsumed: () -> Unit
        get() = keyboard.onToolbarConsumed
        set(value) { keyboard.onToolbarConsumed = value }
    var onCaptureChanged: (Boolean) -> Unit = {}
    /** Fixed gesture names only. Never emits event coordinates, device identifiers or keys. */
    var onGestureObserved: (String) -> Unit = {}
    internal var nativeMagnifyAvailable = false

    /**
     * Standalone diagnostic surface. Mutually exclusive with a control session, no JS output,
     * soft keyboard, shortcut filtering or automatic pointer capture. Opt in via toggleCapture().
     */
    var gestureTest: Boolean = false
        set(value) {
            if (value == field) return
            if (value) remoteInput = false
            else {
                pointer.cancel()
                stopCapture()
            }
            captureChoices.pointer = null
            captureChoices.shortcutsSuspended = false
            field = value
            if (value) requestFocus()
            refreshScope()
        }

    var remoteInput: Boolean = false
        set(value) {
            if (field == value) return
            if (value) gestureTest = false
            field = value
            if (value) requestFocus() else captureChoices.lostControl()
            refreshScope()
            if (!value) setKeyboard(false)
        }

    /** The hosting Activity clears this in onPause, including during PiP transitions. */
    var inputForeground: Boolean = true
        set(value) {
            field = value
            refreshScope()
            if (!value) setKeyboard(false)
        }

    var inputOptions: InputOptions = InputOptions()
        set(value) {
            if (value == field) return
            if (active) resetDevices()
            else if (gestureTest) pointer.cancel()
            if (field.systemShortcuts != value.systemShortcuts) captureChoices.shortcutsSuspended = false
            if (field.captureTrackpad != value.captureTrackpad) captureChoices.pointer = null
            field = value
            if (!value.autoKeyboard && keyboardAuto) setKeyboard(false)
            if (active && keyboardRequested) ime?.restartInput(this)
            ShortcutService.refresh(this)
            refreshCapture()
        }

    internal var inputSince: Long = Long.MAX_VALUE
        private set

    private val inForeground: Boolean get() =
        ready && inputForeground && isAttachedToWindow && isShown &&
            windowVisibility == VISIBLE && hasFocus() && hasWindowFocus() &&
            (context as? Activity)?.isInPictureInPictureMode != true
    internal val acceptsInput: Boolean get() = remoteInput && !gestureTest && inForeground
    internal val acceptsPointer: Boolean get() = (active && acceptsInput) || (gestureTest && inForeground)
    internal val acceptsShortcuts: Boolean get() =
        active && !captureChoices.shortcutsSuspended && inputOptions.systemShortcuts &&
            acceptsInput && keyguard?.isKeyguardLocked != true
    val systemShortcutsSuspended: Boolean get() =
        remoteInput && inputOptions.systemShortcuts && captureChoices.shortcutsSuspended

    /** Explicit opt-in after holding Esc. Does not recapture the pointer. */
    fun resumeSystemShortcuts() {
        if (!systemShortcutsSuspended || !active || !acceptsInput) return
        captureChoices.shortcutsSuspended = false
        ShortcutService.refresh(this)
    }

    val hasPhysicalKeyboard: Boolean get() =
        resources.configuration.keyboard == Configuration.KEYBOARD_QWERTY ||
            devices?.inputDeviceIds?.any { id ->
                devices.getInputDevice(id)?.let { device ->
                    !device.isVirtual && device.keyboardType == InputDevice.KEYBOARD_TYPE_ALPHABETIC &&
                        device.supportsSource(InputDevice.SOURCE_KEYBOARD)
                } == true
            } == true

    val hasPhysicalTrackpad: Boolean get() = devices?.inputDeviceIds?.any { id ->
        devices.getInputDevice(id)?.let { !it.isVirtual && it.supportsSource(InputDevice.SOURCE_TOUCHPAD) } == true
    } == true

    private val deviceListener = object : InputManager.InputDeviceListener {
        override fun onInputDeviceAdded(deviceId: Int) {
            if (keyboardAuto && hasPhysicalKeyboard) setKeyboard(false)
            refreshCapture()
        }

        override fun onInputDeviceChanged(deviceId: Int) = onInputDeviceAdded(deviceId)

        override fun onInputDeviceRemoved(deviceId: Int) {
            if (active) {
                resetDevices()
                if (keyboardRequested) ime?.restartInput(this@RemoteInputView)
            }
            else if (gestureTest) pointer.cancel()
            refreshCapture()
        }
    }

    init {
        isFocusable = true
        isFocusableInTouchMode = true
        ready = true
    }

    override fun onAttachedToWindow() {
        super.onAttachedToWindow()
        devices?.registerInputDeviceListener(deviceListener, handler)
        refreshScope()
    }

    override fun onDetachedFromWindow() {
        inputForeground = false
        devices?.unregisterInputDeviceListener(deviceListener)
        super.onDetachedFromWindow()
    }

    override fun onWindowFocusChanged(hasWindowFocus: Boolean) {
        super.onWindowFocusChanged(hasWindowFocus)
        refreshScope()
    }

    override fun onFocusChanged(focused: Boolean, direction: Int, previouslyFocusedRect: Rect?) {
        super.onFocusChanged(focused, direction, previouslyFocusedRect)
        refreshScope()
    }

    override fun onVisibilityAggregated(isVisible: Boolean) {
        super.onVisibilityAggregated(isVisible)
        refreshScope()
    }

    private fun refreshScope() {
        if (!ready) return
        val eligible = acceptsInput
        if (eligible != active) {
            active = eligible
            if (active) {
                inputSince = SystemClock.uptimeMillis()
                pipe.begin()
                if (keyboardRequested) {
                    ime?.restartInput(this)
                    updateInset()
                }
            } else {
                inputSince = Long.MAX_VALUE
                releaseInput()
            }
        }
        ShortcutService.refresh(this)
        refreshCapture()
    }

    private fun resetDevices(keepEditor: Boolean = false) {
        if (!keepEditor) {
            editor?.closeConnection()
            editor = null
        }
        localKeys.clear()
        captureExitKey = -1
        pointer.cancel()
        keyboard.release()
        pipe.release(deactivate = !active)
        onInputReset()
    }

    fun releaseInput() {
        cancelKeyboardShow()
        resetDevices()
        stopCapture()
    }

    /** Pre-IME is important for Ctrl/Meta+Space and external keys while an IME is visible. */
    override fun dispatchKeyEventPreIme(event: KeyEvent): Boolean {
        if (event.deviceId != KeyCharacterMap.VIRTUAL_KEYBOARD &&
            event.flags and KeyEvent.FLAG_SOFT_KEYBOARD == 0 && handleRemoteKey(event)
        ) return true
        return super.dispatchKeyEventPreIme(event)
    }

    override fun dispatchKeyShortcutEvent(event: KeyEvent): Boolean =
        handleRemoteKey(event) || super.dispatchKeyShortcutEvent(event)

    @Suppress("DEPRECATION") // ACTION_MULTIPLE is still used by some third-party IMEs.
    fun handleRemoteKey(event: KeyEvent): Boolean {
        if (!acceptsPointer) return false
        val code = event.physicalCode()
        val down = event.action == KeyEvent.ACTION_DOWN
        val up = event.action == KeyEvent.ACTION_UP
        // Mouse thumb buttons can also arrive as Back/Forward keys. Only a keyboard or
        // TV remote Escape should exit pointer capture. Ignore duplicate edges in side().
        if ((code == KeyEvent.KEYCODE_BACK || code == KeyEvent.KEYCODE_FORWARD) &&
            (event.isFromSource(InputDevice.SOURCE_MOUSE) || event.isFromSource(InputDevice.SOURCE_MOUSE_RELATIVE))
        ) {
            if (!gestureTest && down && event.repeatCount == 0) pointer.side(code, event.eventTime)
            return true
        }
        if (gestureTest) return exitPointerCapture(code, down, up)
        if (!down && !up) {
            val chars = event.characters
            if (chars.isNullOrEmpty()) return false
            typeText(chars)
            return true
        }
        val key = event.hardwareKey(code)
        val modified = keyboard.hasModifiers(event.metaState)
        val soft = event.flags and KeyEvent.FLAG_SOFT_KEYBOARD != 0
        if (!soft && localKeys.edit(key, modified) { editor?.edit(it) == true }) return true
        val bareEscape = !soft && localKeys.bareEscape(key, modified)
        if (bareEscape && inputOptions.systemShortcuts && down &&
            event.repeatCount > 0 && (event.isLongPress || event.eventTime - event.downTime >= 500)
        ) {
            if (!captureChoices.shortcutsSuspended) {
                captureChoices.shortcutsSuspended = true
                captureChoices.pointer = false
                // The window is still focused. Retain its live IME connection.
                resetDevices(keepEditor = true)
                stopCapture()
                ShortcutService.refresh(this)
            }
            captureExitKey = code
            return true
        }
        if (code == captureExitKey && (up || event.repeatCount != 0)) {
            if (up) captureExitKey = -1
            return true
        }
        if (down && captureExitKey == code) captureExitKey = -1
        // Leave Android Back to the session dock, including during pointer capture.
        if (bareEscape && exitPointerCapture(code, down, up)) return true
        if (code == KeyEvent.KEYCODE_BACK || code == KeyEvent.KEYCODE_FORWARD) return false
        if (code == KeyEvent.KEYCODE_MENU) {
            if (up && !event.isCanceled) onRemoteMenu()
            return true
        }
        if (soft) return handleImeKey(event)

        if (controlsPointer(event) && pointer.dpad(event)) return true
        return keyboard.key(key, inputOptions)
    }

    private fun controlsPointer(event: KeyEvent): Boolean {
        val dpad = event.isFromSource(InputDevice.SOURCE_DPAD)
        if (!dpad && !inputOptions.keyboardPointer) return false
        // Some TV remotes identify as non-alphabetic keyboards. Never steal arrows or
        // Enter from a typing keyboard, even if a modifier is released before the key.
        val device = event.device
        if (device == null || device.isVirtual) return dpad
        return device.keyboardType != InputDevice.KEYBOARD_TYPE_ALPHABETIC
    }

    /** Android IMEs can emit a Shift down with no matching up. Only accept complete soft taps. */
    internal fun handleImeKey(event: KeyEvent): Boolean {
        if (!active || !acceptsInput) return false
        if (event.deviceId != KeyCharacterMap.VIRTUAL_KEYBOARD && event.flags and KeyEvent.FLAG_SOFT_KEYBOARD == 0) {
            return handleRemoteKey(event)
        }
        if (event.isCanceled || event.action == KeyEvent.ACTION_UP || MacKeyboard.isModifier(event.keyCode)) return true
        if (event.action != KeyEvent.ACTION_DOWN) return false
        if (!keyboard.hasModifiers(event.metaState) && editor?.edit(event.keyCode) == true) return true
        val point = event.getUnicodeChar(event.metaState and KeyEvent.META_SHIFT_MASK)
        if (event.metaState and MacKeyboard.SHORTCUT_MODS == 0 && point > 0 && MacKeys.unicode(point) != 0) {
            typeText(String(Character.toChars(point)))
            return true
        }
        val tap = HardwareKey(
            event.keyCode, true, KeyCharacterMap.VIRTUAL_KEYBOARD, meta = event.metaState, translated = point,
        )
        if (!keyboard.key(tap, inputOptions)) return false
        keyboard.key(tap.copy(down = false), inputOptions)
        return true
    }

    fun shortcut(label: String): Boolean {
        if (!active || !acceptsInput) return false
        if (label.trim().equals("Keyboard", true)) {
            toggleKeyboard()
            return true
        }
        if (editor != null && !keyboard.hasModifiers()) {
            val code = when (MacKeys.parse(label)?.singleOrNull()) {
                MacKeys.BACKSPACE -> KeyEvent.KEYCODE_DEL
                MacKeys.DELETE -> KeyEvent.KEYCODE_FORWARD_DEL
                MacKeys.ESCAPE -> KeyEvent.KEYCODE_ESCAPE
                MacKeys.RETURN -> KeyEvent.KEYCODE_ENTER
                MacKeys.TAB -> KeyEvent.KEYCODE_TAB
                else -> null
            }
            if (code != null && editor?.edit(code) == true) return true
        }
        return keyboard.shortcut(label)
    }

    fun modifier(label: String, down: Boolean) {
        if (!down || active && acceptsInput) keyboard.toolbar(label, down)
    }

    internal fun beginPointerChord(meta: Int) = keyboard.beginPointerChord(meta, inputOptions)
    internal fun finishPointerChord() = keyboard.finishPointerChord()

    fun typeText(text: String) {
        if (active && acceptsInput) keyboard.text(text)
    }

    internal fun deleteText(before: Int, after: Int) {
        if (!active || !acceptsInput) return
        keyboard.delete(before, after)
    }

    fun toggleKeyboard() = setKeyboard(!keyboardRequested)

    private fun cancelKeyboardShow() {
        removeCallbacks(showKeyboard)
        removeCallbacks(retryKeyboard)
    }

    fun setKeyboard(show: Boolean, automatic: Boolean = false) {
        if (automatic && (!inputOptions.autoKeyboard || hasPhysicalKeyboard || !acceptsInput)) return
        // A late remote cursor update must not undo an explicit toolbar action.
        if (automatic && keyboardRequested && !keyboardAuto) return
        if (show && (!active || !acceptsInput)) return
        if (keyboardRequested == show && (!show || editor != null)) return
        cancelKeyboardShow()
        keyboardRequested = show
        keyboardAuto = show && automatic
        if (show) {
            requestFocus()
            ime?.restartInput(this)
            postOnAnimation(showKeyboard)
            postDelayed(retryKeyboard,450)
        } else {
            keyboardWasVisible = false
            keyboardInset = 0
            suppliedInset = null
            updateInset()
            editor?.closeConnection()
            editor = null
            ime?.hideSoftInputFromWindow(windowToken, 0)
            ime?.restartInput(this)
        }
        onKeyboardVisibility(show)
    }

    override fun onApplyWindowInsets(insets: WindowInsets): WindowInsets {
        if (ready && keyboardRequested) {
            if (insets.isVisible(WindowInsets.Type.ime())) {
                keyboardWasVisible = true
                cancelKeyboardShow()
                keyboardInset = insets.getInsets(WindowInsets.Type.ime()).bottom
                updateInset()
            } else if (keyboardWasVisible) setKeyboard(false)
        }
        return super.onApplyWindowInsets(insets)
    }

    /** Optional host override including a shortcut row layered above the Android keyboard. */
    fun setKeyboardInset(height: Int) {
        suppliedInset = height.coerceAtLeast(0)
        updateInset()
    }

    private fun updateInset() {
        if (height > 0) pipe.inset((suppliedInset ?: keyboardInset).toFloat() / height)
    }

    override fun onCheckIsTextEditor(): Boolean =
        if (gestureTest || remoteInput) keyboardRequested else super.onCheckIsTextEditor()

    override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection? {
        if (gestureTest) return null
        if (!remoteInput) return super.onCreateInputConnection(outAttrs)
        if (!keyboardRequested || !active || !acceptsInput) return null
        outAttrs.inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS or
            InputType.TYPE_TEXT_FLAG_MULTI_LINE
        outAttrs.imeOptions = EditorInfo.IME_FLAG_NO_FULLSCREEN or EditorInfo.IME_FLAG_NO_EXTRACT_UI or
            EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING or EditorInfo.IME_ACTION_NONE
        outAttrs.initialSelStart = 0
        outAttrs.initialSelEnd = 0
        editor?.closeConnection()
        lateinit var next: RemoteEditor
        next = RemoteEditor.create(this) { editor === next && keyboardRequested && active && acceptsInput }
        editor = next
        return next
    }

    override fun onInitializeAccessibilityNodeInfo(info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(info)
        if (ready && active && acceptsInput) {
            info.isClickable = true
            info.addAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_CLICK)
        }
    }

    /** An explicit accessibility click targets the current Mac pointer. */
    override fun performAccessibilityAction(action: Int, arguments: Bundle?): Boolean =
        if (ready && remoteInput && action == AccessibilityNodeInfo.ACTION_CLICK) performClick()
        else super.performAccessibilityAction(action, arguments)

    override fun performClick(): Boolean {
        if (!ready || !remoteInput) return super.performClick()
        if (!acceptsPointer || !pointer.accessibilityClick()) return false
        super.performClick()
        return true
    }

    // TouchPad.lift already sends exactly one left/right click or finishes a drag.
    // Calling performClick() for ACTION_UP would duplicate clicks and click after scroll.
    @SuppressLint("ClickableViewAccessibility")
    override fun onTouchEvent(event: MotionEvent): Boolean {
        if (remoteInput || gestureTest) {
            if (event.actionMasked == MotionEvent.ACTION_DOWN && !hasFocus()) requestFocus()
            return !acceptsPointer || pointer.dispatch(event)
        }
        return super.onTouchEvent(event)
    }

    override fun onGenericMotionEvent(event: MotionEvent): Boolean =
        if (remoteInput || gestureTest) acceptsPointer && pointer.dispatch(event) else super.onGenericMotionEvent(event)

    override fun onHoverEvent(event: MotionEvent): Boolean =
        if (remoteInput || gestureTest) acceptsPointer && pointer.dispatch(event) else super.onHoverEvent(event)

    override fun onResolvePointerIcon(event: MotionEvent, pointerIndex: Int): PointerIcon? =
        if (active && acceptsInput) PointerIcon.getSystemIcon(context, PointerIcon.TYPE_NULL)
        else super.onResolvePointerIcon(event, pointerIndex)

    fun toggleCapture() {
        if (!gestureTest && !remoteInput) return
        if (!hasFocus()) requestFocus()
        captureChoices.pointer = !captureRequested
        refreshCapture()
    }

    private fun exitPointerCapture(code: Int, down: Boolean, up: Boolean): Boolean {
        if (code != KeyEvent.KEYCODE_BACK && code != KeyEvent.KEYCODE_ESCAPE) return false
        if (captureExitKey == code) {
            if (up) captureExitKey = -1
            return true
        }
        if (!down || !captureRequested) return false
        captureExitKey = code
        captureChoices.pointer = false
        stopCapture()
        return true
    }

    private fun stopCapture() {
        // Capture is window-wide. Never release another focused view's request.
        retryCapture = false
        if (!captureRequested) return
        captureReleasing = true
        captureRequested = false
        pointer.cancel()
        releasePointerCapture()
    }

    private fun refreshCapture() {
        if (!ready) return
        if (!acceptsPointer || keyguard?.isKeyguardLocked == true) {
            if (gestureTest) pointer.cancel()
            stopCapture()
            return
        }
        val desired = captureChoices.pointer ?: (!gestureTest && inputOptions.captureTrackpad && hasPhysicalTrackpad)
        if (!desired) return stopCapture()
        if (captureRequested) return
        if (hasPointerCapture()) {
            retryCapture = captureReleasing
            return
        }
        retryCapture = false
        captureReleasing = false
        captureRequested = true
        // Android 17 can default to relative mode, which strips touchpad finger positions.
        // Use the public absolute mode explicitly, falling back to Android 11–16 behavior.
        if (Build.VERSION.SDK_INT >= 37) {
            val requested = runCatching {
                val mode = View::class.java.getField("POINTER_CAPTURE_MODE_ABSOLUTE").getInt(null)
                View::class.java.getMethod("requestPointerCapture", Int::class.javaPrimitiveType).invoke(this, mode)
            }.isSuccess
            if (requested) return
        }
        requestPointerCapture()
    }

    override fun onPointerCaptureChange(hasCapture: Boolean) {
        super.onPointerCaptureChange(hasCapture)
        if (!ready || (!captureRequested && !captureReleasing)) return
        if (hasCapture && captureReleasing) {
            // An Esc or focus change may have raced an asynchronous capture grant.
            releasePointerCapture()
            return
        }
        if (hasCapture && !acceptsPointer) {
            stopCapture()
            return
        }
        if (!hasCapture) {
            captureRequested = false
            captureReleasing = false
            pointer.cancel()
        }
        onGestureObserved(if (hasCapture) "capture.on" else "capture.off")
        onCaptureChanged(hasCapture)
        if (!hasCapture && retryCapture && acceptsPointer) refreshCapture()
    }

    override fun onCapturedPointerEvent(event: MotionEvent): Boolean =
        acceptsPointer && pointer.dispatch(event, true)
}

/** Shared by the real viewer and the offline shortcut test, including OEM layout fallbacks. */
internal fun KeyEvent.hardwareKey(code: Int = physicalCode()) = HardwareKey(
    code, action == KeyEvent.ACTION_DOWN, deviceId, scanCode, metaState,
    if (action == KeyEvent.ACTION_DOWN) getUnicodeChar(metaState and KeyEvent.META_SHIFT_MASK) else 0,
    repeatCount > 0, isCanceled,
)

/** Some OEM key layouts expose the physical Esc (Linux KEY_ESC) as Android Back. */
internal fun KeyEvent.physicalCode(): Int {
    val code = keyCode
    if ((code != KeyEvent.KEYCODE_BACK && code != KeyEvent.KEYCODE_UNKNOWN) ||
        flags and KeyEvent.FLAG_SOFT_KEYBOARD != 0 || !isFromSource(InputDevice.SOURCE_KEYBOARD) ||
        device?.let { !it.isVirtual && it.keyboardType == InputDevice.KEYBOARD_TYPE_ALPHABETIC } != true
    ) return code
    if (scanCode == 1) return KeyEvent.KEYCODE_ESCAPE
    if (code != KeyEvent.KEYCODE_UNKNOWN) return code
    return when (scanCode) {
        125 -> KeyEvent.KEYCODE_META_LEFT
        126 -> KeyEvent.KEYCODE_META_RIGHT
        else -> code
    }
}
