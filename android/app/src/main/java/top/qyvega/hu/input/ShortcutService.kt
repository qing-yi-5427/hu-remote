package top.qyvega.hu.input

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.AccessibilityServiceInfo
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.view.InputDevice
import android.view.KeyEvent
import android.view.Window
import android.view.WindowManager
import android.view.accessibility.AccessibilityEvent
import java.lang.ref.WeakReference

/**
 * No window-content access, accessibility event subscription, or key logging. This service
 * asks for a filter only while a focused foreground viewer explicitly opts in. Most keys
 * go through the normal Activity/IME path even then. Android can reserve some combinations.
 */
class ShortcutService : AccessibilityService() {
    private val gate = ShortcutGate()

    override fun onAccessibilityEvent(event: AccessibilityEvent?) = Unit

    override fun onInterrupt() {
        gate.clear()
        target?.get()?.releaseInput()
    }

    override fun onServiceConnected() {
        instance = WeakReference(this)
        updateFilter(target?.get()?.acceptsShortcuts == true)
    }

    override fun onUnbind(intent: Intent?): Boolean {
        if (instance?.get() === this) {
            onInterrupt()
            instance = null
        }
        return super.onUnbind(intent)
    }

    private fun updateFilter(enable: Boolean) {
        if (!enable) gate.clear()
        val info = serviceInfo ?: return
        val flag = AccessibilityServiceInfo.FLAG_REQUEST_FILTER_KEY_EVENTS
        val desired = if (enable) info.flags or flag else info.flags and flag.inv()
        if (info.flags != desired) {
            info.flags = desired
            serviceInfo = info
        }
    }

    override fun onKeyEvent(event: KeyEvent): Boolean {
        val view = target?.get() ?: return false
        if (!view.acceptsShortcuts || event.downTime < view.inputSince) return false
        if (!event.isFromSource(InputDevice.SOURCE_KEYBOARD) ||
            event.flags and KeyEvent.FLAG_SOFT_KEYBOARD != 0 ||
            event.device?.let { !it.isVirtual && it.keyboardType == InputDevice.KEYBOARD_TYPE_ALPHABETIC } != true
        ) return false
        val key = HardwareKey(
            event.physicalCode(), event.action == KeyEvent.ACTION_DOWN, event.deviceId, event.scanCode,
            event.metaState, repeated = event.repeatCount > 0, cancelled = event.isCanceled,
        )
        if (event.action != KeyEvent.ACTION_DOWN && event.action != KeyEvent.ACTION_UP) return false
        return gate.route(key) { view.handleRemoteKey(event) }
    }

    companion object {
        private var instance: WeakReference<ShortcutService>? = null
        private var target: WeakReference<RemoteInputView>? = null
        val enabled: Boolean get() = instance?.get() != null
        fun nativeAvailable(context: Context): Boolean = KeyboardCapture.available(context)

        /** Called by Android view lifecycle callbacks on the main thread. */
        internal fun refresh(view: RemoteInputView) {
            val permitted = view.acceptsShortcuts
            val native = view.keyboardCapture.setEnabled(permitted)
            if (permitted && !native) {
                if (target?.get() !== view) instance?.get()?.gate?.clear()
                target = WeakReference(view)
                instance?.get()?.updateFilter(true)
            } else if (target?.get() === view) {
                target = null
                instance?.get()?.updateFilter(false)
            }
        }
    }
}

/**
 * Public API since SDK 36.1. Build against 35, probe the public method at runtime so this
 * also works on HyperOS 4 and on Android 16 releases without a minor SDK version field.
 * This path is scoped to the Activity window and needs no enabled accessibility service.
 */
internal class KeyboardCapture(
    private val context: Context,
    private val window: Window? = (context as? Activity)?.window,
) {
    private var requested = false

    fun setEnabled(enabled: Boolean): Boolean {
        if (enabled == requested) return requested
        val window = window ?: return false
        if (enabled && !available(context)) return false
        val setter = setCapture ?: return false
        try {
            val params = WindowManager.LayoutParams()
            params.copyFrom(window.attributes)
            setter.invoke(params, enabled)
            window.attributes = params
            requested = enabled
        } catch (_: ReflectiveOperationException) {
            // OEM build without an operational public keyboard-capture API.
        } catch (_: SecurityException) {
            // The user can still choose to enable the optional shortcut service.
        }
        return requested
    }

    companion object {
        private val setCapture by lazy {
            if (Build.VERSION.SDK_INT < 36) null else runCatching {
                WindowManager.LayoutParams::class.java.getMethod("setKeyboardCaptureEnabled", Boolean::class.javaPrimitiveType)
            }.getOrNull()
        }

        fun available(context: Context): Boolean =
            setCapture != null && context.checkSelfPermission("android.permission.CAPTURE_KEYBOARD") ==
                PackageManager.PERMISSION_GRANTED
    }
}

/** Own both edges of a filtered shortcut even if Cmd is released before the letter. */
internal class ShortcutGate {
    private val owned = mutableSetOf<Long>()

    fun clear() = owned.clear()

    fun route(key: HardwareKey, deliver: () -> Boolean): Boolean {
        if (key.id in owned) {
            if (!key.down || key.cancelled) owned.remove(key.id)
            deliver()
            return true
        }
        if (!key.down || key.repeated || key.cancelled) return false
        if (!isChordModifier(key.key) && !MacKeyboard.isInputSource(key.key) &&
            key.key != KeyEvent.KEYCODE_CAPS_LOCK && key.key != KeyEvent.KEYCODE_ESCAPE &&
            key.meta and MacKeyboard.SHORTCUT_MODS == 0 &&
            owned.none { isChordModifier((it and 0xffffL).toInt()) }
        ) return false
        // Only keys understood by the remote keyboard can be claimed. Power, system
        // navigation and media volume controls are always left to Android.
        when (key.key) {
            KeyEvent.KEYCODE_BACK, KeyEvent.KEYCODE_FORWARD, KeyEvent.KEYCODE_HOME,
            KeyEvent.KEYCODE_APP_SWITCH, KeyEvent.KEYCODE_MENU, KeyEvent.KEYCODE_POWER,
            KeyEvent.KEYCODE_VOLUME_UP, KeyEvent.KEYCODE_VOLUME_DOWN, KeyEvent.KEYCODE_VOLUME_MUTE -> return false
        }
        return deliver().also { if (it) owned.add(key.id) }
    }

    private fun isChordModifier(code: Int): Boolean =
        MacKeyboard.isModifier(code) && code != KeyEvent.KEYCODE_SHIFT_LEFT && code != KeyEvent.KEYCODE_SHIFT_RIGHT
}
