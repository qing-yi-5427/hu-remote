package top.qyvega.hu.media

import android.graphics.SurfaceTexture
import android.opengl.EGL14 as EGL
import android.opengl.EGLConfig
import android.opengl.GLES11Ext.GL_TEXTURE_EXTERNAL_OES
import android.opengl.GLES20 as GL
import android.os.Handler
import android.view.Surface
import java.io.Closeable
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.ArrayDeque
import kotlin.math.min

/**
 * ARD's four horizontal regions belong to one decoder reference chain.
 * Acquire exactly one SurfaceTexture image per codec output, then keep that
 * stripe in an on-GPU slot until the shared capture scheduler commits it or
 * supersedes it. Unchanged regions remain in their existing slots.
 */
internal class StripeCompositor(
    private val width: Int,
    private val height: Int,
    private val stripes: Int,
) : Closeable {
    private class Slot(val texture: Int, val channels: IntArray? = null) {
        var width = 0
        var height = 0
    }

    private val pending = HashMap<Int, Slot>()
    private val shown = arrayOfNulls<Slot>(stripes)
    private val free = ArrayDeque<Slot>()
    private val budget = (96 * 1024 * 1024 / (width * (height / stripes + 64) * 4)).coerceIn(stripes * 2 + 1, 16)
    val available get() = budget - pending.size - shown.count { it != null }
    val canStage: Boolean get() = available > 0

    private val vertices = ByteBuffer.allocateDirect(8 * 4).order(ByteOrder.nativeOrder()).asFloatBuffer().apply {
        put(floatArrayOf(-1f, -1f, 1f, -1f, -1f, 1f, 1f, 1f))
        position(0)
    }
    private val matrix = FloatArray(16)
    private var display = EGL.EGL_NO_DISPLAY
    private var context = EGL.EGL_NO_CONTEXT
    private var surface = EGL.EGL_NO_SURFACE
    private var current = false
    private var source: SurfaceTexture? = null
    private var framebuffer = 0
    // Texture names + row-length flag in, size and CICP tags out.
    // The usual path converts one YUV set to a cached RGBA texture per
    // stripe. The alternative keeps one YUV set per slot and converts at
    // presentation, avoiding the intermediate RGBA allocation and pass.
    private val sharedPlanes = IntArray(10)
    private var retainPlanes = false
    private var preparing: Slot? = null
    val planes: IntArray
        get() {
            if (!retainPlanes) return sharedPlanes
            check(canStage)
            val slot = preparing ?: (free.pollFirst() ?: createPlaneSlot()).also { preparing = it }
            return checkNotNull(slot.channels)
        }
    private var planar: PlanarColor? = null
    private var external = 0
    private var capture = 0
    private var compose = 0
    private var transform = 0
    private var crop = 0
    private var rowHeight = 0
    private var programInUse = 0
    private var swaps = 0
    var input: Surface? = null
        private set
    var wideOutput = false
        private set

    fun open(
        window: Surface, p3: Boolean, wide: Boolean, handler: Handler,
        usePlanes: Boolean = false, keepPlanes: Boolean = false, onFrame: () -> Unit,
    ) {
        require(!keepPlanes || usePlanes)
        retainPlanes = keepPlanes
        val candidate = EGL.eglGetDisplay(EGL.EGL_DEFAULT_DISPLAY)
        check(candidate != EGL.EGL_NO_DISPLAY && EGL.eglInitialize(candidate, null, 0, null, 0))
        display = candidate
        val attrs = intArrayOf(
            EGL.EGL_SURFACE_TYPE, EGL.EGL_WINDOW_BIT,
            EGL.EGL_RENDERABLE_TYPE, EGL.EGL_OPENGL_ES2_BIT,
            EGL.EGL_RED_SIZE, 8, EGL.EGL_GREEN_SIZE, 8, EGL.EGL_BLUE_SIZE, 8, EGL.EGL_ALPHA_SIZE, 8,
            EGL.EGL_NONE,
        )
        val configs = arrayOfNulls<EGLConfig>(1)
        check(EGL.eglChooseConfig(display, attrs, 0, configs, 0, 1, IntArray(1), 0))
        val config = checkNotNull(configs[0])
        context = EGL.eglCreateContext(display, config, EGL.EGL_NO_CONTEXT,
            intArrayOf(EGL.EGL_CONTEXT_CLIENT_VERSION, 2, EGL.EGL_NONE), 0)
        check(context != EGL.EGL_NO_CONTEXT)
        if (p3 && wide && EGL.eglQueryString(display, EGL.EGL_EXTENSIONS)
                .contains("EGL_EXT_gl_colorspace_display_p3_passthrough")) {
            // The sampler already returns transfer-encoded RGB. Pass through
            // P3 values only when the display and EGL producer both opt in.
            surface = EGL.eglCreateWindowSurface(display, config, window,
                intArrayOf(0x309D, 0x3490, EGL.EGL_NONE), 0)
            wideOutput = surface != EGL.EGL_NO_SURFACE
        }
        if (!wideOutput) {
            surface = EGL.eglCreateWindowSurface(display, config, window, intArrayOf(EGL.EGL_NONE), 0)
        }
        check(surface != EGL.EGL_NO_SURFACE && EGL.eglMakeCurrent(display, surface, surface, context))
        current = true
        EGL.eglSwapInterval(display, 0)
        val ids = IntArray(1)
        GL.glGetIntegerv(GL.GL_MAX_TEXTURE_SIZE, ids, 0)
        check(ids[0] >= width && ids[0] >= height / stripes)
        if (!retainPlanes) {
            GL.glGenFramebuffers(1, ids, 0)
            framebuffer = ids[0]
            compose = program(PLACE, PAINT)
            crop = GL.glGetUniformLocation(compose, "crop")
        }
        if (usePlanes) {
            capture = program(PlanarColor.VERTEX, PlanarColor.FRAGMENT)
            use(capture)
            planar = PlanarColor(capture, wideOutput)
            sharedPlanes[3] = if (GL.glGetString(GL.GL_VERSION).startsWith("OpenGL ES 3.") ||
                "GL_EXT_unpack_subimage" in GL.glGetString(GL.GL_EXTENSIONS).split(' ')) 1 else 0
            val conversionCrop = GL.glGetUniformLocation(capture, "crop")
            if (retainPlanes) {
                compose = capture
                crop = conversionCrop
            } else {
                GL.glUniform2f(conversionCrop, 1f, 1f)
                for (i in 0..2) sharedPlanes[i] = texture(GL.GL_TEXTURE_2D)
                GL.glBindFramebuffer(GL.GL_FRAMEBUFFER, framebuffer)
            }
            check(GL.glGetError() == GL.GL_NO_ERROR)
            return
        }
        capture = program(ACQUIRE, if (p3 && !wideOutput) CONVERT_P3 else COPY)
        transform = GL.glGetUniformLocation(capture, "transform")
        external = texture(GL_TEXTURE_EXTERNAL_OES)
        val texture = SurfaceTexture(external)
        source = texture
        texture.setOnFrameAvailableListener({ onFrame() }, handler)
        input = Surface(texture)
    }

    private fun texture(target: Int): Int {
        val ids = IntArray(1)
        GL.glGenTextures(1, ids, 0)
        GL.glBindTexture(target, ids[0])
        GL.glTexParameteri(target, GL.GL_TEXTURE_MIN_FILTER, GL.GL_LINEAR)
        GL.glTexParameteri(target, GL.GL_TEXTURE_MAG_FILTER, GL.GL_LINEAR)
        GL.glTexParameteri(target, GL.GL_TEXTURE_WRAP_S, GL.GL_CLAMP_TO_EDGE)
        GL.glTexParameteri(target, GL.GL_TEXTURE_WRAP_T, GL.GL_CLAMP_TO_EDGE)
        return ids[0]
    }

    private fun use(program: Int) {
        if (programInUse == program) return
        programInUse = program
        GL.glUseProgram(program)
        GL.glEnableVertexAttribArray(0)
        GL.glVertexAttribPointer(0, 2, GL.GL_FLOAT, false, 0, vertices)
    }

    fun stage(token: Int, w: Int, h: Int, discard: Boolean, acquired: () -> Unit) {
        val stream = source!!
        stream.updateTexImage()
        // An obsolete stripe still consumes exactly one latched image, but
        // needs no GPU slot, color conversion or texture copy.
        if (discard) {
            acquired()
            return
        }
        stream.getTransformMatrix(matrix)
        beginStage(token, w, h, acquired)
        GL.glBindTexture(GL_TEXTURE_EXTERNAL_OES, external)
        GL.glUniformMatrix4fv(transform, 1, false, matrix, 0)
        GL.glDrawArrays(GL.GL_TRIANGLE_STRIP, 0, 4)
    }

    private fun createPlaneSlot(): Slot {
        val channels = IntArray(10)
        for (i in 0..2) channels[i] = texture(GL.GL_TEXTURE_2D)
        channels[3] = sharedPlanes[3]
        return Slot(0, channels)
    }

    fun stagePlanar(token: Int) {
        if (retainPlanes) {
            // Neither an omitted frame nor an empty poll consumes the
            // reserved slot. A successful upload transfers ownership here.
            val slot = checkNotNull(preparing)
            val image = checkNotNull(slot.channels)
            slot.width = image[4]
            slot.height = image[5]
            check(pending.put(token, slot) == null)
            preparing = null
            return
        }
        beginStage(token, sharedPlanes[4], sharedPlanes[5]) {}
        // Allocating an RGBA staging target may have rebound unit zero.
        // U and V remain on units one and two from the native uploader.
        GL.glBindTexture(GL.GL_TEXTURE_2D, sharedPlanes[0])
        checkNotNull(planar).configure(sharedPlanes)
        GL.glDrawArrays(GL.GL_TRIANGLE_STRIP, 0, 4)
    }

    private inline fun beginStage(token: Int, w: Int, h: Int, acquired: () -> Unit) {
        val slot = free.pollFirst() ?: Slot(texture(GL.GL_TEXTURE_2D))
        check(pending.put(token, slot) == null)
        acquired()
        val allocate = slot.width != w || slot.height != h
        if (allocate) {
            slot.width = w
            slot.height = h
            GL.glBindTexture(GL.GL_TEXTURE_2D, slot.texture)
            GL.glTexImage2D(GL.GL_TEXTURE_2D, 0, GL.GL_RGBA, w, h, 0, GL.GL_RGBA, GL.GL_UNSIGNED_BYTE, null)
        }
        if (programInUse != capture) GL.glBindFramebuffer(GL.GL_FRAMEBUFFER, framebuffer)
        GL.glFramebufferTexture2D(GL.GL_FRAMEBUFFER, GL.GL_COLOR_ATTACHMENT0, GL.GL_TEXTURE_2D, slot.texture, 0)
        if (allocate) check(GL.glCheckFramebufferStatus(GL.GL_FRAMEBUFFER) == GL.GL_FRAMEBUFFER_COMPLETE)
        GL.glViewport(0, 0, w, h)
        use(capture)
    }

    fun present(words: IntArray, visible: Boolean) {
        val rows = words[1]
        require(rows > 0 && rows <= height && (stripes - 1) * rows < height && rows * stripes >= height)
        rowHeight = rows
        for (index in 2 until words.size step 2) {
            val stripe = words[index]
            require(stripe in shown.indices)
            val slot = checkNotNull(pending.remove(words[index + 1]))
            require(slot.width >= width && slot.height >= min(rowHeight, height - stripe * rowHeight))
            shown[stripe]?.let { free.addLast(it) }
            shown[stripe] = slot
        }
        if (visible) draw()
    }

    fun discard(token: Int) {
        pending.remove(token)?.let { free.addLast(it) }
    }

    fun draw() {
        if (shown.any { it == null }) return
        GL.glBindFramebuffer(GL.GL_FRAMEBUFFER, 0)
        use(compose)
        for (index in shown.indices) {
            val slot = shown[index]!!
            val top = index * rowHeight
            val rows = min(rowHeight, height - top)
            val channels = slot.channels
            if (channels == null) {
                GL.glBindTexture(GL.GL_TEXTURE_2D, slot.texture)
            } else {
                for (i in 0..2) {
                    GL.glActiveTexture(GL.GL_TEXTURE0 + i)
                    GL.glBindTexture(GL.GL_TEXTURE_2D, channels[i])
                }
                GL.glActiveTexture(GL.GL_TEXTURE0)
                checkNotNull(planar).configure(channels)
            }
            GL.glViewport(0, height - top - rows, width, rows)
            // Keep the first rows of the last band and crop codec padding at
            // the bottom. 2160p, for instance, uses four 544-row rasters.
            GL.glUniform2f(crop, width.toFloat() / slot.width, rows.toFloat() / slot.height)
            GL.glDrawArrays(GL.GL_TRIANGLE_STRIP, 0, 4)
        }
        // Avoid a synchronous error query on every frame. Allocation errors
        // and the result of every swap are still checked immediately.
        if (swaps++ % 120 == 0) check(GL.glGetError() == GL.GL_NO_ERROR)
        check(EGL.eglSwapBuffers(display, surface))
    }

    private fun program(vertex: String, fragment: String): Int {
        val id = GL.glCreateProgram()
        val success = IntArray(1)
        fun add(type: Int, text: String) {
            val shader = GL.glCreateShader(type)
            GL.glShaderSource(shader, text)
            GL.glCompileShader(shader)
            GL.glGetShaderiv(shader, GL.GL_COMPILE_STATUS, success, 0)
            check(success[0] != 0)
            GL.glAttachShader(id, shader)
            GL.glDeleteShader(shader)
        }
        add(GL.GL_VERTEX_SHADER, vertex)
        add(GL.GL_FRAGMENT_SHADER, fragment)
        GL.glBindAttribLocation(id, 0, "position")
        GL.glLinkProgram(id)
        GL.glGetProgramiv(id, GL.GL_LINK_STATUS, success, 0)
        check(success[0] != 0)
        return id
    }

    override fun close() {
        // This producer and its texture are ours. VideoDecoder tracks the output wrapper.
        MediaLifetime.release { input?.release() }
        input = null
        MediaLifetime.release { source?.setOnFrameAvailableListener(null) }
        MediaLifetime.release { source?.release() }
        source = null
        val active = display
        if (active == EGL.EGL_NO_DISPLAY) return
        display = EGL.EGL_NO_DISPLAY
        // The private context owns the GL textures, programs and framebuffer.
        MediaLifetime.releaseEgl(current) {
            EGL.eglMakeCurrent(active, EGL.EGL_NO_SURFACE, EGL.EGL_NO_SURFACE, EGL.EGL_NO_CONTEXT)
        }
        current = false
        MediaLifetime.releaseEgl(surface != EGL.EGL_NO_SURFACE) { EGL.eglDestroySurface(active, surface) }
        surface = EGL.EGL_NO_SURFACE
        MediaLifetime.releaseEgl(context != EGL.EGL_NO_CONTEXT) { EGL.eglDestroyContext(active, context) }
        context = EGL.EGL_NO_CONTEXT
        MediaLifetime.releaseEgl { EGL.eglReleaseThread() }
        MediaLifetime.releaseEgl { EGL.eglTerminate(active) }
    }

    companion object {
        private const val ACQUIRE = """
            attribute vec2 position;
            uniform mat4 transform;
            varying vec2 uv;
            void main() {
                gl_Position = vec4(position, 0., 1.);
                uv = (transform * vec4(position * .5 + .5, 0., 1.)).xy;
            }
        """
        private const val PLACE = """
            attribute vec2 position;
            uniform vec2 crop;
            varying vec2 uv;
            void main() {
                gl_Position = vec4(position, 0., 1.);
                uv = (position * .5 + .5) * crop + vec2(0., 1. - crop.y);
            }
        """
        private const val EXTERNAL = """
            #extension GL_OES_EGL_image_external : require
            precision highp float;
            varying vec2 uv;
            uniform samplerExternalOES image;
        """
        private const val COPY = EXTERNAL + """
            void main() { gl_FragColor = vec4(texture2D(image, uv).rgb, 1.); }
        """
        // D65 Display P3 and sRGB use the same transfer function and white
        // point. Convert in linear light before clipping to the smaller gamut.
        private const val CONVERT_P3 = EXTERNAL + """
            void main() {
                vec3 c = texture2D(image, uv).rgb;
                c = mix(c / 12.92, pow((c + .055) / 1.055, vec3(2.4)), step(vec3(.04045), c));
                vec3 rgb = clamp(mat3(1.22494,-.04206,-.01964, -.22494,1.04206,-.07864,
                                      0.,0.,1.09828) * c, 0., 1.);
                rgb = mix(rgb * 12.92, 1.055 * pow(rgb, vec3(1. / 2.4)) - .055,
                          step(vec3(.0031308), rgb));
                gl_FragColor = vec4(rgb, 1.);
            }
        """
        private const val PAINT = """
            precision highp float;
            varying vec2 uv;
            uniform sampler2D image;
            void main() { gl_FragColor = texture2D(image, uv); }
        """
    }
}
