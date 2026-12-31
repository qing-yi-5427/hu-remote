package top.qyvega.hu

import android.app.Dialog
import android.content.Context
import android.graphics.*
import android.graphics.drawable.ColorDrawable
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.StateListDrawable
import android.text.InputType
import android.text.TextUtils
import android.view.*
import android.view.accessibility.AccessibilityNodeInfo
import android.widget.*
import androidx.core.graphics.PathParser

// The controls draw their own chrome but keep Android's native roles. Read
// the live view state so services see toggles even without a page rebuild.
private class ControlRole(
    private val type: Class<*>, private val checked: ((View) -> Boolean)? = null
) : View.AccessibilityDelegate() {
    override fun onInitializeAccessibilityNodeInfo(host: View, info: AccessibilityNodeInfo) {
        super.onInitializeAccessibilityNodeInfo(host, info)
        info.className = type.name
        checked?.let {
            info.isCheckable = true
            info.isChecked = it(host)
        }
    }
}
private val switchRole = ControlRole(Switch::class.java) { it.isActivated }
private val radioRole = ControlRole(RadioButton::class.java) { it.isSelected }
private val buttonRole = ControlRole(Button::class.java)
private val iconRole = ControlRole(ImageButton::class.java)

internal const val MATCH = ViewGroup.LayoutParams.MATCH_PARENT
internal const val WRAP = ViewGroup.LayoutParams.WRAP_CONTENT
internal fun LinearLayout.add(v: View, w: Int = MATCH, h: Int = WRAP, weight: Float = 0f, gap: Int = 0) {
    addView(v, LinearLayout.LayoutParams(w, h, weight).apply {
        if (orientation == LinearLayout.VERTICAL) topMargin = context.dp(gap) else marginStart = context.dp(gap)
    })
}
internal fun View.pad(x: Int, y: Int = x) = setPadding(context.dp(x), context.dp(y), context.dp(x), context.dp(y))
internal fun View.show(visible: Boolean) { visibility = if (visible) View.VISIBLE else View.GONE }
internal fun shaped(fill: Int, r: Int, stroke: Int = 0, line: Int = 1) = GradientDrawable().apply {
    cornerRadius = r.toFloat()
    setColor(fill)
    if (stroke != 0) setStroke(line, stroke)
}

private val symbols = mapOf(
    "mac" to "M4 4H20Q22 4 22 6V15Q22 17 20 17H4Q2 17 2 15V6Q2 4 4 4ZM8 21H16M12 17V21",
    "add" to "M12 4V20M4 12H20",
    "close" to "M6 6L18 18M6 18L18 6",
    "back" to "M15 4L7 12L15 20",
    "next" to "M9 6L15 12L9 18",
    "check" to "M4 12L9 17L20 6",
    "edit" to "M4 16L16 4Q17 3 18 4L20 6Q21 7 20 8L8 20L3 21ZM14 6L18 10",
    "wifi" to "M2 8Q12 -1 22 8M5 12Q12 5 19 12M8 16Q12 12 16 16M11.5 19.5L12.5 19.5",
    "keyboard" to "M4 5H20Q22 5 22 7V17Q22 19 20 19H4Q2 19 2 17V7Q2 5 4 5ZM6 9H6.1M10 9H10.1M14 9H14.1M18 9H18.1M6 12H6.1M10 12H10.1M14 12H14.1M18 12H18.1M8 15.4H16",
    "mouse" to "M5 10Q5 2 12 2Q19 2 19 10V14Q19 22 12 22Q5 22 5 14ZM12 2V9M5 10H19",
    "trackpad" to "M5 4H19Q22 4 22 7V17Q22 20 19 20H5Q2 20 2 17V7Q2 4 5 4ZM2 15H22M12 15V20",
    "settings" to "M3 6H8M12 6H21M3 12H14M18 12H21M3 18H6M10 18H21M8 6a2 2 0 1 0 4 0a2 2 0 1 0 -4 0M14 12a2 2 0 1 0 4 0a2 2 0 1 0 -4 0M6 18a2 2 0 1 0 4 0a2 2 0 1 0 -4 0",
    "menu" to "M5 6H19M5 12H19M5 18H19",
    "eye" to "M2 12Q12 -2 22 12Q12 26 2 12ZM15 12A3 3 0 1 1 9 12A3 3 0 1 1 15 12",
    "more" to "M5 12H5.2M12 12H12.2M19 12H19.2",
    "file" to "M2 7Q2 5 4 5H9L11 7H20Q22 7 22 9V18Q22 20 20 20H4Q2 20 2 18ZM2 10H22",
    "clip" to "M9 5H6Q4 5 4 7V20Q4 22 6 22H18Q20 22 20 20V7Q20 5 18 5H15M9 3H15V7H9ZM8 12H16M8 16H13",
    "send" to "M12 17V3M7 8L12 3L17 8M4 14V19Q4 21 6 21H18Q20 21 20 19V14",
    "down" to "M12 3V16M7 11L12 16L17 11M4 16V19Q4 21 6 21H18Q20 21 20 19V16",
    "lock" to "M6 10H18Q20 10 20 12V19Q20 21 18 21H6Q4 21 4 19V12Q4 10 6 10ZM7 10V7A5 5 0 0 1 17 7V10M12 14V17",
    "pip" to "M8 19H4Q2 19 2 17V6Q2 4 4 4H20Q22 4 22 6V9M11 12H22V20H11ZM6 8L9 11M6 11H9V8",
    "audio" to "M3 9H7L12 5V19L7 15H3ZM16 9Q19 12 16 15M19 5Q26 12 19 19",
    "mute" to "M3 9H7L12 5V19L7 15H3ZM17 10L22 15M22 10L17 15",
    "power" to "M12 2V11M7 5A9 9 0 1 0 17 5",
    "chart" to "M3 13H7L10 5L14 19L17 11H21",
    "help" to "M2 12A10 10 0 1 0 22 12A10 10 0 1 0 2 12ZM9 9Q9 6 12 6Q15 6 15 9Q15 11 12 12V13M12 17V17.2",
    "save" to "M6 4Q6 3 8 3H16Q18 3 18 5V21L12 17L6 21Z",
    "home" to "M3 12L12 3L21 12M5 10V21H10V15H14V21H19V10",
    "arrow" to "M4 12H20M13 5L20 12L13 19",
    "play" to "M7 4L20 12L7 20Z",
    "trash" to "M3 6H21M9 6V3H15V6M6 6L7 21H17L18 6M10 10V17M14 10V17",
    "refresh" to "M20 12A8 8 0 1 1 17 6L20 9M20 4V9H15",
    "search" to "M3 10A7 7 0 1 0 17 10A7 7 0 1 0 3 10M15 15L21 21",
    "cmd" to "M8 8H5A3 3 0 1 1 8 5V19A3 3 0 1 1 5 16H19A3 3 0 1 1 16 19V5A3 3 0 1 1 19 8Z"
)

internal class Glyph(context: Context, symbol: String, tint: Int, private val side: Int) : View(context) {
    constructor(context: Context) : this(context, "menu", Color.BLACK, 21)
    private val path = PathParser.createPathFromPathData(symbols.getValue(symbol))
    private val ink = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        color = tint
        strokeWidth = if (symbol == "more") 3.4f else 1.8f
        style = Paint.Style.STROKE
        strokeCap = Paint.Cap.ROUND
        strokeJoin = Paint.Join.ROUND
    }
    override fun onDraw(canvas: Canvas) {
        val s = context.dp(side).toFloat()
        canvas.translate((width-s)/2, (height-s)/2)
        canvas.scale(s/24, s/24)
        canvas.drawPath(path, ink)
    }
}

internal open class Design(val a: MainActivity) {
    val dark get() = a.dark
    val ink get() = color(if (dark) "F5F7FF" else "18253E")
    val secondary get() = color(if (dark) "BCC7DF" else "505F7C")
    val accent get() = color(if (dark) "77B9FF" else "0064CE")
    val blue = color("0674F4")
    val red get() = color(if (dark) "FF9086" else "C63232")
    val card get() = if (dark) 0x30ffffff else 0x9bffffff.toInt()
    val hairline get() = alpha(secondary, 38)
    fun d(n: Int) = a.dp(n)
    fun t(key: String) = a.t(key)
    fun column() = LinearLayout(a).apply { orientation = LinearLayout.VERTICAL }
    fun row() = LinearLayout(a).apply { gravity = Gravity.CENTER_VERTICAL }
    fun scroll(inner: View) = ScrollView(a).apply {
        isVerticalScrollBarEnabled = false
        overScrollMode = View.OVER_SCROLL_IF_CONTENT_SCROLLS
        addView(inner, FrameLayout.LayoutParams(MATCH, WRAP))
    }
    fun text(value: CharSequence, size: Int = 15, tint: Int = ink, bold: Boolean = false) = TextView(a).apply {
        text = value
        textSize = size.toFloat()
        setTextColor(tint)
        includeFontPadding = false
        setLineSpacing(d(2).toFloat(),1f)
        if (bold) typeface = Typeface.create("sans-serif-medium", Typeface.BOLD)
    }
    fun hint(s: CharSequence) = text(s, 13, secondary)
    fun heading(key: String) = text(t(key), 13, secondary, true).apply {
        pad(6, 5)
        isAccessibilityHeading = true
    }

    fun target(fill: Int = 0, radius: Int = 18, primary: Boolean = false): StateListDrawable {
        val r = d(radius)
        val pressed = if (primary) color("005DCF") else alpha(accent,53)
        return StateListDrawable().apply {
            addState(intArrayOf(android.R.attr.state_pressed), shaped(pressed,r))
            addState(intArrayOf(android.R.attr.state_focused), shaped(fill,r,if (primary) Color.WHITE else accent,d(2)))
            addState(intArrayOf(android.R.attr.state_hovered), shaped(if (primary) color("1267D3") else alpha(accent,29),r))
            addState(intArrayOf(),shaped(fill,r))
        }
    }

    fun <T:View> T.action(click: () -> Unit): T = apply {
        isFocusable = true
        isClickable = true
        pointerIcon = PointerIcon.getSystemIcon(a, PointerIcon.TYPE_HAND)
        setOnClickListener { click() }
    }

    fun icon(symbol: String, title: String, fill: Int = card, tint: Int = ink, size: Int = 21, click: () -> Unit) =
        Glyph(a, symbol, tint, size).apply {
            accessibilityDelegate = iconRole
            contentDescription = title
            tooltipText = title
            background = target(fill, 32)
            minimumWidth = d(44)
            minimumHeight = d(44)
        }.action(click)

    fun button(title: String, primary: Boolean = false, danger: Boolean = false, click: () -> Unit) =
        text(title, 15, if (primary) Color.WHITE else if (danger) red else accent, true).apply {
            accessibilityDelegate = buttonRole
            gravity = Gravity.CENTER
            minimumHeight = d(46)
            pad(17,10)
            background = target(if (primary) blue else card, 30, primary)
        }.action(click)

    fun item(symbol: String, title: String, detail: CharSequence = "", fill: Int = 0, tint: Int = ink, click: () -> Unit): LinearLayout =
        row().apply {
            pad(12, 9)
            isScreenReaderFocusable = true
            minimumHeight = d(49)
            background = target(fill, 16)
            add(Glyph(a, symbol, if (tint == ink) accent else tint, 21), d(26),d(30))
            val contents = column().apply {
                add(text(title, 15, tint, true).apply { maxLines=2; ellipsize=TextUtils.TruncateAt.END })
                if (detail.isNotEmpty()) add(hint(detail).apply { maxLines=2; ellipsize=TextUtils.TruncateAt.END }, gap=3)
            }
            add(contents,0,WRAP,1f,11)
        }.action(click)

    fun field(label: String, value: String = "", password: Boolean = false, number: Boolean = false) =
        EditText(a).apply {
            importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS
            isSaveEnabled = false
            isSingleLine = true
            inputType = when {
                number -> InputType.TYPE_CLASS_NUMBER
                password -> InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
                else -> InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
            }
            typeface = Typeface.DEFAULT
            textSize = 16f
            minimumHeight = d(47)
            hint = label
            contentDescription = label
            setTextColor(ink)
            setHintTextColor(alpha(secondary,200))
            background = target(card, 15)
            pad(14, 10)
            setText(value)
        }

    fun switch(key: String, initial: Boolean, change: (Boolean) -> Unit): LinearLayout {
        val knob = View(a)
        val track = FrameLayout(a).apply { addView(knob, FrameLayout.LayoutParams(d(23),d(23))) }
        val line = row().apply {
            minimumHeight = d(48)
            pad(10, 6)
            background = target()
            accessibilityDelegate = switchRole
            isActivated = initial
            contentDescription = t(key)
            add(text(t(key)).apply { importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO },0,WRAP,1f)
            add(track,d(47),d(27),gap=8)
        }
        fun update() {
            val checked = line.isActivated
            line.stateDescription = t(if (checked) "开" else "关")
            track.background = shaped(if (checked) color("27B963") else alpha(secondary,85),d(20))
            knob.background = shaped(Color.WHITE,d(18))
            knob.elevation = d(2).toFloat()
            knob.layoutParams = FrameLayout.LayoutParams(d(23),d(23),Gravity.CENTER_VERTICAL or
                if (checked) Gravity.END else Gravity.START).apply { setMargins(d(2),0,d(2),0) }
        }
        update()
        return line.action {
            line.isActivated = !line.isActivated
            update()
            change(line.isActivated)
        }
    }

    fun View.radio(selected: Boolean) {
        isSelected = selected
        isScreenReaderFocusable = true
        accessibilityDelegate = radioRole
    }

    fun segments(names: List<String>, selected: Int, change: (Int) -> Unit): LinearLayout {
        val line = row().apply { pad(4); background = shaped(alpha(secondary,25),d(24)) }
        fun select(index: Int) {
            for (i in names.indices) {
                val child = line.getChildAt(i) as TextView
                val on = i == index
                child.background = target(if (on) if (dark) color("47546A") else Color.WHITE else 0,22)
                child.setTextColor(if (on) accent else secondary)
                child.isSelected = on
                child.elevation = if (on) d(2).toFloat() else 0f
            }
        }
        names.forEachIndexed { index, label ->
            line.add(text(label,14,ink,true).apply {
                accessibilityDelegate = radioRole
                minimumHeight = d(39)
                gravity = Gravity.CENTER
                pad(4,6)
            }.action { select(index); change(index) },0,WRAP,1f)
        }
        select(selected)
        return line
    }

    inner class Panel(val dialog: Dialog, val body: LinearLayout, val actions: LinearLayout) {
        fun close() = dialog.dismiss()
        fun option(symbol: String, label: String, detail: CharSequence = "", danger: Boolean = false, click: () -> Unit) {
            body.add(item(symbol, label, detail, tint=if(danger) red else ink) { close(); click() })
        }
        fun choice(symbol: String, label: String, selected: Boolean, detail: CharSequence = "", click: () -> Unit) {
            body.add(item(if (selected) "check" else symbol,label,detail) {
                close()
                click()
            }.apply { radio(selected) })
        }
        fun done(label: String, click: () -> Unit) {
            actions.add(button(label,true,click=click),0,WRAP,1f,gap=if(actions.childCount>0) 10 else 0)
        }
    }

    fun panel(title: String, width: Int = 466, build: Panel.() -> Unit): Panel {
        val dialog = Dialog(a)
        dialog.requestWindowFeature(Window.FEATURE_NO_TITLE)
        val view = column().apply { glass(dark, 30, .90f); pad(18,16) }
        val header = row().apply {
            pad(4,0)
            add(text(title,20,ink,true),0,WRAP,1f)
            add(icon("close",t("关闭"),card,secondary,17) { dialog.dismiss() },d(42),d(42),gap=6)
        }
        view.add(header)
        val body = column().apply { pad(2,4) }
        val actions = row()
        val p = Panel(dialog, body, actions)
        p.build()
        view.add(scroll(body), MATCH, WRAP,1f,8)
        if (actions.childCount > 0) view.add(actions, gap=12)
        dialog.setContentView(view)
        val win = dialog.window!!
        a.transparentBars(win)
        win.setBackgroundDrawable(ColorDrawable(Color.TRANSPARENT))
        win.setDimAmount(.28f)
        win.setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE)
        if (a.lockedByDefault) win.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        a.dialogs.add(dialog)
        dialog.setOnDismissListener { a.dialogs.remove(dialog) }
        dialog.show()
        a.styleBars(win,a.session != null)
        a.session?.let { session ->
            session.updatePip()
            win.decorView.addOnAttachStateChangeListener(object : View.OnAttachStateChangeListener {
                override fun onViewAttachedToWindow(v: View) = Unit
                override fun onViewDetachedFromWindow(v: View) {
                    a.main.post { if (a.session===session) session.updatePip() }
                }
            })
        }
        win.setLayout(minOf(d(width), a.windowManager.currentWindowMetrics.bounds.width()-d(20)), WRAP)
        return p
    }

    fun ask(title: String, message: String, confirm: String, yes: () -> Unit) {
        panel(title) {
            body.add(text(message).apply { pad(7,8); setTextIsSelectable(true) })
            actions.add(button(t("取消")) { close() },0,WRAP,1f)
            done(confirm) { close(); yes() }
        }
    }
}
