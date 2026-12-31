package top.qyvega.hu.media

import android.opengl.GLES20 as GL

/** Convert full-resolution YUV444 or GBR planes while staging a stripe.
 * CICP values come from the actual frame, independently of hardware flags.
 * All matrices below are column-major for glUniformMatrix3fv. */
internal class PlanarColor(program: Int, private val wide: Boolean) {
    private val bias = GL.glGetUniformLocation(program, "bias")
    private val coefficients = GL.glGetUniformLocation(program, "coefficients")
    private val gamut = GL.glGetUniformLocation(program, "gamut")
    private val transfer = GL.glGetUniformLocation(program, "transfer")
    private val last = IntArray(4) { -1 }

    init {
        for (i in 0..2) GL.glUniform1i(GL.glGetUniformLocation(program, "plane$i"), i)
    }

    fun configure(image: IntArray) {
        if (last.indices.all { last[it] == image[6 + it] }) return
        image.copyInto(last, 0, 6, 10)
        val (primary, trc, matrix, full) = last
        val luma = if (full == 1) 1f else 255f / 219
        val chroma = if (full == 1) 1f else 255f / 224
        val offset = if (full == 1) 0f else 16f / 255
        val decode = if (matrix == 0) {
            // The planar representation of RGB in FFmpeg is G, B, R.
            GL.glUniform3f(bias, offset, offset, offset)
            floatArrayOf(0f,luma,0f, 0f,0f,luma, luma,0f,0f)
        } else {
            GL.glUniform3f(bias, offset, 128f / 255, 128f / 255)
            val (kr,kb) = when (matrix) {
                1, 2 -> .2126f to .0722f
                5, 6 -> .299f to .114f
                9 -> .2627f to .0593f
                else -> error("Unsupported HEVC matrix")
            }
            val kg = 1f - kr - kb
            val u = 2 * (1 - kb) * chroma
            val v = 2 * (1 - kr) * chroma
            floatArrayOf(luma,luma,luma, 0f,-kb*u/kg,u, v,-kr*v/kg,0f)
        }
        val toSrgb = when (primary) {
            1, 2 -> IDENTITY
            5 -> PAL
            6 -> NTSC
            9 -> BT2020
            12 -> P3
            else -> error("Unsupported HEVC primaries")
        }
        val transform = when {
            !wide -> toSrgb
            primary == 12 -> IDENTITY
            else -> multiply(SRGB_TO_P3, toSrgb)
        }
        val convert = when (trc) {
            2, 13 -> if (transform === IDENTITY) 0 else 13
            1, 6 -> 1
            8 -> 8
            else -> error("Unsupported HEVC transfer")
        }
        GL.glUniformMatrix3fv(coefficients, 1, false, decode, 0)
        GL.glUniformMatrix3fv(gamut, 1, false, transform, 0)
        GL.glUniform1i(transfer, convert)
    }

    private fun multiply(a: FloatArray, b: FloatArray) = FloatArray(9) { index ->
        val col = index / 3 * 3
        val row = index % 3
        a[row] * b[col] + a[3 + row] * b[col + 1] + a[6 + row] * b[col + 2]
    }

    companion object {
        private val IDENTITY = floatArrayOf(1f,0f,0f, 0f,1f,0f, 0f,0f,1f)
        private val P3 = floatArrayOf(1.22494f,-.04206f,-.01964f, -.22494f,1.04206f,-.07864f, 0f,0f,1.09828f)
        private val SRGB_TO_P3 = floatArrayOf(.82246f,.03319f,.01708f, .17754f,.96681f,.07240f, 0f,0f,.91052f)
        private val BT2020 = floatArrayOf(1.66049f,-.12455f,-.01815f, -.58764f,1.13290f,-.10058f, -.07285f,-.00835f,1.11873f)
        private val PAL = floatArrayOf(1.04404f,0f,0f, -.04404f,1f,.01179f, 0f,0f,.98821f)
        private val NTSC = floatArrayOf(.93954f,.01777f,-.00162f, .05018f,.96579f,-.00437f, .01028f,.01644f,1.00599f)

        const val VERTEX = """
            attribute vec2 position;
            uniform vec2 crop;
            varying vec2 uv;
            void main() {
                gl_Position = vec4(position, 0., 1.);
                uv = (vec2(.5) + position * vec2(.5, -.5)) * crop;
            }
        """
        const val FRAGMENT = """
            precision highp float;
            varying vec2 uv;
            uniform sampler2D plane0, plane1, plane2;
            uniform vec3 bias;
            uniform mat3 coefficients, gamut;
            uniform int transfer;
            void main() {
                vec3 p = vec3(texture2D(plane0, uv).r, texture2D(plane1, uv).r, texture2D(plane2, uv).r);
                vec3 c = clamp(coefficients * (p - bias), 0., 1.);
                if (transfer != 0) {
                    if (transfer == 1) {
                        c = mix(c / 4.5, pow((c + .099) / 1.099, vec3(1. / .45)), step(vec3(.081), c));
                    } else if (transfer == 13) {
                        c = mix(c / 12.92, pow((c + .055) / 1.055, vec3(2.4)), step(vec3(.04045), c));
                    }
                    c = clamp(gamut * c, 0., 1.);
                    c = mix(c * 12.92, 1.055 * pow(c, vec3(1. / 2.4)) - .055, step(vec3(.0031308), c));
                }
                gl_FragColor = vec4(c, 1.);
            }
        """
    }
}
