package top.qyvega.hu

/** Keep a partially edited size separate from the profile. Older explicit
 * sizes use Mac points at 2x when their scale suffix is absent. */
internal class ResolutionDraft(private val saved: String) {
    private val original = saved.substringBefore('@').lowercase().takeIf { 'x' in it }
    private val scaled = original != null && ('@' !in saved || saved.endsWith("@2"))
    var selected = saved
    var size = original ?: "2560x1440"
    var retina = scaled

    fun value(active: Boolean): String? {
        if (selected.startsWith("window", true) || selected == "3840x2160@1") return selected
        // Opening a compatible preset and changing only the name should
        // never canonicalize it, e.g. 3840x2160@2 or 1280X800.
        val w = size.substringBefore('x').toIntOrNull() ?: 0
        val h = size.substringAfter('x', "").toIntOrNull() ?: 0
        if (original == size && retina == scaled && w > 0 && h > 0 && savedSize.matches(saved)) return saved
        if (w !in 800..7680 || h !in 480..4320 || w * h > 8294400 || w % 2 != 0 || h % 2 != 0) {
            // A draft that the user left behind must not block a shared
            // desktop or put an invalid size into the saved profile.
            return if (active) null else saved
        }
        return "${w}x${h}@${if (retina) 2 else 1}"
    }

    companion object {
        private val savedSize = Regex("[0-9]{3,5}[xX][0-9]{3,5}(?:@[12])?")
    }
}
