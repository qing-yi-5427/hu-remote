package top.qyvega.hu.media

import android.app.ActivityManager
import android.content.Context
import android.opengl.GLES20.*
import android.opengl.GLSurfaceView
import android.os.Build
import android.view.Surface
import android.view.SurfaceHolder
import android.widget.FrameLayout
import top.qyvega.hu.SessionNative
import top.qyvega.hu.input.DesktopBounds
import java.nio.ByteBuffer
import java.nio.ByteOrder
import javax.microedition.khronos.egl.EGLConfig
import javax.microedition.khronos.opengles.GL10

/** One GL context per connection. Use full precision physical coordinates for
 * the raster, including portrait, letterboxing and displays wider than a texture. */
internal class DesktopSurface(
    context: Context,
    private val handle: Long,
    private val epoch: Int,
    private val uploaded: (Int, Int) -> Unit,
    private val failed: () -> Unit,
    direct: Boolean,
) : FrameLayout(context), GLSurfaceView.Renderer {
    /** Optional debug timing hook, called only for newly uploaded screen damage. */
    @Volatile internal var measure: ((Long, Long, Long) -> Unit)? = null
    private val es3 = context.getSystemService(ActivityManager::class.java)
        .deviceConfigurationInfo.reqGlEsVersion >= 0x30000
    private val textures = IntArray(64)
    private var limit = 0
    private var stride = false
    private var size = 0L
    private var position = -1
    private var transform = -1
    private var viewWidth = 0
    private var viewHeight = 0
    private val corners = ByteBuffer.allocateDirect(32).order(ByteOrder.nativeOrder()).asFloatBuffer()
        .apply { put(floatArrayOf(0f,0f, 1f,0f, 0f,1f, 1f,1f)); position(0) }
    @Volatile private var placement: DesktopBounds? = null
    @Volatile private var stopped = false
    @Volatile private var visible = true

    // Preserve the existing per-device switch. Direct owns an independent
    // SurfaceView plane, while TextureView composites through the app window.
    // Both share every line of the native damage uploader and shader.
    val layer = if (direct) GLSurfaceView(context).apply {
        setEGLContextClientVersion(if (es3) 3 else 2)
        setEGLConfigChooser(8,8,8,0,0,0)
        preserveEGLContextOnPause = true
        setRenderer(this@DesktopSurface)
        renderMode = GLSurfaceView.RENDERMODE_WHEN_DIRTY
        holder.addCallback(object : SurfaceHolder.Callback {
            override fun surfaceCreated(holder: SurfaceHolder) = Unit
            override fun surfaceDestroyed(holder: SurfaceHolder) = Unit
            override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
                // Android can assign an app a 60 Hz cadence on a faster
                // display. Vote only for the current, already active mode.
                val rate = display?.mode?.refreshRate ?: return
                if (rate > 60.6f) runCatching {
                    holder.surface.setFrameRate(rate, Surface.FRAME_RATE_COMPATIBILITY_DEFAULT)
                }
            }
        })
    } else null
    val texture = if (direct) null else DesktopTexture(context, this, es3, failed)

    init {
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
        if (Build.VERSION.SDK_INT >= 35) requestedFrameRate = REQUESTED_FRAME_RATE_CATEGORY_HIGH
        addView(layer ?: checkNotNull(texture), LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT)
    }

    fun visibility(value: Boolean) {
        if (visible == value) return
        visible = value
        // Rust coalesces damage until we consume it. The Mac may already
        // be idle when we return, so don't wait for another FrameReady.
        if (value) requestRender()
    }

    fun requestRender() {
        if (stopped || !visible) return
        layer?.requestRender() ?: texture?.requestRender()
    }

    fun place(bounds: DesktopBounds) {
        placement = bounds
        requestRender()
    }

    fun stop() {
        stopped = true
        texture?.stop()
    }

    private fun shader(kind: Int, code: String): Int {
        val shader = glCreateShader(kind)
        glShaderSource(shader, code)
        glCompileShader(shader)
        val status = IntArray(1)
        glGetShaderiv(shader, GL_COMPILE_STATUS, status, 0)
        check(status[0] == GL_TRUE)
        return shader
    }

    private inline fun guarded(block: () -> Unit) {
        if (stopped) return
        try { block() } catch (_: Exception) {
            stopped = true
            post { failed() }
        }
    }

    override fun onSurfaceCreated(gl: GL10?, config: EGLConfig?) = guarded {
        val vs = shader(GL_VERTEX_SHADER, """
            attribute vec2 point;
            uniform vec4 bounds;
            varying highp vec2 uv;
            void main() {
                uv = point;
                vec2 p = bounds.xy + point * bounds.zw;
                gl_Position = vec4(p.x * 2. - 1., 1. - p.y * 2., 0., 1.);
            }
        """)
        val fs = shader(GL_FRAGMENT_SHADER, """
            precision mediump float;
            uniform sampler2D desktop;
            varying highp vec2 uv;
            void main() {
                gl_FragColor = vec4(texture2D(desktop, uv).bgr, 1.);
            }
        """)
        val program = glCreateProgram()
        glAttachShader(program, vs)
        glAttachShader(program, fs)
        glLinkProgram(program)
        glDeleteShader(vs)
        glDeleteShader(fs)
        val status = IntArray(1)
        glGetProgramiv(program, GL_LINK_STATUS, status, 0)
        check(status[0] == GL_TRUE)
        glUseProgram(program)
        glUniform1i(glGetUniformLocation(program, "desktop"), 0)
        position = glGetAttribLocation(program, "point")
        transform = glGetUniformLocation(program, "bounds")
        glGetIntegerv(GL_MAX_TEXTURE_SIZE, status, 0)
        limit = minOf(16384, status[0])
        check(limit >= 2048)
        stride = es3 || glGetString(GL_EXTENSIONS).split(' ').contains("GL_EXT_unpack_subimage")
        glGenTextures(textures.size, textures, 0)
        glClearColor(0f, 0f, 0f, 1f)
        glEnableVertexAttribArray(position)
        glVertexAttribPointer(position, 2, GL_FLOAT, false, 0, corners)
        check(glGetError() == GL_NO_ERROR)
        if (size != 0L) SessionNative.refresh(handle, epoch)
        size = 0L
    }

    override fun onSurfaceChanged(gl: GL10?, width: Int, height: Int) {
        viewWidth = width
        viewHeight = height
        glViewport(0, 0, width, height)
    }

    override fun onDrawFrame(gl: GL10?) = guarded {
        val probe = measure
        val begin = if (probe != null) System.nanoTime() else 0L
        val next = SessionNative.upload(handle, epoch, textures, limit, stride, size)
        val ready = if (probe != null) System.nanoTime() else 0L
        check(next >= 0L)
        val resized = next > 0L && next != size
        if (next > 0) size = next
        glClear(GL_COLOR_BUFFER_BIT)
        if (size == 0L || viewWidth <= 0 || viewHeight <= 0) return@guarded
        val width = (size shr 16).toInt()
        val height = size.toInt() and 65535
        val bounds = placement?.takeIf { it.pixelsWide == width && it.pixelsHigh == height &&
            it.viewWidth == viewWidth && it.viewHeight == viewHeight }
        val fit = minOf(viewWidth.toFloat() / width, viewHeight.toFloat() / height)
        val left = bounds?.left ?: (viewWidth - width * fit) / 2
        val top = bounds?.top ?: (viewHeight - height * fit) / 2
        val scaleX = bounds?.let { it.width / width } ?: fit
        val scaleY = bounds?.let { it.height / height } ?: fit
        var index = 0
        for (y in 0 until height step limit) for (x in 0 until width step limit) {
            glBindTexture(GL_TEXTURE_2D, textures[index++])
            glUniform4f(transform, (left + x * scaleX) / viewWidth, (top + y * scaleY) / viewHeight,
                minOf(width - x, limit) * scaleX / viewWidth, minOf(height - y, limit) * scaleY / viewHeight)
            glDrawArrays(GL_TRIANGLE_STRIP, 0, 4)
        }
        check(glGetError() == GL_NO_ERROR)
        if (next > 0 && probe != null) probe(begin, ready, System.nanoTime())
        if (resized) post { if (!stopped) uploaded(width, height) }
    }
}
