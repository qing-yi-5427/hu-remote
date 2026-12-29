package top.qyvega.hu

internal class QualityControl(val active: StandardQuality, val select: (StandardQuality) -> Boolean)

internal fun Design.qualityPicker(selected: StandardQuality, live: Boolean, change: (StandardQuality) -> Unit) {
    panel(t("标准画质")) {
        if (live) body.add(hint(t("仅本次会话有效，自动重连时保留。")).apply { pad(6,4) })
        body.add(hint(t("自动模式在 SSH、备用地址或公网下优先省流量。高性能视频不受影响。")).apply { pad(6,4) })
        StandardQuality.entries.forEach { quality ->
            val detail = when (quality) {
                StandardQuality.FULL -> t("优先保留色彩，可能增加流量。")
                StandardQuality.ADAPTIVE -> t("由 Mac 按画面内容调整压缩。")
                StandardQuality.REDUCED -> t("标准模式始终省流量")
                else -> ""
            }
            body.add(item(if (quality == selected) "check" else "mac",t(quality.label),detail) {
                close()
                if (quality != selected) change(quality)
            }.apply { isSelected = quality == selected })
        }
    }
}
