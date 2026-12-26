package top.qyvega.hu

import android.content.Context
import android.graphics.*
import android.graphics.drawable.Drawable
import android.os.Build
import android.view.View
import android.view.ViewOutlineProvider
import androidx.annotation.RequiresApi
import kotlin.math.min
import kotlin.math.roundToInt

internal fun Context.dp(value: Int) = (resources.displayMetrics.density * value).roundToInt()
internal fun color(hex: String) = Color.parseColor("#$hex")
internal fun alpha(color: Int, a: Int) = (color and 0x00ffffff) or (a shl 24)

/** A static desktop, sampled analytically by the lens. No screenshots, readback
 * or per-frame bitmap blur, including while the remote surface is active. */
internal class Glass(private val v: View, private val radius: Float, private val dark: Boolean,
                     private val opacity: Float, private val desktop: Boolean) : Drawable() {
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG)
    private val rect = RectF()
    private val pos = IntArray(2)
    private var shader: Shader? = null
    private var setup = false

    override fun draw(canvas: Canvas) {
        if (bounds.isEmpty) return
        rect.set(bounds)
        val r = min(radius, min(rect.width(), rect.height()) * .5f)
        if (Build.VERSION.SDK_INT >= 33 && canvas.isHardwareAccelerated) {
            if (!setup) {
                setup = true
                shader = runCatching { Lens.create() }.getOrNull()
            }
            v.getLocationInWindow(pos)
            shader?.let { Lens.update(it, v, pos, r, dark, opacity, desktop) }
        }
        val top = if (dark) 0xff212c45.toInt() else 0xffd6e9ff.toInt()
        val bottom = if (dark) 0xff312843.toInt() else 0xffede1fc.toInt()
        paint.shader = shader ?: LinearGradient(0f,0f,rect.width(),rect.height(),top,bottom,Shader.TileMode.CLAMP)
        paint.style = Paint.Style.FILL
        canvas.drawRoundRect(rect, r, r, paint)
        if (desktop) return
        if (shader == null) {
            paint.shader = null
            paint.color = alpha(if (dark) color("15171F") else Color.WHITE, (opacity * 255).toInt())
            canvas.drawRoundRect(rect, r, r, paint)
        }
        val rim = if (dark) 90 else 235
        paint.shader = LinearGradient(0f,0f,rect.width() * .32f,rect.height(),
            intArrayOf(alpha(Color.WHITE,rim), alpha(Color.WHITE,rim/4), alpha(Color.WHITE,rim/2)),
            null,Shader.TileMode.CLAMP)
        paint.style = Paint.Style.STROKE
        paint.strokeWidth = v.resources.displayMetrics.density * 1.1f
        rect.inset(paint.strokeWidth/2, paint.strokeWidth/2)
        canvas.drawRoundRect(rect,r,r,paint)
    }

    override fun getOutline(outline: Outline) { outline.setRoundRect(bounds, radius) }
    override fun setAlpha(alpha: Int) = Unit
    override fun setColorFilter(filter: ColorFilter?) = Unit
    @Deprecated("Deprecated in Android") override fun getOpacity() = PixelFormat.TRANSLUCENT
}

@RequiresApi(33)
private object Lens {
    // The background and the glass share window coordinates. Near a curved
    // rim the normal bends the sampling direction into the wave behind it.
    private const val SOURCE = """
        uniform float2 size;
        uniform float2 origin;
        uniform float2 windowSize;
        uniform float radius;
        uniform float dark;
        uniform float frost;
        uniform float desktop;
        float3 scene(float2 p, float blur) {
            float x = p.x;
            float y = p.y;
            float3 sky = mix(float3(.78,.895,1.),float3(.955,.956,.995),smoothstep(-.15,.75,y+.23*x));
            float wave = .72 - .51*x + .14*sin(x*5.9+.5);
            float d = y - wave;
            float3 base = mix(sky,float3(.57,.785,1.),smoothstep(-.045-blur,.065+blur,d)*.84);
            base = mix(base,float3(.42,.655,.978),smoothstep(-.02-blur,.11+blur,d-.18-x*.15)*.85);
            float h = y - (.97-.22*x-.19*sin(3.5*x-1.4));
            base = mix(base,mix(float3(.56,.69,.985),float3(.74,.63,.955),x),smoothstep(-.06-blur,.13+blur,h));
            float shine = exp(-abs(d+.05)*10.);
            base += float3(.07,.08,.105)*shine;
            base = mix(base,float3(1.,.785,.897),smoothstep(.50,1.18,x-.32*y)*.83);
            return mix(base,base*float3(.25,.31,.42)-float3(.085,.122,.195),dark);
        }
        half4 main(float2 p) {
            if (desktop > .5) return half4(scene(p/windowSize, .0),1.);
            float2 q = p - size*.5;
            float2 delta = abs(q) - (size*.5-radius);
            float2 axis = max(delta,float2(.0));
            float distance = length(axis) + min(max(delta.x,delta.y),.0) - radius;
            float2 n = sign(q) * (axis / max(length(axis),.01));
            float edge = pow(clamp(1.+distance/max(radius,.1),.0,1.),3.);
            float2 uv = (p+origin-n*edge*radius*.93)/windowSize;
            float3 sampleColor = scene(uv,.18-.12*edge);
            float3 ice = mix(float3(.992,.997,1.),float3(.091,.111,.16),dark);
            float3 c = mix(sampleColor,ice,frost*(1.-.40*edge));
            c += .068*edge*max(.0, dot(n,float2(-.50,-.86)));
            return half4(c,1.);
        }
    """
    fun create(): Shader = RuntimeShader(SOURCE)
    fun update(shader: Shader, view: View, pos: IntArray, radius: Float, dark: Boolean, opacity: Float, desktop: Boolean) {
        val lens = shader as RuntimeShader
        lens.setFloatUniform("size", view.width.toFloat(), view.height.toFloat())
        lens.setFloatUniform("origin", pos[0].toFloat(), pos[1].toFloat())
        lens.setFloatUniform("windowSize", view.rootView.width.coerceAtLeast(1).toFloat(), view.rootView.height.coerceAtLeast(1).toFloat())
        lens.setFloatUniform("radius", radius)
        lens.setFloatUniform("dark", if (dark) 1f else 0f)
        lens.setFloatUniform("frost", opacity)
        lens.setFloatUniform("desktop", if (desktop) 1f else 0f)
    }
}

internal fun View.glass(dark: Boolean, radius: Int = 28, opacity: Float = .72f, desktop: Boolean = false) {
    background = Glass(this, context.dp(radius).toFloat(), dark, opacity, desktop)
    outlineProvider = ViewOutlineProvider.BACKGROUND
    clipToOutline = !desktop
    if (!desktop) {
        elevation = context.dp(9).toFloat()
        outlineSpotShadowColor = color("37547F")
        outlineAmbientShadowColor = color("37547F")
    }
}
