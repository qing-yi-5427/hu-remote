package top.qyvega.hu

import android.content.Intent
import android.content.pm.ShortcutInfo
import android.content.pm.ShortcutManager
import android.graphics.drawable.Icon
import android.view.*
import android.widget.*
import androidx.core.view.OneShotPreDrawListener

internal class Home(a: MainActivity) : Design(a) {
    private val nearbyList = column()
    private val saved = a.vault.profiles()
    private val pages = linkedMapOf("home" to ("mac" to "我的 Mac"), "input" to ("keyboard" to "键盘与指针"),
        "settings" to ("settings" to "设置"))
    private val size = a.layoutSize
    private val compact = size.compactLandscape

    private var settingsPane: ScrollView? = null

    // A picker (speed, shortcuts, language...) rebuilds the current page.
    // Keep only geometry and a keyboard position, never the old view tree.
    data class Position(val y: Int, val width: Int, val focusIndex: Int)

    fun position(): Position? {
        val pane = settingsPane ?: return null
        val focused = pane.findFocus()
        val index = if (focused == null || pane.isInTouchMode) -1
            else pane.getFocusables(View.FOCUS_FORWARD).indexOf(focused)
        return Position(pane.scrollY,pane.width,index)
    }

    private fun restore(pane: ScrollView, position: Position) {
        OneShotPreDrawListener.add(pane) {
            // A split/stacked layout change can reorder keyboard targets.
            if (position.focusIndex >= 0 && position.width == pane.width && !pane.isInTouchMode) {
                pane.getFocusables(View.FOCUS_FORWARD).getOrNull(position.focusIndex)?.requestFocus()
            }
            pane.scrollTo(0,position.y)
        }
    }

    fun create(position: Position? = null): View {
        val editing = a.page == "edit"
        val rail = if (editing) size.editorRail else size.rail
        val narrow = rail && size.iconRail
        val full = rail && !narrow
        val frame = if (rail) row() else column()
        frame.clipToPadding = false
        val active = if (editing) "home" else a.page
        fun side() = column().apply {
            if (narrow) gravity = Gravity.CENTER_HORIZONTAL
            pad(if (narrow) 6 else 14,if (narrow) 8 else 16)
            val title = row().apply {
                if (narrow) gravity = Gravity.CENTER else pad(10,8)
                val image = d(if (narrow) 36 else 42)
                add(ImageView(a).apply { setImageResource(R.drawable.hu) },image,image)
                if (!narrow) add(text(t("互"),24,ink,true),WRAP,WRAP,gap=10)
            }
            if (!narrow || size.height >= 270) add(title)
            pages.forEach { (page,tab) ->
                val selected = page == active
                val tint = if (selected) accent else ink
                val fill = if (selected) card else 0
                if (narrow) {
                    val entry = icon(tab.first,t(tab.second),fill,tint) { navigate(page) }
                    entry.isSelected = selected
                    add(entry,d(46),d(46),gap=if (page=="home" && size.height >= 270) 12 else 4)
                } else {
                    val entry = item(tab.first,t(tab.second),fill=fill,tint=tint) { navigate(page) }
                    entry.isSelected = selected
                    add(entry,gap=if (page=="home") 26 else 6)
                }
            }
            add(Space(a), MATCH,0,1f)
            if (narrow) add(icon("help",t("连接指南"),0) { help() },d(46),d(46),gap=4)
            else add(item("help",t("连接指南")) { help() })
        }
        val main = column().apply {
            glass(dark,if (full) 32 else 26,.76f)
            val inset = when { full -> 27; size.small -> 9; else -> 14 }
            pad(inset,when { full -> 22; compact -> 8; size.small -> 10; else -> 14 })
            val title = row().apply {
                if (editing) add(icon("back",t("返回")) { a.exitEditor() },d(44),d(44))
                val name = if (editing) if (a.editor?.existing == true) "编辑 Mac" else "添加 Mac"
                    else pages.getValue(active).second
                add(text(t(name),when { full -> 27; compact || size.small -> 21; else -> 23 },ink,true),
                    0,WRAP,1f,if (editing) 12 else 4)
                if (!rail && active=="home") add(icon("help",t("连接指南")) { help() },d(44),d(44),gap=6)
                if (!editing && active=="home") {
                    add(icon("add",t("添加 Mac"),blue,android.graphics.Color.WHITE) { a.edit() },d(44),d(44),gap=10)
                }
            }
            add(title)
            if (editing) a.editor!!.build(this,title)
            else {
                val body = column().apply { pad(2,if (compact) 2 else 6) }
                when (active) {
                    "home" -> {
                        if (a.support.crashed) {
                            body.add(item("chart",t("上次意外退出"),t("查看诊断与反馈"),card) { a.support.feedback() },gap=8)
                        }
                        addSaved(body)
                        body.add(nearbyList)
                        body.add(Accessories(a).create())
                        devices()
                    }
                    "input" -> Settings(a).input(body)
                    else -> Settings(a).general(body)
                }
                val pane = scroll(body)
                if (active != "home") {
                    settingsPane = pane
                    if (position != null) restore(pane,position)
                }
                add(pane, MATCH,0,1f,if (compact || size.height < 560) 3 else 10)
            }
        }
        if (rail) {
            if (narrow) frame.pad(8,6) else frame.pad(23,20)
            val navigation = scroll(side()).apply {
                isFillViewport = true
                glass(dark,if (narrow) 28 else 32,.42f)
            }
            frame.add(navigation,d(if (narrow) 62 else 248),MATCH)
            frame.add(main,0,MATCH,1f,if (narrow) 9 else 18)
        } else {
            if (compact || size.small) frame.pad(6,5) else frame.pad(10,9)
            frame.add(main,MATCH,0,1f)
            if (!editing) {
                val tabs = row().apply { glass(dark,33,.60f); pad(6,5) }
                pages.forEach { (page,tab) ->
                    val selected = page == active
                    val c = if (selected) accent else secondary
                    val button = column().apply {
                        gravity=Gravity.CENTER
                        background=target(if (selected) card else 0,30)
                        add(Glyph(a,tab.first,c,20),d(30),d(27))
                        isSelected = selected
                        add(text(t(tab.second),if (size.small) 10 else 11,c,true).apply {
                            gravity=Gravity.CENTER
                            maxLines=2
                            ellipsize=android.text.TextUtils.TruncateAt.END
                        },MATCH,WRAP)
                    }.action { navigate(page) }
                    tabs.add(button,0,d(if (size.small) 54 else 58),1f)
                }
                frame.add(tabs,gap=10)
            }
        }
        return frame
    }

    private fun navigate(page: String) {
        a.editor?.dispose()
        a.editor = null
        a.home(page)
    }

    private fun welcome(): View {
        val horizontal = size.heroRow
        val short = compact || size.height < 600
        val veryShort = size.height < 290
        val intro = column().apply {
            val alignment = if (horizontal) Gravity.START else Gravity.CENTER
            gravity = alignment
            add(text(t("连接你的 Mac"),when { veryShort -> 19; horizontal && !short -> 26; else -> 21 },ink,true)
                .apply { gravity=alignment })
            if (!veryShort) add(text(t("打开 Mac 的屏幕共享，在同一网络下选择设备，或直接输入地址。"),
                if (short) 14 else 15,secondary).apply {
                gravity=alignment
                setLineSpacing(d(if (short) 2 else 5).toFloat(),1f)
            },gap=if (short) 5 else 11)
            add(button(t("添加 Mac"),true) { a.edit() },WRAP,WRAP,
                gap=when { veryShort -> 5; short -> 10; else -> 21 })
        }
        val hero = if (horizontal) row() else column()
        hero.apply {
            background = shaped(card,d(23),alpha(android.graphics.Color.WHITE,if (dark) 28 else 150))
            when { veryShort -> pad(15,7); short -> pad(15,12); horizontal -> pad(26,27); else -> pad(18,20) }
            if (horizontal) {
                add(intro,0,WRAP,if (short) 1.35f else 1.12f)
                if (size.contentWidth >= 405) add(Illustration(a),0,
                    d(when { veryShort -> 70; short -> 135; else -> 202 }),1f,12)
            } else {
                if (!veryShort && size.height >= 450) add(Illustration(a),MATCH,
                    d(when { size.height < 560 -> 70; short -> 98; else -> 140 }))
                add(intro,gap=if (short) 4 else 13)
            }
        }
        return hero
    }

    // Discovery can update during a press or while the keyboard is focused
    // on a saved Mac. Only rebuild the nearby section on those callbacks.
    private fun addSaved(body: LinearLayout) {
        if (saved.isEmpty()) body.add(welcome(),gap=4)
        else {
            body.add(heading("已保存"),gap=3)
            var line = row()
            val cols = size.savedColumns
            saved.forEachIndexed { index, profile ->
                if (index % cols == 0) {
                    line = row()
                    body.add(line,gap=9)
                }
                val pane = column().apply {
                    background = target(card,23)
                    pad(14,12)
                    val top = row().apply {
                        add(Glyph(a,"mac",accent,30),d(39),d(42))
                        add(Space(a),0,WRAP,1f)
                        add(icon("more",t("更多"),0) { actions(profile) },d(44),d(44))
                    }
                    add(top)
                    add(text(profile.title,18,ink,true).apply { maxLines=1; ellipsize=android.text.TextUtils.TruncateAt.END },gap=7)
                    add(hint(profile.endpoint).apply { maxLines=1; ellipsize=android.text.TextUtils.TruncateAt.END },gap=4)
                    val mode = when(profile.session) { "highperf" -> "高性能虚拟屏"; "virtual" -> "标准虚拟屏"; else -> "Mac 原屏" }
                    add(text(t(mode) + if (profile.ssh) " · SSH" else "",13,accent,true),gap=14)
                }.action { a.select(profile) }
                pane.setOnLongClickListener { actions(profile); true }
                line.add(pane,0,WRAP,1f,if (index%cols>0) 10 else 0)
            }
            repeat((cols - saved.size%cols)%cols) { line.add(Space(a),0,WRAP,1f,10) }
        }
    }

    fun devices() {
        if (a.page != "home") return
        nearbyList.removeAllViews()
        val auto = a.discoveryEnabled
        val localHeader=row().apply {
            add(heading("局域网中的 Mac"),0,WRAP,1f)
            if (auto) add(icon("refresh",t("重新查找"),0,accent,17) { a.refreshDiscovery() },d(44),d(44))
        }
        nearbyList.add(localHeader,gap=when {
            size.height < 290 -> 4
            compact || size.height < 560 -> 9
            else -> if (auto) 13 else 22
        })
        val nearby = a.nearby.filter { nearby -> saved.none { it.service == nearby.service && it.port == nearby.port } }
        if (!auto || nearby.isEmpty()) {
            val title=when {
                !auto -> "自动发现已关闭"
                a.discoveryState==DiscoveryState.OFFLINE -> "连接局域网后自动查找"
                a.discoveryState==DiscoveryState.UNAVAILABLE -> "暂时无法查找，请重试"
                a.discoveryState==DiscoveryState.EMPTY -> "暂未发现 Mac"
                a.nearby.isNotEmpty() -> "已发现的设备都在已保存列表中"
                else -> "正在查找设备"
            }
            val detail=when {
                !auto -> "点按以开启自动发现"
                a.discoveryState==DiscoveryState.EMPTY -> "检查 Mac 的屏幕共享，或点按输入地址。"
                else -> "输入 IP 地址或主机名"
            }
            nearbyList.add(item("wifi",t(title),t(detail),card) {
                if (auto) a.edit() else a.enableDiscovery()
            }
                .apply { add(Glyph(a,"next",secondary,16),d(18),d(30)) },gap=6)
        } else nearby.forEach { mac ->
            nearbyList.add(item("mac",mac.service,mac.ip,card) {
                a.edit(Profile(service=mac.service,host=mac.ip,port=mac.port,label=mac.service))
            },gap=7)
        }
    }

    fun sessionEnded(notice: SessionNotice) {
        val profile = notice.profile
        panel(t(if (notice.backgroundTimeout) "后台超时" else "连接失败")) {
            body.add(text(notice.message).apply { pad(5,9) })
            if (notice.retry != null && profile in saved) {
                option("play",t("连接"),profile.title) { a.select(profile,notice.retry) }
            }
            if (notice.backgroundTimeout) {
                option("settings",t("设置")) { navigate("settings") }
            } else {
                option("edit",t("编辑 Mac")) { a.edit(profile) }
                option("help",t("连接指南")) { help(profile) }
                option("chart",t("诊断与反馈")) { a.support.feedback() }
            }
        }
    }

    private fun actions(profile: Profile) {
        panel(profile.title) {
            option("play",t("连接")) { a.select(profile) }
            option("edit",t("编辑 Mac")) { a.edit(profile) }
            if (profile.wake.isNotBlank()) option("power",t("网络唤醒")) {
                a.io.execute {
                    val ok = runCatching { wake(profile.wake) }.isSuccess
                    a.runOnUiThread { a.notice(t(if(ok) "已发送唤醒包" else "发送失败")) }
                }
            }
            option("home",t("添加到主屏幕")) {
                val manager = a.getSystemService(ShortcutManager::class.java)
                val shortcut = ShortcutInfo.Builder(a,profile.id)
                    .setShortLabel(profile.title.take(30))
                    .setIcon(Icon.createWithResource(a,R.drawable.launcher))
                    .setIntent(Intent(a,MainActivity::class.java).setAction(Intent.ACTION_VIEW).putExtra("profile",profile.id))
                    .build()
                if (!manager.isRequestPinShortcutSupported || !manager.requestPinShortcut(shortcut,null))
                    a.notice(t("系统不支持此操作"))
            }
            option("trash",t("删除设备"),danger=true) {
                ask(t("删除设备"),profile.title,t("删除")) {
                    a.vault.delete(profile.id)
                    a.getSystemService(ShortcutManager::class.java).disableShortcuts(listOf(profile.id))
                    a.home()
                }
            }
        }
    }

    private fun help(failed: Profile? = null) {
        panel(t("连接指南"),536) {
            listOf("在 Mac 上打开「系统设置 → 通用 → 共享 → 屏幕共享」，允许你的账户访问。",
                "在同一网络下选择 Mac，也可以填写地址和屏幕共享端口。首次登录请核对设备。",
                "Apple 芯片 Mac 可使用高性能虚拟屏和声音。原屏会显示 Mac 当前的桌面。",
                "用单指移动指针，双指滚动或轻点右击，三指轻点打开键盘。在「键盘与指针」查看或更改修饰键映射。"
            ).forEachIndexed { i, line -> body.add(text("${i+1}.  " + t(line)).apply { pad(5,8) }) }
            when {
                a.editor != null -> done(t("返回")) { close() }
                failed != null -> done(t("编辑 Mac")) { close(); a.edit(failed) }
                else -> done(t("添加 Mac")) { close(); a.edit() }
            }
        }
    }
}
