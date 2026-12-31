package top.qyvega.hu.input

import android.annotation.SuppressLint
import android.webkit.WebView
import android.webkit.WebViewClient
import org.junit.Assert.assertTrue
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

class InputAndroidTest : InputCases() {
    @SuppressLint("SetJavaScriptEnabled")
    override fun prepare(loaded: CountDownLatch) {
        val script = instrument.targetContext.assets.open("input.js").bufferedReader().use { it.readText() }
        view.settings.apply {
            blockNetworkLoads = true
            allowFileAccess = false
            allowContentAccess = false
            javaScriptEnabled = true
        }
        view.webViewClient = object : WebViewClient() {
            override fun onPageFinished(view: WebView, url: String) { loaded.countDown() }
        }
        view.loadDataWithBaseURL("https://hu-input.invalid/", fixture(script), "text/html", "UTF-8", null)
    }

    override fun dispose() = view.destroy()

    override fun probe(kind: Probe): String = js(when (kind) {
        Probe.READY -> "typeof window.huInput === 'function'"
        Probe.KEYS -> "window.keys.splice(0)"
        Probe.BUTTONS -> "window.buttons.splice(0)"
        Probe.MOVED -> "window.moves.splice(0).length > 0"
        Probe.RESET_MOVES -> "window.moves=[]"
        Probe.MOVES -> "window.moves.splice(0)"
        Probe.WHEELS -> "window.wheels.splice(0)"
        Probe.VALID_MOVES -> "window.moves.length > 0 && window.moves.every(([x,y]) => x>=0 && y>=0)"
        Probe.START_ORDER -> "window.order=[]"
        Probe.ORDER -> "window.order.splice(0)"
        Probe.STOP_ORDER -> "window.order=null"
        Probe.SCALE -> "window.rfb._display.scale"
        Probe.ENABLE_MAGNIFY -> "window.rfb._ardCapabilityBitmap=[0,0,1]"
        Probe.MAGNIFY -> "window.magnify.splice(0)"
        Probe.DISABLE_MAGNIFY -> "window.rfb._ardCapabilityBitmap=null"
        Probe.PENDING -> "[window.keys,window.buttons,window.moves,window.wheels]"
    })

    private fun js(expression: String): String {
        val latch = CountDownLatch(1)
        var result = ""
        instrument.runOnMainSync {
            view.evaluateJavascript(expression) { result = it; latch.countDown() }
        }
        assertTrue("WebView did not reply",latch.await(5,TimeUnit.SECONDS))
        return result
    }

    private fun fixture(module: String) = """
        <!doctype html><meta name="viewport" content="width=device-width, initial-scale=1">
        <style>body{margin:0}#screen{width:100vw;height:100vh}#desk{width:100%;height:100%}</style>
        <div id="screen"><canvas id="desk"></canvas></div>
        <script type="module">
        $module
        window.keys=[]; window.moves=[]; window.buttons=[]; window.wheels=[]; window.magnify=[];
        window.rfb=Object.assign(new EventTarget(), {
          _rfbAppleARD:true, _ardEncryptionEnabled:true, _rfbConnectionState:'connected',
          _canvas:document.getElementById('desk'), _screen:document.getElementById('screen'),
          _display:{scale:1}, _ardCurrentCursorId:0,
          _pointerPosition:(x,y)=>({x,y}),
          _sock:{flush(){},sQpushBytes(bytes){
              const v=new DataView(bytes.buffer,bytes.byteOffset,bytes.byteLength);
              for(let i=0;i<v.byteLength;i+=4+v.getUint16(i+2)){
                  if (v.getUint16(i+6)===3) window.magnify.push(v.getUint32(i+24));
              }
          }},
          sendKey:(k,code,down)=>{ window.keys.push(down?k:-k); window.order?.push(down?k:-k); },
          _handleMouseMove:(x,y)=>window.moves.push([x,y]),
          _handleMouseButton:(x,y,b)=>{ window.buttons.push(b); window.order?.push(b); },
          _handleWheel:e=>window.wheels.push([e.deltaX,e.deltaY])
        });
        installInput({connected:true,rfb:window.rfb});
        </script>
    """.trimIndent()
}
