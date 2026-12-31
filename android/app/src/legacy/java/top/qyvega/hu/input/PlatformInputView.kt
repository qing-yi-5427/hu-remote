package top.qyvega.hu.input

import android.content.Context
import android.webkit.WebView

typealias RemoteWebView = RemoteInputView

open class PlatformInputView(context: Context) : WebView(context) {
    internal fun createInputPipe(testing: () -> Boolean) = InputPipe { script, done ->
        if (testing()) done?.invoke()
        else if (done == null) evaluateJavascript(script, null)
        else evaluateJavascript(script) { done() }
    }

    internal fun prepareDiagnostic() {
        settings.blockNetworkLoads = true
        settings.javaScriptEnabled = false
    }

    internal fun disposeDiagnostic() = destroy()
}
