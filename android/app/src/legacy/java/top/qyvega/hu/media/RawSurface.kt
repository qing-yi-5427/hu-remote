package top.qyvega.hu.media

import android.graphics.PixelFormat
import android.opengl.EGL14 as EGL
import android.opengl.EGLConfig
import android.opengl.EGLExt
import android.opengl.GLES30 as GL
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.Process
import android.view.Gravity
import android.view.Surface
import android.view.SurfaceControl
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.widget.FrameLayout
import java.io.Closeable
import java.nio.ByteBuffer
import java.util.concurrent.ArrayBlockingQueue

/** A fixed, unclipped desktop beneath the WebView. JS owns reveal, input and the cursor. */
internal class RawSurface(
    private val layers: FrameLayout,
    private val width: Int,
    private val height: Int,
    leftPx: Int, topPx: Int, displayWidthPx: Int, displayHeightPx: Int,
    web: View? = null,
    private val respond: (String) -> Unit
) : SurfaceHolder.Callback, Closeable {
    private class Patch(val token: Int, val x: Int, val y: Int, val w: Int, val h: Int, val data: ByteArray)

    private val main = Handler(Looper.getMainLooper())
    private val patches = ArrayBlockingQueue<Patch>(3)
    private val stop = Patch(0, 0, 0, 0, 0, ByteArray(0))
    private val parentWidth = layers.width
    private val parentHeight = layers.height
    private val resized = View.OnLayoutChangeListener { v, _, _, _, _, _, _, _, _ ->
        if (v.width != parentWidth || v.height != parentHeight) fail(transient = true)
    }
    private val view: SurfaceView?
    private var child: SurfaceControl? = null
    private var outstanding = 0
    private var previous = 0
    @Volatile private var closed = false

    init {
        if (Build.VERSION.SDK_INT < 34) throw UnsupportedOperationException()
        require(width in 1..8192 && height in 1..8192 && width.toLong() * height <= 2_097_000L)
        require(displayWidthPx > 0 && displayHeightPx > 0)
        require(leftPx in 0..(View.MEASURED_SIZE_MASK - displayWidthPx) &&
                topPx in 0..(View.MEASURED_SIZE_MASK - displayHeightPx))
        val fits = layers.isAttachedToWindow && layers.isShown && layers.childCount == 0 &&
            leftPx + displayWidthPx <= parentWidth && topPx + displayHeightPx <= parentHeight
        require(web != null || fits)
        val aligned = web == null || (web.isShown && web.parent === layers.parent &&
            web.width == parentWidth && web.height == parentHeight && web.x == layers.x && web.y == layers.y &&
            web.scaleX == 1f && web.scaleY == 1f && web.scrollX == 0 && web.scrollY == 0)
        // Layout and the WebView may settle on different UI turns. Reserve
        // this channel until its immediately following seed is validated.
        view = if (fits && aligned) SurfaceView(layers.context) else null
        if (view != null) {
            view.isFocusable = false
            view.isClickable = false
            view.importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
            view.setSurfaceLifecycle(SurfaceView.SURFACE_LIFECYCLE_FOLLOWS_ATTACHMENT)
            view.holder.setFixedSize(width, height)
            view.holder.addCallback(this)
            layers.addOnLayoutChangeListener(resized)
            try {
                // The viewer supplies physical edges. Provide both margins so
                // START positions the same desktop even when layout is RTL.
                val params = FrameLayout.LayoutParams(displayWidthPx, displayHeightPx, Gravity.TOP or Gravity.START)
                params.setMargins(leftPx, topPx, parentWidth - leftPx - displayWidthPx, 0)
                layers.addView(view, 0, params)
            } catch (e: RuntimeException) {
                close()
                throw e
            }
        }
    }

    override fun surfaceCreated(holder: SurfaceHolder) {
        if (closed) return
        try {
            // The holder's Surface must not be touched after surfaceDestroyed.
            // Give EGL a separate producer. Its child inherits the SurfaceView
            // transform and crop, and can be detached without waiting for EGL.
            val parent = checkNotNull(view?.surfaceControl)
            check(child == null && parent.isValid)
            val layer = SurfaceControl.Builder().setName("HuRaw").setParent(parent)
                .setBufferSize(width, height).setFormat(PixelFormat.RGBA_8888).setOpaque(true).build()
            child = layer
            SurfaceControl.Transaction().use { it.setLayer(layer, 1).setVisibility(layer, true).apply() }
            val window = Surface(layer)
            try {
                Thread({ render(window) }, "Hu RAW").start()
            } catch (e: RuntimeException) {
                window.release()
                throw e
            }
        } catch (_: RuntimeException) {
            fail()
        }
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
        if (width != this.width || height != this.height) fail(transient = true)
    }

    override fun surfaceDestroyed(holder: SurfaceHolder) = fail(transient = true)

    /** The UI thread hands over one complete binary WebMessage, including its 28-byte header. */
    fun submit(token: Int, x: Int, y: Int, w: Int, h: Int, data: ByteArray) {
        if (closed) return
        // Include the in-flight draw and pending UI acknowledgements in the limit.
        if (outstanding >= 3 || previous == Int.MAX_VALUE || token != previous + 1 ||
            w !in 1..width || h !in 1..height || x !in 0..(width - w) || y !in 0..(height - h) ||
            data.size != 28 + w * h * 4 || (previous == 0 && (w != width || h != height))) return fail()
        if (view == null) return fail(transient = true)
        previous = token
        outstanding++
        if (!patches.offer(Patch(token, x, y, w, h, data))) fail()
    }

    private fun render(window: Surface) {
        var display = EGL.EGL_NO_DISPLAY
        var context = EGL.EGL_NO_CONTEXT
        var surface = EGL.EGL_NO_SURFACE
        try {
            if (closed) return
            Process.setThreadPriority(Process.THREAD_PRIORITY_DISPLAY)
            runCatching { window.setFrameRate(60f, Surface.FRAME_RATE_COMPATIBILITY_DEFAULT) }
            display = EGL.eglGetDisplay(EGL.EGL_DEFAULT_DISPLAY)
            check(display != EGL.EGL_NO_DISPLAY && EGL.eglInitialize(display, null, 0, null, 0))
            val attrs = intArrayOf(
                EGL.EGL_SURFACE_TYPE, EGL.EGL_WINDOW_BIT,
                EGL.EGL_RENDERABLE_TYPE, EGLExt.EGL_OPENGL_ES3_BIT_KHR,
                EGL.EGL_RED_SIZE, 8, EGL.EGL_GREEN_SIZE, 8, EGL.EGL_BLUE_SIZE, 8, EGL.EGL_ALPHA_SIZE, 8,
                EGL.EGL_NONE
            )
            val configs = arrayOfNulls<EGLConfig>(1)
            check(EGL.eglChooseConfig(display, attrs, 0, configs, 0, 1, IntArray(1), 0))
            val config = checkNotNull(configs[0])
            context = EGL.eglCreateContext(display, config, EGL.EGL_NO_CONTEXT,
                intArrayOf(EGL.EGL_CONTEXT_CLIENT_VERSION, 3, EGL.EGL_NONE), 0)
            check(context != EGL.EGL_NO_CONTEXT)
            if (closed) return
            surface = EGL.eglCreateWindowSurface(display, config, window, intArrayOf(EGL.EGL_NONE), 0)
            check(surface != EGL.EGL_NO_SURFACE && EGL.eglMakeCurrent(display, surface, surface, context))
            allocateTexture()
            while (!closed) {
                val patch = patches.take()
                if (patch === stop || closed) break
                val token = patch.token
                GL.glTexSubImage2D(GL.GL_TEXTURE_2D, 0, patch.x, patch.y, patch.w, patch.h, GL.GL_RGBA,
                    GL.GL_UNSIGNED_BYTE, ByteBuffer.wrap(patch.data, 28, patch.data.size - 28))
                // Top-down RGBA. Redraw the persistent texture exactly once per
                // update, independent of the age of the next window buffer.
                GL.glBlitFramebuffer(0, 0, width, height, 0, height, width, 0,
                    GL.GL_COLOR_BUFFER_BIT, GL.GL_NEAREST)
                check(GL.glGetError() == GL.GL_NO_ERROR)
                if (closed) break
                check(EGL.eglSwapBuffers(display, surface))
                main.post {
                    if (!closed) {
                        outstanding--
                        respond("14 $token")
                    }
                }
            }
        } catch (_: Exception) {
            main.post { fail() }
        } finally {
            // Destroying the private context also releases its texture and FBO.
            if (display != EGL.EGL_NO_DISPLAY) {
                runCatching { EGL.eglMakeCurrent(display, EGL.EGL_NO_SURFACE, EGL.EGL_NO_SURFACE, EGL.EGL_NO_CONTEXT) }
                if (surface != EGL.EGL_NO_SURFACE) runCatching { EGL.eglDestroySurface(display, surface) }
                if (context != EGL.EGL_NO_CONTEXT) runCatching { EGL.eglDestroyContext(display, context) }
                runCatching { EGL.eglTerminate(display) }
            }
            runCatching { EGL.eglReleaseThread() }
            window.release()
        }
    }

    private fun allocateTexture() {
        val id = IntArray(1)
        GL.glGetIntegerv(GL.GL_MAX_TEXTURE_SIZE, id, 0)
        check(width <= id[0] && height <= id[0])
        GL.glGenTextures(1, id, 0)
        val texture = id[0]
        GL.glBindTexture(GL.GL_TEXTURE_2D, texture)
        GL.glTexStorage2D(GL.GL_TEXTURE_2D, 1, GL.GL_RGBA8, width, height)
        GL.glGenFramebuffers(1, id, 0)
        GL.glBindFramebuffer(GL.GL_READ_FRAMEBUFFER, id[0])
        GL.glFramebufferTexture2D(GL.GL_READ_FRAMEBUFFER, GL.GL_COLOR_ATTACHMENT0, GL.GL_TEXTURE_2D, texture, 0)
        check(GL.glCheckFramebufferStatus(GL.GL_READ_FRAMEBUFFER) == GL.GL_FRAMEBUFFER_COMPLETE)
        check(GL.glGetError() == GL.GL_NO_ERROR)
    }

    private fun fail(transient: Boolean = false) {
        if (closed) return
        close()
        // The native layout callback can precede the WebView resize event.
        // Either order must allow a fresh seed once the viewport stabilizes.
        respond(if (transient) "5 2" else "5 1")
    }

    override fun close() {
        if (closed) return
        closed = true
        patches.clear()
        patches.offer(stop)
        val attached = view ?: return
        layers.removeOnLayoutChangeListener(resized)
        attached.holder.removeCallback(this)
        child?.let { layer ->
            runCatching { SurfaceControl.Transaction().use { it.reparent(layer, null).apply() } }
            layer.release()
        }
        child = null
        // Surface and layout callbacks may run in a view traversal.
        main.post { if (attached.parent === layers) layers.removeView(attached) }
    }
}
