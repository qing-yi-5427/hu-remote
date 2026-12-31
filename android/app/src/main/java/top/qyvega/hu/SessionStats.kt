package top.qyvega.hu

import java.util.Locale

/** One sample shared by the local panel and the export allowlist. Never retain the raw message. */
internal class SessionStats(read: (String) -> Any?) {
    private val updates = count(read("standardUpdates"))
    private val codec = (read("codec") as? String)?.takeIf { it == "standard" || it == "h264" || it == "hevc" }
        ?: if (updates != null) "standard" else "unknown"
    private val hardware = read("hardware") as? Boolean
    private val skippedInputs = count(read("skippedBeforeDecode"))
    private val receivePauses = read("receivePauses") == true && (codec == "h264" || codec == "hevc")
    private val slowAudio = read("audioSlowFallback") == true
    private val attempts = count(read("recoveryAttempts"))?.takeIf { it > 0 && (codec == "h264" || codec == "hevc") }
    private val lastTrigger = attempts?.let { reason(read("lastTrigger")) }
    private val h264Trigger = if (codec == "h264") reason(read("autoH264Trigger")) else null
    private val decoder = (read("decoder") as? String)?.take(80)?.trim().orEmpty()

    // Same compact codes as media.rs recovery_reason. Neither the panel nor the
    // exported report should copy arbitrary text from the bridge.
    private fun reason(raw: Any?) = when (count(raw)) {
        1 -> "assembly-gap" to "画面数据不完整"
        2 -> "overloaded" to "视频处理积压"
        3 -> "media-stopped" to "媒体连接中断"
        4 -> "stalled" to "画面更新中断"
        5 -> "decoder" to "视频解码失败"
        6 -> "presentation" to "无法显示画面"
        7 -> "startup" to "高性能模式启动失败"
        else -> null
    }

    // The local decoder name, profile and arbitrary bridge fields must never appear in a report.
    val report: Map<String, Any> = buildMap {
        put("codec", codec)
        for (key in listOf("width", "height")) {
            count(read(key))?.takeIf { it > 0 }?.let { put(key, it) }
        }
        for (key in listOf("audio", "encrypted", "reduced")) {
            (read(key) as? Boolean)?.let { put(key, it) }
        }
        if (codec == "standard") {
            StandardQuality.preset(read("quality") as? String)?.let { put("quality", it.code) }
            updates?.let { put("standardUpdates", it) }
            if (read("nativeRaw") == true) put("nativeRaw", true)
        } else {
            for (key in listOf("drops", "lost", "packets", "backlog", "audioUnderruns", "adaptiveLevel", "mediaRejected")) {
                count(read(key))?.let { put(key, it) }
            }
            if (read("audioUnavailable") == true && (codec == "h264" || codec == "hevc")) put("audioUnavailable", true)
            attempts?.let { put("recoveryAttempts", it) }
            lastTrigger?.let { put("lastTrigger", it.first) }
            h264Trigger?.let { put("autoH264Trigger", it.first) }
            val n = count(read("surfaceIntervals"))
            val long = count(read("surfaceLong"))
            if (n != null && n in 1..120 && long != null && long <= n) {
                put("surfaceLong", long)
                put("surfaceIntervals", n)
            }
            for (key in listOf("fps", "surfaceHz", "surfaceP95Ms", "audioQueueMs", "submitToCommitP95Ms")) {
                number(read(key))?.let { put(key, if (it % 1.0 == 0.0) it.toInt() else it) }
            }
        }
    }

    fun describe(t: (String) -> String): String = buildList {
        val mode = when (codec) {
            "standard" -> t("标准模式") + if (report["nativeRaw"] == true) "   ·   SurfaceView" else ""
            "unknown" -> t("未知")
            else -> codec.uppercase()
        }
        val width = report["width"]
        val height = report["height"]
        add(if (width != null && height != null) "$width × $height   ·   $mode" else mode)
        if (codec == "standard") {
            StandardQuality.preset(report["quality"] as? String)?.let {
                add(t("标准画质") + "   " + t(it.label))
            }
            val value = updates?.let { t("%d 次").replace("%d", it.toString()) } ?: "—"
            add(t("最近 1 秒的桌面更新") + "   " + value)
        } else {
            fun metric(key: String) = report[key]?.let {
                if (it is Double) "%.1f".format(Locale.ROOT, it) else it.toString()
            }
            if (receivePauses) add(t("最近多次超过 50 毫秒没收到音视频数据。若画面卡顿，可让 Mac 接网线试试。"))
            if (decoder.isNotEmpty()) {
                val kind = hardware?.let { t(if (it) "硬件解码" else "软件解码") }
                add(listOfNotNull(kind, decoder).joinToString("   ·   "))
            }
            if (codec != "unknown" && (report["adaptiveLevel"] == 1 || report["adaptiveLevel"] == 2)) {
                add(t("自动 Retina 已请求较低分辨率，以保持画面流畅。"))
            }
            h264Trigger?.let {
                val cause = if (lastTrigger == it) "" else "   ·   " + t(it.second)
                add(t("本次连接已自动改用 H.264") + cause)
            }
            attempts?.let {
                val cause = lastTrigger?.let { trigger -> "   ·   " + t("最近原因") + "   " + t(trigger.second) }.orEmpty()
                add(t("尝试恢复画面") + "   " + t("%d 次").replace("%d", it.toString()) + cause)
            }
            metric("fps")?.let { add(t("画面提交") + "   $it /s") }
            val output = listOfNotNull(metric("surfaceHz")?.let { "$it Hz" },
                metric("surfaceP95Ms")?.let { "P95 $it ms" })
            if (output.isNotEmpty()) add(t("视频输出回调") + "   " + output.joinToString("   ·   "))
            metric("surfaceLong")?.let { add(t("回调间隔超过 50 毫秒") + "   $it/${report["surfaceIntervals"]}") }
            metric("submitToCommitP95Ms")?.let { add(t("视频解码与提交") + "   P95 $it ms") }
            val audio = listOfNotNull(metric("audioQueueMs")?.let { t("音频缓冲") + "   $it ms" },
                metric("audioUnderruns")?.let { t("欠载") + " $it" })
            if (audio.isNotEmpty()) add(audio.joinToString("   ·   "))
            skippedInputs?.takeIf { it > 0 }?.let { add(t("为追上实时画面跳过的帧") + "   " + it) }
            if (report["audioUnavailable"] == true) add(t("声音中断，已静音。点“恢复声音”重试。"))
            else if (slowAudio) add(t("系统音频解码过慢，已切换到兼容解码器。"))
            metric("backlog")?.let { add(t("解码积压") + "   " + it) }
            metric("lost")?.let { add(t("丢包") + "   " + it) }
            metric("mediaRejected")?.let { add(t("媒体拒收") + "   " + it) }
        }
        val encrypted = report["encrypted"] as? Boolean
        add(t("加密会话") + "   " + (encrypted?.let { t(if (it) "开" else "关") } ?: "—"))
    }.joinToString("\n\n")

    private fun number(raw: Any?) = (raw as? Number)?.toDouble()?.takeIf { it in 0.0..Int.MAX_VALUE.toDouble() }
    private fun count(raw: Any?) = number(raw)?.takeIf { it % 1.0 == 0.0 }?.toInt()
}
