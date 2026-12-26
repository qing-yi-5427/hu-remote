package top.qyvega.hu

import android.content.Context
import android.graphics.*
import android.view.View

/** A small original desktop illustration, drawn as vectors at the actual panel density. */
internal class Illustration(context: Context) : View(context) {
    private val p = Paint(Paint.ANTI_ALIAS_FLAG)
    private val art = Picture().apply {
        recordArt(beginRecording(320,200))
        endRecording()
    }
    override fun onDraw(c: Canvas) {
        val scale = minOf(width/320f,height/200f)
        c.translate((width-320*scale)/2,(height-200*scale)/2)
        c.scale(scale,scale)
        c.drawPicture(art)
    }

    private fun recordArt(c: Canvas) {
        fun box(x: Float,y: Float,w: Float,h: Float,r: Float, vararg colors: String) {
            p.shader = null
            if (colors.size == 1) p.color = color(colors[0])
            else {
                p.color = Color.WHITE
                p.shader = LinearGradient(x,y,x+w*.32f,y+h,colors.map { color(it) }.toIntArray(),null,Shader.TileMode.CLAMP)
            }
            c.drawRoundRect(x,y,x+w,y+h,r,r,p)
        }
        fun monitor(x: Float,y: Float,w: Float,h: Float,r: Float,small:Boolean) {
            box(x-2,y-2,w+4,h+4,r+2,"F5FBFF","95ABC6")
            box(x,y,w,h,r,"23293A","0C1422")
            val frame = RectF(x+5,y+5,x+w-5,y+h-5)
            c.save()
            c.clipPath(Path().apply { addRoundRect(frame,r-4,r-4,Path.Direction.CW) })
            c.translate(x,y)
            c.scale(w/220,h/134)
            box(0f,0f,220f,135f,0f,*(if (small) arrayOf("BB75FF","7286FF","06A7F2") else arrayOf("437FF6","63C7FA","BDFBFF")))
            fun sweep(fill1: String,fill2: String,top:Float,bottom:Float,angle:Float) {
                val path = Path().apply {
                    moveTo(-10f,top)
                    cubicTo(78f,top+angle,117f,bottom-angle,235f,bottom)
                    lineTo(235f,155f)
                    lineTo(-10f,155f)
                    close()
                }
                p.shader = LinearGradient(122f,top-14,160f,120f,color(fill1),color(fill2),Shader.TileMode.CLAMP)
                c.drawPath(path,p)
            }
            sweep("C7F4FF","678DFF",10f,75f,100f)
            sweep("B4B3FF","084FC6",76f,22f,54f)
            sweep("7D49F1","223795",105f,70f,-30f)
            if (!small) {
                box(64f,112f,92f,14f,4f,"70FFFFFF")
                listOf("5DD6FF","97EBF7","FFFFFF","79EB95","FE8F85","6698FF","FFD368","D8E0FF")
                    .forEachIndexed { i,s -> box(67f+11f*i,115f,8f,8f,2f,s) }
            }
            c.restore()
        }
        p.shader = RadialGradient(160f,184f,148f,color("324679BC"),0,Shader.TileMode.CLAMP)
        c.save(); c.scale(1f,.12f,160f,184f); c.drawCircle(160f,184f,148f,p); c.restore()
        box(139f,141f,38f,39f,4f,"677A97","E4F2FF","96ACC9")
        box(115f,176f,87f,6f,3f,"FAFCFF","849DBE")
        monitor(42f,14f,230f,140f,12f,false)
        monitor(185f,101f,118f,81f,10f,true)
        box(210f,187f,89f,3f,1.5f,"B9DAF5","FFFFFF")
        box(31f,174f,68f,9f,4f,"FFFFFF","94ACCE")
    }
}
