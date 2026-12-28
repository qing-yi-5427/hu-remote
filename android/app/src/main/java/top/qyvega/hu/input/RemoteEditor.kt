package top.qyvega.hu.input

import android.annotation.TargetApi
import android.os.Build
import android.text.Editable
import android.text.Selection
import android.text.SpannableStringBuilder
import android.view.KeyEvent
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.CompletionInfo
import android.view.inputmethod.TextAttribute

/**
 * A private composing buffer for the current IME connection. Only final text crosses the
 * wire. Never read Mac fields or keep committed text for suggestion/history requests.
 */
internal open class RemoteEditor(
    private val view: RemoteInputView,
    private val current: () -> Boolean,
) : BaseInputConnection(view, true) {
    private val composing = SpannableStringBuilder().apply { Selection.setSelection(this, 0) }
    private var closed = false
    private fun live() = !closed && current()

    override fun getEditable(): Editable = composing

    override fun setComposingText(text: CharSequence, newCursorPosition: Int): Boolean {
        if (!live()) return false
        clearBuffer()
        return super.setComposingText(text, newCursorPosition)
    }

    override fun commitText(text: CharSequence, newCursorPosition: Int): Boolean {
        if (!live()) return false
        val result = text.toString()
        clearBuffer()
        if (result.isNotEmpty()) view.typeText(result)
        return true
    }

    override fun commitCompletion(text: CompletionInfo?): Boolean =
        text?.text?.let { commitText(it, 1) } ?: false

    override fun finishComposingText(): Boolean {
        if (composing.isNotEmpty() && live()) return commitText(composing, 1)
        clearBuffer()
        return true
    }

    override fun deleteSurroundingText(beforeLength: Int, afterLength: Int) =
        delete(beforeLength, afterLength, false)

    override fun deleteSurroundingTextInCodePoints(beforeLength: Int, afterLength: Int) =
        delete(beforeLength, afterLength, true)

    private fun delete(beforeLength: Int, afterLength: Int, codePoints: Boolean): Boolean {
        if (!live() || beforeLength !in 0..256 || afterLength !in 0..256) return false
        if (composing.isNotEmpty()) {
            // Never send a destructive key to the remote field for unfinished local text.
            val range = ImeEdits.deletion(
                composing, Selection.getSelectionStart(composing), Selection.getSelectionEnd(composing),
                beforeLength, afterLength, codePoints,
            ) ?: return false
            composing.delete(range.end, range.after)
            composing.delete(range.before, range.start)
            return true
        }
        view.deleteText(beforeLength, afterLength)
        return true
    }

    override fun performEditorAction(actionCode: Int): Boolean =
        live() && finishComposingText() && view.shortcut("Enter")

    override fun performContextMenuAction(id: Int): Boolean {
        if (!live()) return false
        return when (id) {
            android.R.id.copy -> view.shortcut("Cmd+C")
            android.R.id.cut -> view.shortcut("Cmd+X")
            android.R.id.paste -> view.shortcut("Cmd+V")
            android.R.id.selectAll -> view.shortcut("Cmd+A")
            else -> false
        }
    }

    override fun sendKeyEvent(event: KeyEvent): Boolean {
        if (!live()) return false
        if (event.action == KeyEvent.ACTION_DOWN && !event.isCanceled && edit(event.keyCode)) return true
        return view.handleImeKey(event)
    }

    /** Shared by IME, hardware and shelf actions. A local deletion must stay local.
     * For Enter and Tab the commit precedes the normal remote key event. */
    internal fun edit(code: Int): Boolean {
        if (composing.isEmpty() || !live()) return false
        return when (code) {
            KeyEvent.KEYCODE_DEL -> { deleteSurroundingTextInCodePoints(1, 0); true }
            KeyEvent.KEYCODE_FORWARD_DEL -> { deleteSurroundingTextInCodePoints(0, 1); true }
            KeyEvent.KEYCODE_ESCAPE -> { clearBuffer(); true }
            KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER, KeyEvent.KEYCODE_TAB -> !finishComposingText()
            else -> false
        }
    }

    private fun clearBuffer() {
        composing.clear()
        composing.clearSpans()
        Selection.setSelection(composing, 0)
    }

    override fun closeConnection() {
        closed = true
        clearBuffer()
        super.closeConnection()
    }

    companion object {
        fun create(view: RemoteInputView, current: () -> Boolean): RemoteEditor =
            if (Build.VERSION.SDK_INT >= 34) RemoteEditor34(view, current) else RemoteEditor(view, current)
    }
}

/** Android 14's BaseInputConnection.replaceText only edits its private Editable. */
@TargetApi(34)
private class RemoteEditor34(view: RemoteInputView, current: () -> Boolean) : RemoteEditor(view, current) {
    override fun replaceText(
        start: Int, end: Int, text: CharSequence, newCursorPosition: Int, textAttribute: TextAttribute?,
    ): Boolean {
        // The only addressable text here is the current composition. Never guess which
        // committed Mac characters to erase for a stale suggestion or correction.
        val next = ImeEdits.replacement(getEditable(), start, end, text) ?: return false
        return commitText(next, newCursorPosition)
    }
}

internal object ImeEdits {
    data class Deletion(val before: Int, val start: Int, val end: Int, val after: Int)

    private fun splitsPair(text: CharSequence, i: Int): Boolean =
        i in 1 until text.length && text[i - 1].isHighSurrogate() && text[i].isLowSurrogate()

    fun deletion(
        text: CharSequence, anchor: Int, focus: Int, before: Int, after: Int, codePoints: Boolean,
    ): Deletion? {
        val start = minOf(anchor, focus)
        val end = maxOf(anchor, focus)
        if (start < 0 || end > text.length || splitsPair(text, start) || splitsPair(text, end)) return null
        // deleteSurroundingText counts UTF-16 units. Its InCodePoints counterpart counts
        // Unicode code points. Keep surrogate pairs intact even with a one-unit request.
        val left = if (codePoints) {
            val count = minOf(before, Character.codePointCount(text, 0, start))
            Character.offsetByCodePoints(text, start, -count)
        } else (start - before).coerceAtLeast(0)
        val right = if (codePoints) {
            val count = minOf(after, Character.codePointCount(text, end, text.length))
            Character.offsetByCodePoints(text, end, count)
        } else (end + after).coerceAtMost(text.length)
        return Deletion(
            if (splitsPair(text, left)) left - 1 else left, start, end,
            if (splitsPair(text, right)) right + 1 else right,
        )
    }

    fun replacement(text: CharSequence, start: Int, end: Int, value: CharSequence): String? {
        val first = minOf(start, end)
        val last = maxOf(start, end)
        if (first < 0 || last > text.length || splitsPair(text, first) || splitsPair(text, last)) return null
        return text.toString().replaceRange(first, last, value)
    }
}
