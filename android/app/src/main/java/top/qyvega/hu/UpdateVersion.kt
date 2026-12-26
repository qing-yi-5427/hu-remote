package top.qyvega.hu

// Match the Gradle versionCode, not lexicographic version order. Only accept
// the artifact for this package, even when a release includes both variants.
internal object UpdateVersion {
    private val version = Regex("""(0|[1-9]\d{0,3})\.(0|[1-9]\d{0,2})\.(0|[1-9]\d{0,2})""")

    fun code(name: String): Int? {
        val (major, minor, patch) = version.matchEntire(name)?.destructured ?: return null
        val value = major.toLong() * 1_000_000 + minor.toLong() * 1_000 + patch.toLong()
        return value.takeIf { it in 1L..2_100_000_000L }?.toInt()
    }

    fun artifact(file: String, variant: String): Int? {
        val suffix = when (variant) {
            "preview" -> "-preview.apk"
            "release" -> ".apk"
            else -> return null
        }
        val prefix = "hu-android-"
        if (!file.startsWith(prefix) || !file.endsWith(suffix)) return null
        return code(file.removePrefix(prefix).removeSuffix(suffix))
    }
}
