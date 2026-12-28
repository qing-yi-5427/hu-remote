package top.qyvega.hu

import android.content.ClipData
import android.content.ClipboardManager
import android.content.ContentUris
import android.content.ContentValues
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.Color
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.os.SystemClock
import android.provider.MediaStore
import android.view.InputDevice
import android.view.KeyEvent
import androidx.test.core.app.ActivityScenario
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.*
import org.junit.Assume.assumeTrue
import org.junit.Test
import java.io.ByteArrayOutputStream
import java.util.UUID
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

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
            fun awaitJs(expression: String) {
                val deadline=SystemClock.elapsedRealtime()+3000
                do {
                    val done=CountDownLatch(1)
                    var result: String?=null
                    scenario.onActivity { activity ->
                        activity.session!!.web!!.evaluateJavascript(expression) {
                            result=it
                            done.countDown()
                        }
                    }
                    assertTrue("renderer timeout",done.await(3,TimeUnit.SECONDS))
                    if (result=="true") return
                    assertEquals(expression,"false",result)
                    SystemClock.sleep(16)
                } while (SystemClock.elapsedRealtime()<deadline)
                fail("WebView condition timed out: $expression")
            }

            fun seedClipboard() {
                val observed=CountDownLatch(1)
                val listener=ClipboardManager.OnPrimaryClipChangedListener {
                    if (clip.primaryClip?.getItemAt(0)?.text?.toString()=="Hu·copy-seed") observed.countDown()
                }
                scenario.onActivity { clip.addPrimaryClipChangedListener(listener) }
                try {
                    scenario.onActivity { clip.setPrimaryClip(ClipData.newPlainText("fixture","Hu·copy-seed")) }
                    assertTrue("clipboard seed not observed",observed.await(3,TimeUnit.SECONDS))
                } finally {
                    scenario.onActivity { clip.removePrimaryClipChangedListener(listener) }
                }
            }

            // Delay only the copy key batch. Let the real window and WebView
            // lose focus before delivering the original arguments, without
            // stubbing the focus APIs, clipboard, renderer or transport.
            val ready="document.hasFocus() && !document.hidden && typeof window.huInput === 'function'"
            val gate = """
                (() => {
                    if (!($ready)) return false;
                    const original = window.huInput;
                    window.huInput = (kind, ...args) => {
                        if (kind !== 'keys' || !args[0].includes(99)) return original(kind, ...args);
                        window.huInput = original;
                        window.deliverCopy = () => {
                            delete window.deliverCopy;
                            original(kind, ...args);
                            return true;
                        };
                    };
                    return true;
                })()
            """.trimIndent()
            val deliver="typeof window.deliverCopy === 'function' && window.deliverCopy()"
            val rounds=args.getString("huCopyRounds")?.toIntOrNull()?.coerceIn(1,30) ?: 1
            val localText="Hu→Mac" // The fixture accepts this value only via a real upload.
            fun copyLocal() = scenario.onActivity {
                clip.setPrimaryClip(ClipData.newPlainText("fixture",localText))
            }
            val cases=listOf(
                "normal","keyboard","listener","stale-reply","blurred",
                "slow-return","refocused","newer","app","app-newer"
            )
            var command=0
            repeat(rounds) {
                for (timing in cases) {
                    val delayed=timing=="blurred" || timing=="refocused" || timing=="slow-return"
                    val newer=timing=="newer" || timing=="refocused" || timing=="app-newer"
                    // Each Cmd+C creates a different value; neither a handshake
                    // reply nor a previous successful round can pass this check.
                    seedClipboard()
                    awaitJs(if (delayed) gate else ready)
                    command++
                    var start=0L
                    scenario.onActivity {
                        if (timing=="listener") clip.setPrimaryClip(ClipData.newPlainText("fixture","prior local"))
                        val web=it.session!!.web!!
                        start=SystemClock.elapsedRealtime()
                        if (timing=="keyboard") {
                            // Actual hardware path with Meta up before C up.
                            fun send(code:Int,action:Int) {
                                val now=SystemClock.uptimeMillis()
                                assertTrue(web.handleRemoteKey(KeyEvent(now,now,action,code,0,0,
                                    9999,0,0,InputDevice.SOURCE_KEYBOARD)))
                            }
                            send(KeyEvent.KEYCODE_META_LEFT,KeyEvent.ACTION_DOWN)
                            send(KeyEvent.KEYCODE_C,KeyEvent.ACTION_DOWN)
                            send(KeyEvent.KEYCODE_META_LEFT,KeyEvent.ACTION_UP)
                            send(KeyEvent.KEYCODE_C,KeyEvent.ACTION_UP)
                        } else assertTrue(web.shortcut("Cmd+C"))
                        if (timing=="stale-reply") {
                            // A previous, unsolicited reply was waiting on the UI thread.
                            it.session!!.exchange.message("text",org.json.JSONObject().put("text","old"))
                        }
                    }
                    if (!delayed) SystemClock.sleep((start+65-SystemClock.elapsedRealtime()).coerceAtLeast(0L))
                    if (timing.startsWith("app")) {
                        // Use a separate UID. Android withholds metadata from the
                        // viewer and the peer can copy while it actually owns focus.
                        val peer=Intent(InstrumentationRegistry.getInstrumentation().context,
                            ClipboardPeerActivity::class.java).putExtra("copy",newer)
                            .addFlags(Intent.FLAG_ACTIVITY_NO_ANIMATION)
                        scenario.onActivity { it.startActivityForResult(peer,7401) }
                        scenario.until("other app did not take focus") {
                            !it.canInteract && !it.hasWindowFocus() && clip.primaryClipDescription==null
                        }
                    } else {
                        lateinit var panel: Design.Panel
                        scenario.onActivity {
                            if (delayed) it.session!!.web!!.clearFocus()
                            panel=Design(it).panel("focus") {}
                        }
                        try {
                            scenario.until("window did not lose focus") { !it.hasWindowFocus() }
                            if (timing=="blurred" || timing=="slow-return") {
                                awaitJs("!document.hasFocus() && !document.hidden && $deliver")
                            }
                            SystemClock.sleep(if (timing=="slow-return") 2400 else 300)
                            if (newer) copyLocal()
                        } finally {
                            scenario.onActivity { panel.close() }
                        }
                    }
                    scenario.until("window did not regain focus") {
                        it.canInteract && it.hasWindowFocus() && clip.primaryClipDescription!=null
                    }
                    // The activity can be back well before the WebView is ready.
                    if (timing=="refocused") SystemClock.sleep(400)
                    if (delayed) scenario.onActivity { it.session!!.web!!.requestFocus() }
                    if (timing=="refocused") {
                        awaitJs(ready)
                        // Restored focus alone must not let the local send
                        // overtake a key still waiting for the renderer.
                        SystemClock.sleep(220)
                        awaitJs("$ready && $deliver")
                    }
                    val expected=if (newer) localText else "Hu·copy-$command"
                    // Check that a later reply cannot replace a newer local copy.
                    // A slow return still needs time for Android to grant access.
                    val end=maxOf(start+2000,SystemClock.elapsedRealtime()+500)
                    do {
                        var value:String?=null
                        scenario.onActivity { value=clip.primaryClip?.getItemAt(0)?.text?.toString() }
                        if (!newer && value==expected) break
                        val finished=SystemClock.elapsedRealtime()>=end
                        if (newer || finished) assertEquals("$timing #$command",expected,value)
                        if (finished) break
                        SystemClock.sleep(50)
                    } while (true)
                    if (newer) {
                        // Re-read from the peer. Keeping Android's value alone
                        // is insufficient if the next Mac paste is still stale.
                        scenario.onActivity { it.session!!.command("remote") }
                        scenario.until("no readback for $timing #$command") {
                            val label=clip.primaryClipDescription?.label
                            label!=null && label.toString()!="fixture"
                        }
                        scenario.onActivity {
                            assertEquals("Mac readback $timing #$command",localText,
                                clip.primaryClip?.getItemAt(0)?.text?.toString())
                        }
                    }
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
