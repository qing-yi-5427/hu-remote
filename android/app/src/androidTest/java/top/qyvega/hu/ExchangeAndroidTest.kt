package top.qyvega.hu

import android.content.ClipData
import android.content.ClipboardManager
import android.content.ContentUris
import android.content.ContentValues
import android.graphics.Bitmap
import android.graphics.Color
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.os.SystemClock
import android.provider.MediaStore
import androidx.test.core.app.ActivityScenario
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test
import java.io.ByteArrayOutputStream
import java.util.UUID

internal fun isTestEmulator() = Build.HARDWARE in listOf("ranchu","goldfish") || Build.PRODUCT.startsWith("sdk_gphone")

/** Deliberately restricted to the disposable emulator and synthetic localhost ARD. */
class ExchangeAndroidTest {
    private val ctx = InstrumentationRegistry.getInstrumentation().targetContext
    private val resolver = ctx.contentResolver
    private val downloads = MediaStore.Downloads.EXTERNAL_CONTENT_URI
    private val folder = Environment.DIRECTORY_DOWNLOADS + "/Hu/"
    private val created = mutableSetOf<Uri>()

    private fun publish(name: String, type: String, bytes: ByteArray): Uri {
        val uri = checkNotNull(resolver.insert(downloads,ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME,name)
            put(MediaStore.MediaColumns.RELATIVE_PATH,folder)
            put(MediaStore.MediaColumns.MIME_TYPE,type)
            put(MediaStore.MediaColumns.IS_PENDING,1)
        }))
        created.add(uri)
        resolver.openOutputStream(uri)!!.use { it.write(bytes) }
        resolver.update(uri,ContentValues().apply { put(MediaStore.MediaColumns.IS_PENDING,0) },null,null)
        return uri
    }

    private fun find(name: String): Uri? {
        resolver.query(downloads,arrayOf("_id"),"_display_name=? AND relative_path=? AND owner_package_name=?",
            arrayOf(name,folder,ctx.packageName),null)?.use {
                if (it.moveToFirst()) return ContentUris.withAppendedId(downloads,it.getLong(0))
            }
        return null
    }

    private fun ActivityScenario<MainActivity>.until(detail: String, check: (MainActivity) -> Boolean) {
        val end = SystemClock.elapsedRealtime() + 12000
        do {
            var ok=false
            onActivity { ok=check(it) }
            if (ok) return
            SystemClock.sleep(70)
        } while (SystemClock.elapsedRealtime()<end)
        fail(detail)
    }

    @Test fun receiveSelectedFinderItemFromMenu() {
        val args=InstrumentationRegistry.getArguments()
        assumeTrue(args.getString("huMacFixture")=="true" && args.getString("huSyntheticClipboard")=="true")
        assertTrue(isTestEmulator())
        val p=Profile(host="127.0.0.1",port=15900,user="fixture",mode="virtual")
        Relay.forget(ctx,p.host,p.port)
        fun MainActivity.findLabel(text:String):android.view.View? {
            val views=ArrayList<android.view.View>()
            dialogs.forEach { it.window?.decorView?.findViewsWithText(views,text,android.view.View.FIND_VIEWS_WITH_TEXT) }
            return views.firstOrNull { it.isShown && (it as? android.widget.TextView)?.text?.toString()==text }
        }
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            scenario.onActivity { it.prefs.set("sync",false); it.open(p,Login("fixture-pass")) }
            scenario.until("virtual session") { it.session?.ready==true && it.hasWindowFocus() }
            scenario.onActivity { it.session!!.exchange.files() }
            scenario.until("Finder option") { it.findLabel(it.t("接收 Finder 选中项"))!=null }
            scenario.onActivity {
                var view=requireNotNull(it.findLabel(it.t("接收 Finder 选中项")))
                while (!view.isClickable) view=view.parent as android.view.View
                assertTrue(view.performClick())
            }
            scenario.until("selection was not confirmed") {
                it.findLabel("/Users/fixture/Downloads/hu-loopback.txt")!=null
            }
            scenario.onActivity {
                assertFalse(it.session!!.exchange.transferring)
                it.session!!.end()
                it.prefs.set("sync",true)
            }
        }
    }

    @Test fun copyThenImmediatelySwitchWindow() {
        val args=InstrumentationRegistry.getArguments()
        assumeTrue(args.getString("huMacFixture")=="true" && args.getString("huSyntheticClipboard")=="true")
        assertTrue(isTestEmulator())
        val host=Profile(host="127.0.0.1",port=15900,user="fixture",mode="share",label="Hu Loopback")
        val clip=ctx.getSystemService(ClipboardManager::class.java)
        Relay.forget(ctx,host.host,host.port)
        ActivityScenario.launch(MainActivity::class.java).use { scenario ->
            scenario.onActivity { it.prefs.set("sync",true); it.open(host,Login("fixture-pass")) }
            scenario.until("encrypted session") { it.session?.ready==true && it.hasWindowFocus() }
            SystemClock.sleep(700)
            for (newer in listOf(false,true)) {
                // The fixture keeps its own synthetic Mac clipboard unless sent
                // the dedicated echo token. It sends no notification on Cmd+C.
                scenario.onActivity { clip.setPrimaryClip(ClipData.newPlainText("fixture","seed")) }
                SystemClock.sleep(180)
                scenario.onActivity { assertTrue(it.session!!.web!!.shortcut("Cmd+C")) }
                SystemClock.sleep(65)
                lateinit var panel: Design.Panel
                scenario.onActivity { panel=Design(it).panel("focus") {} }
                scenario.until("window did not lose focus") { !it.hasWindowFocus() }
                SystemClock.sleep(420)
                scenario.onActivity {
                    if (newer) clip.setPrimaryClip(ClipData.newPlainText("fixture","newer"))
                    panel.close()
                }
                scenario.until("window did not regain focus") { it.hasWindowFocus() }
                SystemClock.sleep(360)
                scenario.onActivity {
                    val value=clip.primaryClip?.getItemAt(0)?.text?.toString()
                    assertEquals(if (newer) "newer" else "Hu·回环 📋",value)
                }
            }
            scenario.onActivity { clip.clearPrimaryClip(); it.session!!.end() }
        }
    }

    @Test fun pngTextAndMultiChunkFile() {
        val args=InstrumentationRegistry.getArguments()
        assumeTrue(args.getString("huMacFixture")=="true" && args.getString("huSyntheticClipboard")=="true")
        assertTrue(isTestEmulator())
        val host=Profile(host="127.0.0.1",port=15900,user="fixture",mode="share",label="Hu Loopback")
        val name="回环-${UUID.randomUUID()}.bin"
        val clip=ctx.getSystemService(ClipboardManager::class.java)
        try {
            Relay.forget(ctx,host.host,host.port)
            ActivityScenario.launch(MainActivity::class.java).use { scenario ->
                scenario.onActivity { it.prefs.set("sync",true); it.open(host,Login("fixture-pass")) }
                scenario.until("encrypted session") { it.session?.ready==true && it.hasWindowFocus() }
                SystemClock.sleep(600)
                scenario.onActivity { clip.setPrimaryClip(ClipData.newPlainText("fixture","Hu→Mac")) }
                SystemClock.sleep(500)
                scenario.onActivity { it.session!!.command("remote") }
                scenario.until("text not echoed") { clip.primaryClip?.description?.label!="fixture" &&
                    clip.primaryClip?.getItemAt(0)?.text?.toString()=="Hu→Mac" }

                val bitmap=Bitmap.createBitmap(72,48,Bitmap.Config.ARGB_8888).apply { eraseColor(Color.rgb(210,80,45)) }
                val png=ByteArrayOutputStream().apply { bitmap.compress(Bitmap.CompressFormat.PNG,100,this) }.toByteArray()
                bitmap.recycle()
                val image=publish("hu-${UUID.randomUUID()}.png","image/png",png)
                scenario.onActivity { clip.setPrimaryClip(ClipData.newUri(resolver,"fixture",image)) }
                SystemClock.sleep(850)
                scenario.onActivity { it.session!!.command("remote") }
                var reply: Uri?=null
                scenario.until("image not echoed") {
                    reply=clip.primaryClip?.getItemAt(0)?.uri
                    reply?.authority=="${ctx.packageName}.share"
                }
                assertArrayEquals(png,resolver.openInputStream(reply!!)!!.use { it.readBytes() })
                val bytes=ByteArray(393219) { ((it*37+11) and 255).toByte() }
                val source=publish(name,"application/octet-stream",bytes)
                scenario.onActivity { it.session!!.exchange.send(listOf(source),"/Users/fixture/Downloads") }
                scenario.until("upload") { it.session?.exchange?.transferring==false && it.hasWindowFocus() }
                // Only our unique test file is removed, so a new download must be the host echo.
                assertEquals(1,resolver.delete(source,null,null))
                created.remove(source)
                scenario.onActivity { it.session!!.exchange.receive(listOf("/Users/fixture/Downloads/$name")) }
                scenario.until("download") { it.session?.exchange?.transferring==false && it.hasWindowFocus() }
                val received=checkNotNull(find(name)) { "Download missing" }
                created.add(received)
                assertArrayEquals(bytes,resolver.openInputStream(received)!!.use { it.readBytes() })
                scenario.onActivity { clip.clearPrimaryClip(); it.session!!.end() }
            }
        } finally {
            find(name)?.let { created.add(it) }
            for (uri in created) resolver.delete(uri,null,null)
        }
    }
}
