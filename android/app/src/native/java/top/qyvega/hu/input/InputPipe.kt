package top.qyvega.hu.input

import kotlin.math.abs
import kotlin.math.hypot

/** Every callback is scoped to one session. This path never serializes input. */
internal interface InputTarget {
    fun keys(edges: IntArray): Boolean
    fun pointer(x: Int, y: Int, buttons: Int)
    fun scroll(x: Int, y: Int, dx: Float, dy: Float)
    fun magnify(x: Int, y: Int, phase: Int, ratio: Double)
    fun copy(id: Long, accepted: Boolean)
    fun beforePaste(resume: (Boolean) -> Unit)
    fun checkKeyboard()
    fun cancelKeyboardCheck()
    fun cursorMoved()
}

internal class InputPipe(
    private val testing: () -> Boolean,
    private val now: () -> Long = { System.nanoTime() / 1_000_000L },
) {
    val geometry = DesktopGeometry()
    var target: InputTarget? = null
    var onCopy: () -> Long = { 0L }
    private var started = false
    private val active get() = started && !testing()
    private var buttons = 0
    // Hardware edges can arrive while a paste is waiting for acknowledgement.
    // Track physical state separately from events that reached the wire.
    private var physicalButtons = 0
    val dragging get() = physicalButtons != 0 || buttons != 0
    private var awaitingRaster = false
    private var skipHeldClick = false
    private var rasterEpoch = 0L
    private var start = -1L
    private var pressX = 0f
    private var pressY = 0f
    private var zooming = false
    private var anchorX = 0
    private var anchorY = 0
    private val held = linkedSetOf<Int>()
    private val physical = mutableSetOf<Int>()
    private var pending: Deferred? = null

    // A confirmed login must neither overtake a paste nor form a shortcut.
    val canTypeConfirmed get() = active && target != null && pending == null &&
        held.isEmpty() && physical.isEmpty() && !dragging && !zooming && !awaitingRaster

    private fun interface Action { fun send() }
    private class Deferred {
        var queued = 0
        var pointer = false
        val actions = mutableListOf<Action>()
        val copies = mutableListOf<Long>()
    }

    private fun Set<Int>.modifier(left: Int) = contains(left) || contains(left + 1)
    private fun Set<Int>.command() = modifier(MacKeys.COMMAND) && !modifier(MacKeys.CONTROL) &&
        !modifier(MacKeys.OPTION)

    fun begin() { started = !testing() }
    fun inset(fraction: Float) = geometry.inset(fraction)

    private fun defer(queue: Deferred, count: Int, copy: Long = 0, action: Action) {
        if (copy != 0L) queue.copies.add(copy)
        if (queue.queued + count > 4096) return release()
        queue.queued += count
        queue.actions.add(action)
    }

    fun keys(keys: List<Int>) {
        if (!active || target == null || keys.isEmpty() || keys.size > 1024 ||
            keys.any { abs(it) !in 1..0x0110ffff }) return
        var copy = 0L
        for (key in keys) {
            if (key < 0) physical.remove(-key)
            else if (physical.add(key) && copy == 0L && (key == 99 || key == 120) &&
                physical.command() && !physical.modifier(MacKeys.SHIFT)) copy = onCopy()
        }
        send(keys.toIntArray(), copy)
    }

    private fun send(edges: IntArray, issued: Long) {
        val out = target ?: return
        if (!active) {
            if (issued > 0) out.copy(issued, false)
            return
        }
        pending?.let { return defer(it, edges.size, issued) { send(edges, issued) } }
        var copy = issued
        var count = 0
        // Compact the batch in place. Coalesce the whole chord into one JNI call.
        for (i in edges.indices) {
            val key = edges[i]
            val command = held.command()
            if (copy > 0 && (key == 99 || key == 120)) {
                val matches = command && !held.modifier(MacKeys.SHIFT) && key !in held
                out.copy(copy, matches)
                copy = 0
                if (!matches) continue
            }
            if (key == 118 && command) {
                if (count > 0 && !out.keys(edges.copyOf(count))) {
                    if (copy > 0) out.copy(copy, false)
                    return release()
                }
                val queue = Deferred()
                pending = queue
                if (i < edges.lastIndex) {
                    val rest = edges.copyOfRange(i + 1, edges.size)
                    val later = copy
                    defer(queue, rest.size, later) { send(rest, later) }
                } else if (copy > 0) out.copy(copy, false)
                out.beforePaste { ok ->
                    if (pending !== queue) return@beforePaste
                    if (!active || target !== out) {
                        pending = null
                        queue.copies.forEach { out.copy(it, false) }
                        return@beforePaste
                    }
                    if (ok) {
                        held.add(key)
                        // Keep the queue attached until the key is accepted.
                        // release() must also cancel any later copy tickets.
                        if (!out.keys(intArrayOf(key))) return@beforePaste release()
                    }
                    pending = null
                    for (action in queue.actions) action.send()
                }
                return
            }
            if (key < 0 && !held.remove(-key)) continue
            if (key > 0) held.add(key)
            edges[count++] = key
        }
        if (copy > 0) out.copy(copy, false)
        if (count > 0 && !out.keys(if (count == edges.size) edges else edges.copyOf(count))) release()
    }

    /** A confirmed HP session still accepts keys, including a held modifier,
     * while the replacement raster is pending. Discard only queued coordinates. */
    fun resizing(pendingRaster: Boolean) {
        if (awaitingRaster == pendingRaster) return
        awaitingRaster = pendingRaster
        if (!pendingRaster) return
        rasterEpoch++
        pending?.pointer = false
        skipHeldClick = physicalButtons != 0
        finishMagnify(MagnifyPhase.CANCEL)
        target?.cancelKeyboardCheck()
        if (buttons != 0) target?.pointer(geometry.remoteX, geometry.remoteY, 0)
        buttons = 0
        start = -1L
    }

    private fun point(action: Action, motion: Boolean = false) {
        if (!active || !geometry.valid || awaitingRaster || skipHeldClick) return
        if (!motion) finishMagnify(MagnifyPhase.CANCEL)
        val waiting = pending
        if (waiting != null && (!motion || buttons != 0 || waiting.pointer)) {
            waiting.pointer = true
            val epoch = rasterEpoch
            defer(waiting, 1) { if (epoch == rasterEpoch) point(action, motion) }
        } else action.send()
    }

    fun move(x: Float, y: Float, relative: Boolean) {
        if (!x.isFinite() || !y.isFinite()) return
        point({
            geometry.move(x, y, relative)
            target?.pointer(geometry.remoteX, geometry.remoteY, buttons)
            target?.cursorMoved()
        }, true)
    }

    fun button(mask: Int) {
        if (!active || mask !in 0..7) return
        physicalButtons = mask
        // A paste can delay the press. Cancel the live IME check now and
        // any check queued by an earlier click when the press is replayed.
        if (mask != 0 && pending != null) target?.cancelKeyboardCheck()
        if (awaitingRaster || skipHeldClick) {
            skipHeldClick = mask != 0
            return
        }
        point({
            if (mask == buttons || mask != 0 && buttons == 0 && !geometry.inside) return@point
            if (mask != 0) target?.cancelKeyboardCheck()
            val previous = buttons
            buttons = mask
            target?.pointer(geometry.remoteX, geometry.remoteY, mask)
            if (mask == 1) {
                start = now()
                pressX = geometry.localX
                pressY = geometry.localY
            } else if (mask == 0 && previous == 1 && start >= 0 &&
                now() - start < 450 && hypot(pressX - geometry.localX, pressY - geometry.localY) < 8f) {
                target?.checkKeyboard()
            }
        })
    }

    fun wheel(dx: Float, dy: Float) = point({
        if (geometry.inside && dx.isFinite() && dy.isFinite()) {
            target?.scroll(geometry.remoteX, geometry.remoteY, dx, dy)
        }
    })

    fun pinch(x: Float, y: Float, nextX: Float, nextY: Float, ratio: Float) =
        point({ geometry.pinch(x, y, nextX, nextY, ratio) })

    fun zoomAtPointer(ratio: Float) = point({ geometry.atPointer(ratio) })

    private fun finishMagnify(phase: MagnifyPhase) {
        if (!zooming) return
        zooming = false
        target?.magnify(anchorX, anchorY, phase.code, 1.0)
    }

    fun magnify(phase: MagnifyPhase, factor: Float) {
        if (!active || !factor.isFinite() || factor <= 0f) return
        if (phase == MagnifyPhase.END || phase == MagnifyPhase.CANCEL) return finishMagnify(phase)
        if (awaitingRaster || skipHeldClick || pending != null || !geometry.inside || !geometry.valid || buttons != 0)
            return finishMagnify(MagnifyPhase.CANCEL)
        if (phase == MagnifyPhase.BEGIN) {
            finishMagnify(MagnifyPhase.CANCEL)
            zooming = true
            anchorX = geometry.remoteX
            anchorY = geometry.remoteY
        }
        if (zooming) target?.magnify(anchorX, anchorY, phase.code, factor.toDouble())
    }

    fun resized() = finishMagnify(MagnifyPhase.CANCEL)

    fun release(deactivate: Boolean = false) {
        if (deactivate) started = false
        // resetDevices also calls release on hot-unplug and preference changes
        // without a later begin. The hosting view still gates focus and input.
        pending?.copies?.forEach { target?.copy(it, false) }
        pending = null
        physical.clear()
        physicalButtons = 0
        skipHeldClick = false
        finishMagnify(MagnifyPhase.CANCEL)
        target?.cancelKeyboardCheck()
        if (buttons != 0) target?.pointer(geometry.remoteX, geometry.remoteY, 0)
        buttons = 0
        start = -1L
        if (held.isNotEmpty()) target?.keys(held.toList().asReversed().map { -it }.toIntArray())
        held.clear()
    }
}
