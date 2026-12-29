package top.qyvega.hu.media

import android.content.Context
import android.graphics.SurfaceTexture
import android.opengl.EGL14 as EGL
import android.opengl.EGLConfig
import android.opengl.GLSurfaceView
import android.os.Handler
import android.os.HandlerThread
import android.os.Process
import android.util.Size
import android.view.TextureView
import java.util.concurrent.atomic.AtomicBoolean

/** Window-composited desktop, selected when the existing separate-plane
 * preference is off. Each EGL window belongs to one SurfaceTexture lifetime.
 * Surface destruction never races an in-flight glDraw or waits on the UI. */
internal class DesktopTexture(
    context: Context,
    private val renderer: GLSurfaceView.Renderer,
    private val es3: Boolean,
    private val fail: () -> Unit,
) : TextureView(context), TextureView.SurfaceTextureListener {
    private val thread = HandlerThread("Hu desktop", Process.THREAD_PRIORITY_DISPLAY).apply { start() }
    private val worker = Handler(thread.looper)
    @Volatile private var current: Window? = null
    @Volatile private var stopped = false

    init {
        isOpaque = true
        surfaceTextureListener = this
    }

    private inner class Window(val image: SurfaceTexture) {
        private var display = EGL.EGL_NO_DISPLAY
        private var context = EGL.EGL_NO_CONTEXT
        private var surface = EGL.EGL_NO_SURFACE
        private val pending = AtomicBoolean()
        private var failed = false
        private var redrawAfterSwap = false
        @Volatile private var size: Size? = null

        private inline fun guarded(block: () -> Unit) {
            if (failed || current !== this || stopped) return
            try {
                block()
            } catch (_: Exception) {
                failed = true
                post { if (!stopped && current === this) fail() }
            }
        }

        fun open(width: Int, height: Int) = guarded {
            val d = EGL.eglGetDisplay(EGL.EGL_DEFAULT_DISPLAY)
            check(d != EGL.EGL_NO_DISPLAY && EGL.eglInitialize(d, null, 0, null, 0))
            display = d
            val attrs = intArrayOf(
                EGL.EGL_SURFACE_TYPE, EGL.EGL_WINDOW_BIT,
                EGL.EGL_RENDERABLE_TYPE, if (es3) 0x40 else EGL.EGL_OPENGL_ES2_BIT,
                EGL.EGL_RED_SIZE, 8, EGL.EGL_GREEN_SIZE, 8, EGL.EGL_BLUE_SIZE, 8,
                EGL.EGL_ALPHA_SIZE, 8, EGL.EGL_NONE,
            )
            val configs = arrayOfNulls<EGLConfig>(1)
            check(EGL.eglChooseConfig(d, attrs, 0, configs, 0, 1, IntArray(1), 0))
            val config = checkNotNull(configs[0])
            context = EGL.eglCreateContext(d, config, EGL.EGL_NO_CONTEXT,
                intArrayOf(EGL.EGL_CONTEXT_CLIENT_VERSION, if (es3) 3 else 2, EGL.EGL_NONE), 0)
            check(context != EGL.EGL_NO_CONTEXT)
            surface = EGL.eglCreateWindowSurface(d, config, image, intArrayOf(EGL.EGL_NONE), 0)
            check(surface != EGL.EGL_NO_SURFACE && EGL.eglMakeCurrent(d, surface, surface, context))
            renderer.onSurfaceCreated(null, null)
            resize(width, height)
        }

        fun resize(width: Int, height: Int) = guarded {
            val next = Size(width, height)
            if (size == next) return@guarded
            renderer.onSurfaceChanged(null, width, height)
            // The first swap after a resize can still target the previous
            // buffer. Repaint even when the desktop is completely idle.
            redrawAfterSwap = size != null
            size = next
            queue()
        }

        fun queue() {
            if (size == null || !pending.compareAndSet(false, true)) return
            worker.post {
                pending.set(false)
                guarded {
                    renderer.onDrawFrame(null)
                    check(EGL.eglSwapBuffers(display, surface))
                    if (redrawAfterSwap) {
                        redrawAfterSwap = false
                        if (!stopped && current === this) queue()
                    }
                }
            }
        }

        fun dispose() {
            try {
                val d = display
                if (d == EGL.EGL_NO_DISPLAY) return
                EGL.eglMakeCurrent(d, EGL.EGL_NO_SURFACE, EGL.EGL_NO_SURFACE, EGL.EGL_NO_CONTEXT)
                if (surface != EGL.EGL_NO_SURFACE) EGL.eglDestroySurface(d, surface)
                if (context != EGL.EGL_NO_CONTEXT) EGL.eglDestroyContext(d, context)
                EGL.eglReleaseThread()
                EGL.eglTerminate(d)
            } finally {
                image.release()
            }
        }
    }

    fun requestRender() {
        if (!stopped) current?.queue()
    }

    fun stop() {
        stopped = true
        // When attached, the parent immediately removes this View. Keep the
        // worker alive until the framework hands back the SurfaceTexture.
        if (current == null) thread.quitSafely()
    }

    override fun onSurfaceTextureAvailable(surface: SurfaceTexture, width: Int, height: Int) {
        if (stopped) return
        val window = Window(surface)
        current = window
        // The first resize always schedules a full draw. Early frame signals
        // remain in the native mailbox while the EGL context is created.
        worker.post { window.open(width, height) }
    }

    override fun onSurfaceTextureSizeChanged(surface: SurfaceTexture, width: Int, height: Int) {
        val window = current ?: return
        if (window.image === surface) worker.post { window.resize(width, height) }
    }

    override fun onSurfaceTextureDestroyed(surface: SurfaceTexture): Boolean {
        val window = current ?: return true
        if (window.image !== surface) return true
        current = null
        val handled = worker.post { window.dispose() }
        if (stopped) thread.quitSafely()
        return !handled
    }

    override fun onSurfaceTextureUpdated(surface: SurfaceTexture) = Unit
}
