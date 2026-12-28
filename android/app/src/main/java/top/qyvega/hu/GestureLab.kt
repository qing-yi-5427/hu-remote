package top.qyvega.hu

import android.graphics.Color
import android.view.*
import android.widget.*
import top.qyvega.hu.input.RemoteWebView

/** Device-local gesture check. This view loads no HTML and never connects to a host. */
internal class GestureLab(a: MainActivity) : Design(a) {
    private val names = mapOf(
        "pad.move" to "移动指针", "pad.tap" to "轻点", "pad.right" to "右击", "pad.press" to "按下",
        "pad.scrollX" to "横向滚动", "pad.scrollY" to "纵向滚动", "pad.pinchIn" to "捏合",
        "pad.pinchOut" to "张开", "pad.threeUp" to "上滑", "pad.threeDown" to "下滑",
        "pad.threeLeft" to "左滑", "pad.threeRight" to "右滑", "pad.threeTap" to "三指轻点",
        "pad.fourUp" to "四指上滑", "pad.fourDown" to "四指下滑",
        "pad.fourLeft" to "四指左滑", "pad.fourRight" to "四指右滑",
        "pad.drag" to "拖移", "mouse.move" to "移动指针", "mouse.press" to "按下", "mouse.wheel" to "滚动"
    )
    private val seen=linkedSetOf<String>()
    private val bindings=mapOf("pad.threeUp" to 0,"pad.threeDown" to 1,"pad.threeLeft" to 2,
        "pad.threeRight" to 3,"pad.threeTap" to 4, "pad.fourUp" to 0, "pad.fourDown" to 1,
        "pad.fourLeft" to 2, "pad.fourRight" to 3)

    fun open(auto: Boolean = false) {
        val web = RemoteWebView(a).apply {
            settings.blockNetworkLoads=true
            settings.javaScriptEnabled=false
            isFocusableInTouchMode=true
            setBackgroundColor(Color.TRANSPARENT)
            inputOptions=a.prefs.inputs()
            gestureTest=true
        }
        val last=text(t("等待手势"),23,accent,true).apply { gravity=Gravity.CENTER }
        val result=text("",14,secondary).apply { gravity=Gravity.CENTER; pad(8) }
        val info=hint("").apply { gravity=Gravity.CENTER }
        val state=button(t("接管触控板"),true) { web.requestFocus(); web.toggleCapture() }.apply { isFocusable=false }
        var fingers=0
        fun refresh() {
            val device=t(if (web.hasPhysicalTrackpad) "已识别触控板" else "未识别到独立触控板")
            info.text=listOf(device,"${t("最多触点")}  $fingers").joinToString("    ·    ")
            result.text=seen.mapNotNull { names[it] }.distinct().joinToString("   ·   ") { t(it) }
            state.text=t(if (web.hasPointerCapture()) "释放触控板" else "接管触控板")
        }
        web.onGestureObserved={ event ->
            val count=event.removePrefix("pad.raw.").toIntOrNull() ?: 0
            val changed=count>fingers
            fingers=maxOf(fingers,count)
            if (event in names && seen.add(event) || changed) refresh()
            if (event in names) {
                val index=bindings[event]
                val label=t(names.getValue(event))+if (index!=null)
                    "   →   "+Settings(a).chord(web.inputOptions.trackpadBindings[index]) else ""
                if (last.text!=label) last.text=label
            }
        }
        web.onCaptureChanged={ refresh() }
        val lab=panel(t("触控板自测"),660) {
            body.add(hint(t(if (web.inputOptions.threeFingerDrag)
                "当前为三指拖移，四指滑动切换桌面。按 Esc 释放。测试不会连接 Mac。"
                else "在下方区域试试移动、双指滚动、捏合与三指滑动。接管后按 Esc 释放。测试不会连接 Mac。")).apply { pad(7) })
            val surface=FrameLayout(a).apply {
                background=shaped(card,d(18))
                val labels=column().apply { gravity=Gravity.CENTER; pad(10); add(info); add(last,gap=14); add(result,gap=8) }
                addView(web,MATCH,MATCH)
                addView(labels,MATCH,MATCH)
            }
            body.add(surface,MATCH,d(220),gap=10)
            actions.add(button(t("重置")) { seen.clear(); fingers=0; last.text=t("等待手势"); refresh(); web.requestFocus() },0,WRAP,1f)
            actions.add(state,0,WRAP,1.35f,10)
        }
        lab.dialog.setOnKeyListener { _,_,event -> web.handleRemoteKey(event) }
        lab.dialog.setOnDismissListener {
            a.dialogs.remove(lab.dialog)
            web.gestureTest=false
            (web.parent as? ViewGroup)?.removeView(web)
            web.destroy()
        }
        web.post {
            web.requestFocus()
            refresh()
            if (auto) web.postDelayed({ if (web.isAttachedToWindow && web.hasWindowFocus()) web.toggleCapture() },400)
        }
    }
}
