package top.qyvega.hu

import android.app.KeyguardManager
import android.view.Gravity
import android.view.InputDevice
import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.View
import android.view.ViewTreeObserver
import android.widget.LinearLayout
import top.qyvega.hu.input.KeyboardCapture
import top.qyvega.hu.input.ShortcutProbe
import top.qyvega.hu.input.hardwareKey
import top.qyvega.hu.input.physicalCode

/** A local keyboard test. No viewer, clipboard, network or accessibility service. */
internal class KeyboardLab(a: MainActivity) : Design(a) {
    fun open() {
        if (!a.canInteract || a.session != null) return
        val options = a.prefs.inputs()
        val modifiers = ModifierLabels(::t)
        val lock = a.getSystemService(KeyguardManager::class.java)
        val idle = t("等待按键")
        val label = text(idle,28,accent,true).apply {
            gravity = Gravity.CENTER
            isSaveEnabled = false
            importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO
            importantForContentCapture = View.IMPORTANT_FOR_CONTENT_CAPTURE_NO
        }
        val counts = text("",14,secondary).apply { gravity = Gravity.CENTER }
        val probe = ShortcutProbe(options,KeyCharacterMap::getDeadChar) {
            label.text = it?.let(modifiers::macResult) ?: t("未找到映射")
        }
        val hide = Runnable { label.text = idle }
        fun update() {
            counts.text = listOf("按下" to probe.pressed, "释放" to probe.released, "未释放" to probe.remaining)
                .joinToString("    ·    ") { (name, count) -> "${t(name)}  $count" }
            label.removeCallbacks(hide)
            if (probe.remaining == 0) label.postDelayed(hide,3500)
        }
        fun reset() {
            label.removeCallbacks(hide)
            probe.clear()
            label.text = idle
            counts.text = ""
        }
        var handle: (KeyEvent) -> Boolean = { false }
        val surface = object : LinearLayout(a) {
            override fun dispatchKeyEventPreIme(event: KeyEvent): Boolean =
                handle(event) || super.dispatchKeyEventPreIme(event)
        }.apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            isFocusable = true
            isFocusableInTouchMode = true
            isSaveEnabled = false
            importantForContentCapture = View.IMPORTANT_FOR_CONTENT_CAPTURE_NO_EXCLUDE_DESCENDANTS
            background = shaped(card,d(18))
            minimumHeight = d(158)
            pad(12)
            add(label)
            add(counts,gap=14)
        }
        val lab = panel(t("快捷键自测"),640) {
            body.add(text(modifiers.summary(options.modifierLayout),15,ink,true).apply { pad(7,4) })
            body.add(hint(modifiers.position).apply { pad(7,3) })
            body.add(hint(t("在下方按键，检查发送到 Mac 的组合键。不会连接 Mac 或保存记录。")).apply { pad(7) })
            body.add(surface,MATCH,WRAP,gap=10)
            actions.add(button(t("重置")) { reset(); surface.requestFocus() },0,WRAP,1f)
            actions.add(button(t("关闭"),true) { close() },0,WRAP,1f,10)
        }
        val dialog = lab.dialog
        // The optional capture flag belongs to this dialog window only. In particular the
        // underlying home screen and the Activity's shortcut service remain untouched.
        val capture = KeyboardCapture(a,dialog.window)
        fun eligible() = dialog.isShowing && surface.hasWindowFocus() && a.canInteract &&
            a.session == null && lock?.isKeyguardLocked != true
        fun refresh() {
            val active = eligible()
            capture.setEnabled(active && options.systemShortcuts)
            if (!active) reset()
        }
        handle = key@ { event ->
            if (!eligible()) return@key false
            if (event.action != KeyEvent.ACTION_DOWN && event.action != KeyEvent.ACTION_UP ||
                event.flags and KeyEvent.FLAG_SOFT_KEYBOARD != 0 || !event.isFromSource(InputDevice.SOURCE_KEYBOARD) ||
                event.device?.let { !it.isVirtual && it.keyboardType == InputDevice.KEYBOARD_TYPE_ALPHABETIC } != true
            ) return@key false
            val code = event.physicalCode()
            when (code) {
                KeyEvent.KEYCODE_BACK, KeyEvent.KEYCODE_HOME, KeyEvent.KEYCODE_APP_SWITCH,
                KeyEvent.KEYCODE_POWER, KeyEvent.KEYCODE_VOLUME_UP, KeyEvent.KEYCODE_VOLUME_DOWN,
                KeyEvent.KEYCODE_VOLUME_MUTE -> return@key false
            }
            val hardware = event.hardwareKey(code)
            if (probe.closesDialog(hardware)) {
                dialog.dismiss()
                return@key true
            }
            val handled = probe.key(hardware)
            update()
            handled
        }
        val focus = ViewTreeObserver.OnWindowFocusChangeListener { refresh() }
        surface.viewTreeObserver.addOnWindowFocusChangeListener(focus)
        dialog.setOnKeyListener { _,_,event -> handle(event) }
        dialog.setOnDismissListener {
            if (surface.viewTreeObserver.isAlive) surface.viewTreeObserver.removeOnWindowFocusChangeListener(focus)
            capture.setEnabled(false)
            reset()
            a.dialogs.remove(dialog)
        }
        surface.requestFocus()
        refresh()
    }
}
