package top.qyvega.hu

import android.content.Context
import android.content.res.Configuration
import top.qyvega.hu.input.InputOptions
import top.qyvega.hu.input.ModifierLayout
import top.qyvega.hu.input.ShortcutService
import top.qyvega.hu.input.TrackpadZoom
import java.util.Locale

private const val LOW_LATENCY_WIFI = "lowLatencyWifi"

internal fun readLowLatencyWifi(read: (String, Boolean) -> Boolean) = read(LOW_LATENCY_WIFI, true)

class Preferences(private val context: Context) {
    private val prefs = context.getSharedPreferences("options", Context.MODE_PRIVATE)
    fun flag(key: String, default: Boolean = false) = prefs.getBoolean(key, default)
    fun set(key: String, value: Boolean) { prefs.edit().putBoolean(key, value).apply() }
    fun value(key: String, default: String = "") = prefs.getString(key, default) ?: default
    fun set(key: String, value: String) { prefs.edit().putString(key, value).apply() }
    internal var lowLatencyWifi: Boolean
        get() = readLowLatencyWifi(::flag)
        set(enabled) = set(LOW_LATENCY_WIFI, enabled)

    val dark get() = when (value("appearance")) {
        "light" -> false
        "dark" -> true
        else -> context.resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK == Configuration.UI_MODE_NIGHT_YES
    }

    val locale: String get() {
        value("language").takeIf { it in languages }?.let { return it }
        val l = Locale.getDefault()
        return if (l.language == "zh") {
            if (l.script == "Hant" || l.country in listOf("TW","HK","MO")) "zh-TW" else "zh-CN"
        } else l.language.takeIf { it in languages } ?: "en"
    }

    val languages = linkedMapOf("zh-CN" to "简体中文", "zh-TW" to "繁體中文", "en" to "English",
        "ja" to "日本語", "ko" to "한국어", "de" to "Deutsch", "fr" to "Français", "es" to "Español")
    private val phrases by lazy {
        context.assets.open("strings.tsv").bufferedReader().useLines { lines ->
            lines.filter { it.isNotBlank() }.associate { s -> val parts = s.split('\t'); parts.first() to parts }
        }
    }
    fun t(s: String): String {
        val lang = locale
        if (lang == "zh-CN") return s
        val line = phrases[s] ?: return s
        return line.getOrNull(languages.keys.indexOf(lang))?.ifBlank { null } ?: line.getOrNull(2) ?: s
    }

    fun shortcuts() = value("shortcuts").split('\n').filter { InputOptions.validShortcut(it) }
        .ifEmpty { InputOptions.defaultShortcuts }

    internal var modifierLayout: ModifierLayout
        get() = ModifierLayout.fromPreferences(value("modifierLayout"), flag("ctrlCommand"), flag("swapAltMeta"))
        set(layout) = set("modifierLayout", layout.code)

    internal var trackpadZoom: TrackpadZoom
        get() = TrackpadZoom.fromPreferences(value("trackpadZoom"), flag("trackpadLocalZoom"))
        set(mode) = set("trackpadZoom", mode.name)

    fun inputs() = InputOptions(
        trackpad = flag("trackpad", true),
        modifierLayout = modifierLayout,
        capsLockPassthrough = flag("caps"),
        translateKeys = flag("translate"),
        reverseScroll = flag("reverseScroll"),
        autoKeyboard = flag("autoKeyboard", true),
        keyboardPointer = flag("tv", context.packageManager.hasSystemFeature("android.software.leanback")),
        systemShortcuts = flag("systemShortcuts", ShortcutService.nativeAvailable(context)),
        captureTrackpad = flag("captureTrackpad", android.os.Build.VERSION.SDK_INT >= 37),
        trackpadZoom = trackpadZoom,
        threeFingerDrag = flag("threeFingerDrag"),
        trackpadBindings = InputOptions.defaultTrackpadBindings.mapIndexed { i, default -> value("padGesture$i", default) },
        speed = (value("speed").toFloatOrNull() ?: 1f).coerceIn(.25f, 4f),
        bindings = InputOptions.defaultBindings.mapIndexed { i, default -> value("gesture$i", default) }
    )
}
