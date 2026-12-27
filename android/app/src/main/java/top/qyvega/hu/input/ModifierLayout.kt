package top.qyvega.hu.input

/** Saved letters identify the Mac destination of physical Ctrl, Meta and Alt, in that order. */
enum class ModifierLayout(val code: String) {
    DEFAULT("cmo"),
    COM("com"),
    MCO("mco"),
    MOC("moc"),
    OCM("ocm"),
    OMC("omc");

    private enum class Target(val letter: Char, val keysym: Int, val glyph: Char) {
        CONTROL('c', MacKeys.CONTROL, '⌃'),
        COMMAND('m', MacKeys.COMMAND, '⌘'),
        OPTION('o', MacKeys.OPTION, '⌥'),
    }

    private val targets = code.map { letter -> Target.entries.single { it.letter == letter } }
    internal val ctrl = targets[0].keysym
    internal val meta = targets[1].keysym
    internal val alt = targets[2].keysym
    val commandKey: String = listOf("Ctrl", "Meta", "Alt")[targets.indexOf(Target.COMMAND)]
    val summary = "Ctrl → ${targets[0].glyph}    Meta → ${targets[1].glyph}    Alt → ${targets[2].glyph}"

    companion object {
        fun fromPreferences(code: String, ctrlCommand: Boolean, swapAltMeta: Boolean): ModifierLayout =
            entries.firstOrNull { it.code == code } ?: when {
                // Keep Ctrl+C as Command+C and give the former duplicate key Control.
                code == "mmo" -> MCO
                code == "mom" -> MOC
                ctrlCommand && swapAltMeta -> MOC
                ctrlCommand -> MCO
                swapAltMeta -> COM
                else -> DEFAULT
            }
    }
}
