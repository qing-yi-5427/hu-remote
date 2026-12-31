package top.qyvega.hu.media

import android.graphics.SurfaceTexture
import android.opengl.EGL14 as EGL
import android.opengl.EGLConfig
import android.opengl.GLES11Ext.GL_TEXTURE_EXTERNAL_OES
import android.opengl.GLES20 as GL
import android.os.Handler
import android.os.Looper
import android.view.Surface
import java.io.Closeable
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.atomic.AtomicBoolean

/** One offscreen consumer for both direct MediaCodec output and the production
 * stripe compositor. The instrumentation worker owns this GL context. No
 * Activity, VirtualDisplay, image capture permission or system display. */
internal class ProbeTexture : Closeable {
    private var display = EGL.EGL_NO_DISPLAY
    private var buffer = EGL.EGL_NO_SURFACE
    private var context = EGL.EGL_NO_CONTEXT
    private var texture: SurfaceTexture? = null
    private val pending = AtomicBoolean()
    private var stamp: Long? = null
    var latched = 0
        private set

    fun open(width: Int, height: Int): Surface {
        display = EGL.eglGetDisplay(EGL.EGL_DEFAULT_DISPLAY)
        check(display != EGL.EGL_NO_DISPLAY && EGL.eglInitialize(display, null, 0, null, 0))
        val config = arrayOfNulls<EGLConfig>(1)
        val spec = intArrayOf(
            EGL.EGL_SURFACE_TYPE, EGL.EGL_PBUFFER_BIT,
            EGL.EGL_RENDERABLE_TYPE, EGL.EGL_OPENGL_ES2_BIT,
            EGL.EGL_RED_SIZE, 8, EGL.EGL_GREEN_SIZE, 8, EGL.EGL_BLUE_SIZE, 8,
            EGL.EGL_NONE,
        )
        check(EGL.eglChooseConfig(display, spec, 0, config, 0, 1, IntArray(1), 0))
        val chosen = checkNotNull(config[0])
        context = EGL.eglCreateContext(display, chosen, EGL.EGL_NO_CONTEXT,
            intArrayOf(EGL.EGL_CONTEXT_CLIENT_VERSION, 2, EGL.EGL_NONE), 0)
        check(context != EGL.EGL_NO_CONTEXT)
        buffer = EGL.eglCreatePbufferSurface(display, chosen,
            intArrayOf(EGL.EGL_WIDTH, 1, EGL.EGL_HEIGHT, 4, EGL.EGL_NONE), 0)
        check(buffer != EGL.EGL_NO_SURFACE && EGL.eglMakeCurrent(display, buffer, buffer, context))
        val id = IntArray(1)
        GL.glGenTextures(1, id, 0)
        GL.glBindTexture(GL_TEXTURE_EXTERNAL_OES, id[0])
        GL.glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL.GL_TEXTURE_MIN_FILTER, GL.GL_NEAREST)
        GL.glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL.GL_TEXTURE_MAG_FILTER, GL.GL_NEAREST)
        GL.glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL.GL_TEXTURE_WRAP_S, GL.GL_CLAMP_TO_EDGE)
        GL.glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL.GL_TEXTURE_WRAP_T, GL.GL_CLAMP_TO_EDGE)
        val input = SurfaceTexture(id[0])
        texture = input
        input.setDefaultBufferSize(width, height)
        input.setOnFrameAvailableListener({ pending.set(true) }, Handler(Looper.getMainLooper()))
        return Surface(input) // VideoDecoder owns this wrapper
    }

    fun consume() {
        if (!pending.getAndSet(false)) return
        val current = checkNotNull(texture)
        current.updateTexImage()
        val next = current.timestamp
        if (stamp != next) {
            stamp = next
            latched++
        }
    }

    /** Read just one pixel per band, after the timed sample, from the colored
     * left edge in media-fixtures.py. A complete frame has every bit set. */
    fun markerMask(
        width: Int, stripes: Int, verify444: Boolean, verifyP3: Boolean,
        patch: ((row: Int, rgb: Int) -> Unit)? = null,
    ): Int {
        val program = GL.glCreateProgram()
        val ok = IntArray(1)
        fun compile(type: Int, source: String) {
            val shader = GL.glCreateShader(type)
            GL.glShaderSource(shader, source)
            GL.glCompileShader(shader)
            GL.glGetShaderiv(shader, GL.GL_COMPILE_STATUS, ok, 0)
            check(ok[0] != 0)
            GL.glAttachShader(program, shader)
            GL.glDeleteShader(shader)
        }
        compile(GL.GL_VERTEX_SHADER, """
            attribute vec2 pos;
            void main() { gl_Position = vec4(pos, 0.0, 1.0); }
        """)
        compile(GL.GL_FRAGMENT_SHADER, """
            #extension GL_OES_EGL_image_external : require
            precision highp float;
            uniform mat4 transform;
            uniform samplerExternalOES image;
            uniform vec2 sampleStep;
            void main() {
                vec2 p = vec2(sampleStep.x, 1.0 - gl_FragCoord.y * sampleStep.y);
                gl_FragColor = texture2D(image, (transform * vec4(p, 0.0, 1.0)).xy);
            }
        """)
        GL.glBindAttribLocation(program, 0, "pos")
        GL.glLinkProgram(program)
        GL.glGetProgramiv(program, GL.GL_LINK_STATUS, ok, 0)
        check(ok[0] != 0)
        GL.glUseProgram(program)
        val matrix = FloatArray(16)
        checkNotNull(texture).getTransformMatrix(matrix)
        GL.glUniformMatrix4fv(GL.glGetUniformLocation(program,"transform"), 1, false, matrix, 0)
        GL.glUniform2f(GL.glGetUniformLocation(program,"sampleStep"), 36f / width, 1f / stripes)
        val vertices = ByteBuffer.allocateDirect(32).order(ByteOrder.nativeOrder()).asFloatBuffer()
        vertices.put(floatArrayOf(-1f,-1f,1f,-1f,-1f,1f,1f,1f))
        vertices.position(0)
        GL.glEnableVertexAttribArray(0)
        GL.glVertexAttribPointer(0, 2, GL.GL_FLOAT, false, 0, vertices)
        GL.glViewport(0, 0, 1, stripes)
        GL.glDrawArrays(GL.GL_TRIANGLE_STRIP, 0, 4)
        val pixels = ByteBuffer.allocateDirect(16)
        GL.glReadPixels(0, 0, 1, stripes, GL.GL_RGBA, GL.GL_UNSIGNED_BYTE, pixels)
        check(GL.glGetError() == GL.GL_NO_ERROR)
        var mask = 0
        repeat(stripes) { i ->
            fun ch(n: Int) = pixels.get(i*4+n).toInt() and 255
            val (r,g,b) = Triple(ch(0),ch(1),ch(2))
            val matches = when (i) {
                0 -> r > 150 && g < 95 && b < 95
                1 -> r > 145 && g > 145 && b < 100
                2 -> r < 95 && g > 60 && b < 95
                3 -> r < 95 && g < 120 && b > 140
                else -> false
            }
            if (matches) mask = mask or (1 shl i)
        }
        if (verify444) {
            for (x in 102..103) {
                GL.glUniform2f(GL.glGetUniformLocation(program,"sampleStep"), (x + .5f) / width, 1f / stripes)
                GL.glDrawArrays(GL.GL_TRIANGLE_STRIP, 0, 4)
                GL.glReadPixels(0, 0, 1, stripes, GL.GL_RGBA, GL.GL_UNSIGNED_BYTE, pixels)
                check(GL.glGetError() == GL.GL_NO_ERROR)
                repeat(stripes) { row ->
                    val r = pixels.get(4*row).toInt() and 255
                    val b = pixels.get(4*row+2).toInt() and 255
                    check(if (x == 102) r > 150 && b < 95 else b > 140 && r < 95)
                }
            }
        }
        if (verifyP3 || patch != null) {
            // TV-range BT.709 YUV (140,125,100) decodes to Display P3
            // (94,160,138). Linearize, transform and re-encode to SDR sRGB.
            val srgb = intArrayOf(69, 162, 137)
            GL.glUniform2f(GL.glGetUniformLocation(program,"sampleStep"), .5f, 1f / stripes)
            GL.glDrawArrays(GL.GL_TRIANGLE_STRIP, 0, 4)
            GL.glReadPixels(0, 0, 1, stripes, GL.GL_RGBA, GL.GL_UNSIGNED_BYTE, pixels)
            check(GL.glGetError() == GL.GL_NO_ERROR)
            repeat(stripes) { row ->
                var rgb = 0
                for (c in srgb.indices) {
                    val actual = pixels.get(4 * row + c).toInt() and 255
                    if (verifyP3) check(kotlin.math.abs(actual - srgb[c]) <= 3)
                    rgb = (rgb shl 8) or actual
                }
                patch?.invoke(row, rgb)
            }
        }
        GL.glDeleteProgram(program)
        return mask
    }

    override fun close() {
        texture?.setOnFrameAvailableListener(null)
        texture?.release()
        if (display == EGL.EGL_NO_DISPLAY) return
        EGL.eglMakeCurrent(display, EGL.EGL_NO_SURFACE, EGL.EGL_NO_SURFACE, EGL.EGL_NO_CONTEXT)
        if (buffer != EGL.EGL_NO_SURFACE) EGL.eglDestroySurface(display, buffer)
        if (context != EGL.EGL_NO_CONTEXT) EGL.eglDestroyContext(display, context)
        EGL.eglReleaseThread()
        EGL.eglTerminate(display)
    }
}
