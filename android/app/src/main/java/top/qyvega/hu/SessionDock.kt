package top.qyvega.hu

import android.content.Context
import android.graphics.Color
import android.graphics.drawable.GradientDrawable
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.ViewConfiguration
import android.view.WindowInsetsController
import android.view.accessibility.AccessibilityManager
import android.widget.FrameLayout
import android.widget.LinearLayout
import kotlin.math.abs

// Android sends wheels and physical button changes separately from touch.
// Unhandled events can fall through a clickable control to the desktop below.
internal fun MotionEvent.isOverlayPointerAction() = when (actionMasked) {
    MotionEvent.ACTION_SCROLL, MotionEvent.ACTION_BUTTON_PRESS, MotionEvent.ACTION_BUTTON_RELEASE -> true
    else -> false
}

/** Only the small grip takes touches while the remote desktop is in use. */
internal class SessionDock(private val a: Context) : FrameLayout(a) {
    private val slop = ViewConfiguration.get(a).scaledTouchSlop
    private val accessibility = a.getSystemService(AccessibilityManager::class.java)
    private val hide = Runnable { collapse() }
    private val grip = FrameLayout(a)
    private val mark = FrameLayout(a)
    private val line = View(a)
    private val eye = Glyph(a,"eye",Color.WHITE,14)
    private var center = .5f
    private var initialBehavior: Int? = null
    var onCollapsed: () -> Unit = {}
    var expanded = false
        private set

    val tools: LinearLayout = object : LinearLayout(a) {
        override fun dispatchHoverEvent(event: MotionEvent): Boolean {
            if (event.actionMasked == MotionEvent.ACTION_HOVER_EXIT) scheduleHide()
            else this@SessionDock.removeCallbacks(hide)
            return super.dispatchHoverEvent(event)
        }
    }.apply {
        gravity = Gravity.CENTER
        background = shaped(0xd5202531.toInt(),a.dp(28),0x4fffffff)
        pad(4,3)
        // Never pass touches in the gaps between buttons to the Mac.
        isClickable = true
        isFocusable = false
        visibility = INVISIBLE
    }

    init {
        // Use the actual children so translation and animation keep their hit
        // areas aligned, leaving the rest of the top strip available to macOS.
        for (item in arrayOf(grip, tools)) {
            item.setOnGenericMotionListener { _, event -> event.isOverlayPointerAction() }
        }
        val top = Gravity.TOP or Gravity.CENTER_HORIZONTAL
        addView(tools, LayoutParams(WRAP, WRAP, top).apply { topMargin = a.dp(6) })
        addView(grip, LayoutParams(a.dp(64),a.dp(26),top))
        val radius = a.dp(9).toFloat()
        mark.background = GradientDrawable().apply {
            setColor(0xc9202531.toInt())
            cornerRadii = floatArrayOf(0f,0f,0f,0f,radius,radius,radius,radius)
            setStroke(1,0x55ffffff)
        }
        grip.addView(mark,LayoutParams(a.dp(46),a.dp(10),top))
        line.background = shaped(0xe6ffffff.toInt(),a.dp(2))
        mark.addView(line,LayoutParams(a.dp(25),a.dp(3),Gravity.CENTER))
        mark.addView(eye,LayoutParams(a.dp(18),a.dp(16),Gravity.CENTER))
        grip.setOnClickListener { expand() }
        grip.isFocusable = false
        dragHandle(grip, opening = true)
    }

    fun describe(label: String, viewOnly: String?) {
        val value = viewOnly != null
        grip.contentDescription = label
        eye.show(value)
        line.show(!value)
        mark.layoutParams = mark.layoutParams.apply { height = a.dp(if (value) 17 else 10) }
        grip.stateDescription = viewOnly
    }

    private fun position() {
        for (item in arrayOf(grip, tools)) {
            val x = (width * center - item.width / 2f).coerceIn(0f, maxOf(0, width - item.width).toFloat())
            item.translationX = x - item.left
        }
    }

    override fun onLayout(changed: Boolean, left: Int, top: Int, right: Int, bottom: Int) {
        super.onLayout(changed,left,top,right,bottom)
        position()
    }

    // A downward swipe starting at y=0 would otherwise open the notification
    // shade. Use transient bars only while this small handle owns the gesture.
    // Keeping this mode enabled would prevent system Back on some tablets.
    private fun startPull() {
        val controller = windowInsetsController ?: return
        if (initialBehavior == null) initialBehavior = controller.systemBarsBehavior
        controller.systemBarsBehavior = WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
    }

    private fun finishPull() {
        val original = initialBehavior ?: return
        initialBehavior = null
        windowInsetsController?.systemBarsBehavior = original
    }

    fun avoidStatusBar(overlap: Int) {
        val lp = tools.layoutParams as LayoutParams
        val top = a.dp(6) + overlap.coerceAtLeast(0)
        if (lp.topMargin != top) {
            lp.topMargin = top
            tools.layoutParams = lp
        }
    }

    fun dragHandle(handle: View, opening: Boolean = false) {
        var downX = 0f
        var downY = 0f
        var start = 0f
        var horizontal = false
        var moved = false
        var cancelled = false
        handle.setOnTouchListener { view, event ->
            if (opening) when (event.actionMasked) {
                MotionEvent.ACTION_DOWN -> startPull()
                MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> finishPull()
            }
            when (event.actionMasked) {
                MotionEvent.ACTION_DOWN -> {
                    downX = event.rawX
                    downY = event.rawY
                    start = center
                    moved = false
                    cancelled = false
                }
                MotionEvent.ACTION_POINTER_DOWN, MotionEvent.ACTION_CANCEL -> cancelled = true
                MotionEvent.ACTION_MOVE, MotionEvent.ACTION_UP -> if (!cancelled) {
                    val x = event.rawX - downX
                    val y = event.rawY - downY
                    if (!moved && maxOf(abs(x),abs(y)) >= slop) {
                        moved = true
                        horizontal = abs(x) > abs(y)
                    }
                    if (moved && horizontal && width > 0) {
                        val limit = (grip.width / (2f * width)).coerceAtMost(.5f)
                        center = (start + x / width).coerceIn(limit,1f-limit)
                        position()
                    }
                    if (event.actionMasked == MotionEvent.ACTION_UP) {
                        val pull = if (opening) y else -y
                        if (!moved || (!horizontal && pull >= maxOf(slop,a.dp(12)))) view.performClick()
                    }
                }
            }
            true
        }
    }

    override fun dispatchTouchEvent(event: MotionEvent): Boolean {
        val handled = super.dispatchTouchEvent(event)
        if (handled) when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> removeCallbacks(hide)
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> scheduleHide()
        }
        return handled
    }

    private fun scheduleHide() {
        if (!expanded) return
        removeCallbacks(hide)
        val flags = AccessibilityManager.FLAG_CONTENT_CONTROLS or AccessibilityManager.FLAG_CONTENT_ICONS
        postDelayed(hide,accessibility.getRecommendedTimeoutMillis(4000,flags).toLong())
    }

    fun expand() {
        if (!isShown) return
        if (!expanded) {
            expanded = true
            grip.visibility = INVISIBLE
            tools.animate().cancel()
            tools.translationY = -a.dp(29).toFloat()
            tools.alpha = .2f
            tools.visibility = VISIBLE
            tools.animate().translationY(0f).alpha(1f).setDuration(165).start()
        }
        scheduleHide()
    }

    fun collapse(animate: Boolean = true) {
        finishPull()
        removeCallbacks(hide)
        val wasOpen = expanded
        expanded = false
        tools.animate().cancel()
        grip.visibility = VISIBLE
        if (animate && tools.isShown) {
            // Stop accepting button presses as soon as the controls start to disappear.
            tools.visibility = INVISIBLE
            grip.animate().cancel()
            grip.translationY = -a.dp(8).toFloat()
            grip.animate().translationY(0f).setDuration(130).start()
        } else {
            tools.visibility = INVISIBLE
            grip.animate().cancel()
            grip.translationY = 0f
        }
        if (wasOpen && animate) onCollapsed()
    }

    override fun onWindowFocusChanged(hasWindowFocus: Boolean) {
        super.onWindowFocusChanged(hasWindowFocus)
        if (!hasWindowFocus) collapse(false)
    }

    override fun onDetachedFromWindow() {
        collapse(false)
        super.onDetachedFromWindow()
    }
}
