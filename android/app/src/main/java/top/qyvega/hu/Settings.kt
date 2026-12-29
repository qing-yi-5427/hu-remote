package top.qyvega.hu

import android.app.KeyguardManager
import android.content.Intent
import android.view.Gravity
import android.widget.*
import top.qyvega.hu.input.InputOptions
import top.qyvega.hu.input.MacKeys
import top.qyvega.hu.input.ModifierLayout
import top.qyvega.hu.input.ShortcutService
import top.qyvega.hu.input.TrackpadZoom

internal class Settings(a: MainActivity) : Design(a) {
    private val prefs = a.prefs
    private val opts get() = prefs.inputs()
    private val modifiers = ModifierLabels(::t)
    // Keep one scroll container for both columns. Narrow panes and large
    // text use the same sections in their original reading order.
    private fun columns(body: LinearLayout): Pair<LinearLayout,LinearLayout> {
        if (!a.layoutSize.splitSettings(a.resources.configuration.fontScale)) return body to body
        val left=column()
        val right=column()
        body.add(row().apply {
            gravity=Gravity.TOP
            add(left,0,WRAP,1f)
            add(right,0,WRAP,1f,18)
        })
        return left to right
    }

    private fun section(body: LinearLayout, title: String): LinearLayout {
        body.add(heading(title),gap=10)
        val inner=column().apply {
            background=shaped(if (dark) alpha(card,27) else card,d(20),
                alpha(android.graphics.Color.WHITE,if (dark) 27 else 157))
            pad(7,5)
        }
        body.add(inner,gap=3)
        return inner
    }

    fun input(body: LinearLayout) {
        val (pointer,keyboard)=columns(body)
        val pad=section(pointer,"键盘盖触控板")
        pad.add(item("trackpad",t("触控板自测"),t("在本机验证触点和手势")) { GestureLab(a).open(true) })
        pad.add(switch("会话中自动接管触控板",opts.captureTrackpad) { prefs.set("captureTrackpad",it) })
        fun swipeHint(drag: Boolean) = t(if (drag)
            "三指用于拖移，切换桌面和查看窗口改用四指。如果只能识别三个触点，请关闭此项。"
            else "接管后用三指上滑打开调度中心，下滑查看应用窗口，左右滑动切换桌面。按 Esc 释放。")
        val swipeInfo = hint(swipeHint(opts.threeFingerDrag)).apply { pad(10,5) }
        pad.add(switch("三指拖移，四指切换桌面",opts.threeFingerDrag) {
            prefs.set("threeFingerDrag",it)
            swipeInfo.text = swipeHint(it)
        })
        pad.add(swipeInfo)
        pad.add(item("trackpad",t("双指捏合"),zoomSummary()) { zoomPicker() })
        pad.add(hint(zoomHint(prefs.trackpadZoom)).apply { pad(10,5) })
        val keys = section(keyboard,"外接键盘")
        keys.add(item("keyboard",t("快捷键自测"),t("在本机测试")) { KeyboardLab(a).open() })
        keys.add(switch("接管系统快捷键",opts.systemShortcuts) {
            prefs.set("systemShortcuts",it)
            if (it && !ShortcutService.nativeAvailable(a) && !ShortcutService.enabled) service()
        })
        keys.add(hint(t(if (ShortcutService.nativeAvailable(a))
            "仅远程桌面在前台时接管系统组合键。长按 Esc 退出。"
            else "需要在系统辅助功能里启用快捷键服务。仅处理前台会话的按键。")).apply { pad(10,5) })
        keys.add(item("cmd",t("辅助功能快捷键服务"),t(if (ShortcutService.enabled) "开" else "关")) { service() })
        keys.add(item("keyboard",t("修饰键映射"),modifierSummary()) { modifierPicker() })
        keys.add(hint(modifiers.position).apply { pad(10,4) })
        keys.add(hint(modifiers.legend + "\n" + modifiers.examples(prefs.modifierLayout)).apply { pad(10,4) })
        keys.add(switch("原样发送 Caps Lock",opts.capsLockPassthrough) { prefs.set("caps",it) })
        keys.add(hint(t("默认单按 Caps Lock 发送 ⌃空格切换 Mac 输入法。")).apply { pad(10,6) })
        keys.add(switch("使用本地键盘布局输入字符",opts.translateKeys) { prefs.set("translate",it) })
        keys.add(switch("文本光标自动唤起软键盘",opts.autoKeyboard) { prefs.set("autoKeyboard",it) })
        keys.add(hint(t("检测到实体键盘时不自动弹出。")).apply { pad(10,6) })
        keys.add(item("keyboard",t("编辑快捷键菜单"),prefs.shortcuts().joinToString("  ") { chord(it) }) { shortcuts() })
        val mouse = section(pointer,"鼠标与触控板")
        mouse.add(segments(listOf(t("触控板"),t("直接触控")),if(opts.trackpad) 0 else 1) { prefs.set("trackpad",it==0) })
        mouse.add(switch("反转滚动方向",opts.reverseScroll) { prefs.set("reverseScroll",it) })
        mouse.add(item("mouse",t("指针速度"),"${opts.speed}×") {
            panel(t("指针速度")) {
                listOf(.5f,.75f,1f,1.25f,1.5f,2f,3f).forEach { v ->
                    option(if (opts.speed==v) "check" else "mouse","${v}×") { prefs.set("speed",v.toString()); a.home() }
                }
            }
        })
        mouse.add(switch("电视遥控器控制指针",opts.keyboardPointer) { prefs.set("tv",it) })
        gestures(section(pointer,"触控板手势"), true)
        gestures(section(keyboard,"触屏三指手势"), false)
    }

    private fun zoomName(mode: TrackpadZoom) = t(when (mode) {
        TrackpadZoom.APP -> "Mac 应用"
        TrackpadZoom.SHORTCUT -> "快捷键"
        TrackpadZoom.LOCAL -> "本地画面"
        TrackpadZoom.OFF -> "关"
    })

    private fun zoomHint(mode: TrackpadZoom) = t(when (mode) {
        TrackpadZoom.APP -> "在指针处连续缩放。连接不支持原生手势时自动使用快捷键。"
        TrackpadZoom.SHORTCUT -> "使用 ⌘+ 和 ⌘− 逐档缩放，实际幅度由 Mac 应用决定。"
        TrackpadZoom.LOCAL -> "跟随手指连续缩放本地画面，Mac 应用的缩放比例不变。"
        TrackpadZoom.OFF -> "双指滚动仍可用，捏合不再触发缩放。"
    })

    fun zoomSummary(): String {
        val mode = prefs.trackpadZoom
        val current = mode.forServer(a.session?.web?.nativeMagnifyAvailable != false)
        return if (mode == current) zoomName(mode) else zoomName(mode) + " → " + zoomName(current)
    }

    fun zoomPicker() {
        val selected = prefs.trackpadZoom
        panel(t("双指捏合")) {
            TrackpadZoom.entries.forEach { mode ->
                val active = mode == selected
                body.add(row().apply {
                    pad(10,10)
                    background = target(if (active) alpha(accent,22) else 0,16)
                    isSelected = active
                    add(column().apply {
                        add(text(zoomName(mode),15,if (active) accent else ink,true))
                        add(hint(zoomHint(mode)),gap=3)
                    },0,WRAP,1f)
                    if (active) add(Glyph(a,"check",accent,20),d(20),d(24),gap=4)
                }.action {
                    close()
                    if (!active) {
                        prefs.trackpadZoom = mode
                        val session = a.session
                        if (session == null) a.home() else session.web?.inputOptions = prefs.inputs()
                    }
                })
            }
        }
    }

    fun modifierSummary() = modifiers.summary(prefs.modifierLayout)

    fun modifierPicker() {
        val selected = prefs.modifierLayout
        panel(t("修饰键映射")) {
            body.add(hint(modifiers.position).apply { pad(10,5) })
            body.add(hint(modifiers.legend + "\n" + modifiers.examples(selected)).apply { pad(10,5) })
            ModifierLayout.entries.forEach { layout ->
                val active = layout == selected
                body.add(row().apply {
                    minimumHeight = d(49)
                    pad(10,8)
                    background = target(if (active) alpha(accent,22) else 0,16)
                    isSelected = active
                    add(text(modifiers.summary(layout),15,if (active) accent else ink,true),0,WRAP,1f)
                    if (active) add(Glyph(a,"check",accent,20),d(20),d(24),gap=4)
                }.action {
                    close()
                    if (!active) {
                        prefs.modifierLayout = layout
                        val session = a.session
                        if (session == null) a.home() else session.web?.inputOptions = prefs.inputs()
                    }
                })
            }
            body.add(hint(t("菜单和手势不变。部分组合键可能由系统先处理。")).apply { pad(10,8) })
        }
    }

    private fun gestures(gestures: LinearLayout, external: Boolean) {
        val defaults=if (external) InputOptions.defaultTrackpadBindings else InputOptions.defaultBindings
        val bindings=if (external) opts.trackpadBindings else opts.bindings
        val names = listOf("上滑","下滑","左滑","右滑","轻点")
        names.forEachIndexed { index, label ->
            gestures.add(item("cmd",t(label),chord(bindings[index])) {
                panel(t(label)) {
                    val value = field("Ctrl+Up",bindings[index])
                    this.body.add(value)
                    this.body.add(hint(t("使用 Cmd、Opt、Ctrl、Shift 和键名，以 + 连接。Keyboard 表示软键盘。")).apply { pad(5,9) })
                    actions.add(button(t("重置")) { value.setText(defaults[index]) },0,WRAP,1f)
                    done(t("保存")) {
                        val binding = value.text.toString().trim()
                        if (InputOptions.validShortcut(binding)) {
                            prefs.set(if (external) "padGesture$index" else "gesture$index",binding); close(); a.home()
                        } else a.notice(t("无效快捷键"))
                    }
                }
            })
        }
    }

    fun shortcuts() {
        panel(t("编辑快捷键菜单")) {
            val keys = field("Cmd+Tab",prefs.shortcuts().joinToString("\n")).apply {
                isSingleLine = false
                setHorizontallyScrolling(false)
                setLines(8)
                gravity=Gravity.START or Gravity.TOP
            }
            body.add(hint(t("每行一个组合键，按行排序，最多 32 个。")).apply { pad(4,8) })
            body.add(keys)
            actions.add(button(t("重置")) { keys.setText(InputOptions.defaultShortcuts.joinToString("\n")) },0,WRAP,1f)
            done(t("保存")) {
                val list = keys.text.toString().lines().map { it.trim() }.filter { it.isNotEmpty() }
                if (list.size in 1..32 && list.all { InputOptions.validShortcut(it) }) {
                    prefs.set("shortcuts",list.joinToString("\n"))
                    close()
                    if (a.session==null) a.home()
                } else a.notice(t("无效快捷键"))
            }
        }
    }

    private fun service() {
        ask(a.getString(R.string.hu_shortcut_service),t("仅在控制 Mac 时转发外接键盘快捷键，不读取屏幕内容，不记录按键。你可以随时在系统设置中关闭。"),t("打开设置")) {
            runCatching { a.startActivity(Intent(android.provider.Settings.ACTION_ACCESSIBILITY_SETTINGS)) }
                .onFailure { a.notice(t("系统不支持此操作")) }
        }
    }

    fun general(body: LinearLayout) {
        val (app,network)=columns(body)
        val look = section(app,"外观")
        val styles = listOf("system","light","dark")
        look.add(segments(listOf(t("跟随系统"),t("浅色"),t("深色")),styles.indexOf(prefs.value("appearance","system"))) {
            prefs.set("appearance", styles[it]); a.home()
        })
        look.add(item("settings",t("语言"), prefs.languages[prefs.locale].orEmpty()) {
            panel(t("语言")) {
                (mapOf("" to t("跟随系统")) + prefs.languages).forEach { (lang,label) ->
                    option(if (prefs.value("language")==lang) "check" else "next", label) {
                        prefs.set("language",lang)
                        a.home()
                    }
                }
            }
        })
        val connection = section(network,"连接与后台")
        connection.add(switch("自动发现局域网设备",a.discoveryEnabled) { prefs.set("discover",it) })
        connection.add(switch("自动重连",prefs.flag("reconnect",true)) { prefs.set("reconnect",it) })
        if (android.os.Build.VERSION.SDK_INT >= 34) {
            connection.add(switch("标准桌面原生显示",prefs.flag("nativeRaw",true)) { prefs.set("nativeRaw",it) })
        }
        connection.add(switch("低延迟 Wi-Fi",prefs.lowLatencyWifi) { prefs.lowLatencyWifi=it })
        connection.add(hint(t("仅在前台高性能会话中启用，可能增加耗电或降低吞吐量。")).apply { pad(10,5) })
        connection.add(switch("自动同步剪贴板",prefs.flag("sync",true)) { prefs.set("sync",it) })
        connection.add(switch("返回桌面时进入画中画",prefs.flag("pip")) { prefs.set("pip",it) })
        if (supportsMediaRecovery) {
            connection.add(switch("画面延迟过大时跳过积压帧",prefs.flag("recoverSlowVideo",true)) {
                prefs.set("recoverSlowVideo",it)
            })
            connection.add(switch("声音持续卡顿时切换解码器",prefs.flag("recoverSlowAudio",true)) {
                prefs.set("recoverSlowAudio",it)
            })
        }
        connection.add(switch("后台继续播放声音",prefs.flag("backgroundAudio",true)) { prefs.set("backgroundAudio",it) })
        val timeout = prefs.value("timeout","10").toIntOrNull() ?: 10
        fun duration(minutes: Int) = when (minutes) {
            -1 -> t("立即断开")
            0 -> t("保持连接")
            else -> "$minutes min"
        }
        connection.add(item("power",t("后台超时"),duration(timeout)) {
            panel(t("后台超时")) {
                listOf(-1,1,5,10,30,60,0).forEach { minutes ->
                    option(if (minutes==timeout) "check" else "power",duration(minutes)) {
                        prefs.set("timeout",minutes.toString()); a.home()
                    }
                }
            }
        })
        val privacy = section(app,"隐私与安全")
        privacy.add(item("lock",t("应用锁"),t(if (a.lockedByDefault) "开" else "关")) {
            a.verify(t("应用锁")) { prefs.set("lock",!a.lockedByDefault); a.home() }
        })
        privacy.add(hint(t("开启后，返回应用需要指纹、面容或锁屏密码，并停用自动画中画。")).apply { pad(10,5) })
        val more = section(app,"关于")
        val preview = BuildConfig.NATIVE_PREVIEW
        val edition = if (preview) t("原生预览版") else "Hu · Android"
        more.add(item("refresh",t(if (preview) "版本与更新" else "检查更新"),"$edition  ${BuildConfig.VERSION_NAME}") {
            a.support.checkUpdate()
        })
        more.add(item("chart",t("诊断与反馈")) { a.support.feedback() })
        more.add(item("help",t("开源许可")) { a.support.licenses() })
    }

    fun chord(key: String) = if (key.trim().equals("Keyboard", true)) t("软键盘") else MacKeys.shortcutTitle(key)
}
