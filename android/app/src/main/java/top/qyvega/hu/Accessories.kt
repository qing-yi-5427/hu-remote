package top.qyvega.hu

import android.hardware.input.InputManager
import android.view.InputDevice
import android.view.View

/** A folio can be an internal I²C device reporting both MOUSE and TOUCHPAD. */
internal class Accessories(a: MainActivity) : Design(a), InputManager.InputDeviceListener {
    private val manager = a.getSystemService(InputManager::class.java)
    private val view = column()
    private var last: List<Boolean>? = null

    fun create(): View {
        view.addOnAttachStateChangeListener(object: View.OnAttachStateChangeListener {
            override fun onViewAttachedToWindow(v: View) {
                manager.registerInputDeviceListener(this@Accessories,a.main)
                refresh()
            }
            override fun onViewDetachedFromWindow(v: View) {
                manager.unregisterInputDeviceListener(this@Accessories)
            }
        })
        return view
    }

    override fun onInputDeviceAdded(deviceId: Int) = refresh()
    override fun onInputDeviceRemoved(deviceId: Int) = refresh()
    override fun onInputDeviceChanged(deviceId: Int) = refresh()

    private fun refresh() {
        val physical = manager.inputDeviceIds.asIterable().mapNotNull { manager.getInputDevice(it) }.filterNot { it.isVirtual }
        val keyboard = physical.any { it.keyboardType == InputDevice.KEYBOARD_TYPE_ALPHABETIC &&
            it.supportsSource(InputDevice.SOURCE_KEYBOARD) }
        val trackpad = physical.any { it.supportsSource(InputDevice.SOURCE_TOUCHPAD) }
        val mouse = physical.any { !it.supportsSource(InputDevice.SOURCE_TOUCHPAD) &&
            (it.supportsSource(InputDevice.SOURCE_MOUSE) || it.supportsSource(InputDevice.SOURCE_MOUSE_RELATIVE)) }
        val current = listOf(keyboard,trackpad,mouse)
        if (last == current) return
        last = current
        view.removeAllViews()
        val size = a.layoutSize
        val stacked = size.contentWidth < 654
        if ((!size.rail || size.compactLandscape) && current.none { it }) return
        view.add(heading("外接设备"),gap=if (size.compactLandscape) 12 else 22)
        val tiles = if (stacked) column() else row()
        view.add(tiles,gap=6)
        fun tile(symbol: String, title: String, connected: Boolean, actionName: String, click: () -> Unit) {
            val tint = if (connected) accent else secondary
            val pane = row().apply {
                background = target(card,20)
                if (size.compactLandscape) pad(10,10) else pad(14,14)
                add(Glyph(a,symbol,tint,23).apply {
                    background = shaped(alpha(tint,if (connected) 30 else 15),d(13))
                },d(40),d(40))
                val detail = column().apply {
                    add(text(t(title),15,ink,true))
                    val status = row()
                    val dot = if (connected) color(if (dark) "54DF90" else "24B15C") else alpha(secondary,90)
                    status.add(View(a).apply { background=shaped(dot,d(5)) },d(7),d(7))
                    status.add(hint(t(if (connected) "已连接" else "未连接")),WRAP,WRAP,gap=6)
                    add(status,gap=5)
                }
                add(detail,0,WRAP,1f,11)
                add(Glyph(a,"next",secondary,15),d(16),d(26),gap=4)
                tooltipText = t(actionName)
            }.action(click)
            val gap=if (tiles.childCount==0) 0 else if (stacked) 6 else 10
            if (stacked) tiles.add(pane,gap=gap) else tiles.add(pane,0,WRAP,1f,gap)
        }
        tile("keyboard","实体键盘",keyboard,"快捷键自测") { KeyboardLab(a).open() }
        tile("trackpad","触控板",trackpad,"触控板自测") { GestureLab(a).open(trackpad) }
        tile("mouse","鼠标",mouse,"鼠标与触控板") { a.home("input") }
    }
}
