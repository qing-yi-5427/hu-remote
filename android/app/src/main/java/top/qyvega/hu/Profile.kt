package top.qyvega.hu

import org.json.JSONObject
import java.util.UUID

/** Stable desktop preset names also used by the Rust client. */
enum class StandardQuality(val code: String, val label: String) {
    AUTO("auto", "自动"),
    FULL("millions", "全彩"),
    ADAPTIVE("adaptive", "自适应"),
    REDUCED("thousands", "数千色"),
    GRAY("gray", "16 阶灰度"),
    HALFTONE("halftone", "半色调");

    companion object {
        fun preset(code: String?) = entries.firstOrNull { it != AUTO && it.code == code }
        fun saved(reduced: Boolean, code: String?) = if (reduced) REDUCED else preset(code) ?: AUTO
    }
}

data class Profile(
    val id: String = UUID.randomUUID().toString(),
    val label: String = "",
    val host: String = "",
    val port: Int = 5900,
    val service: String = "",
    val user: String = "",
    val mode: String = "highperf",
    val resolution: String = "window@auto",
    val codec: String = "h264",
    val auth: String = "account",
    val readOnly: Boolean = false,
    val fallback: String = "",
    val fallbackPort: Int = 5900,
    val wake: String = "",
    val ssh: Boolean = false,
    val sshHost: String = "",
    val sshUser: String = "",
    val sshPort: Int = 22,
    val standardQuality: StandardQuality = StandardQuality.AUTO,
    val remember: Boolean = false,
    val sshFallback: Boolean = false,
    val allowStandardFallback: Boolean = true,
    val muteOnConnect: Boolean = false,
) {
    val reduced get() = standardQuality == StandardQuality.REDUCED
    val title get() = label.ifBlank { service.ifBlank { host } }
    val endpoint get() = (if (':' in host) "[$host]" else host) + if (port == 5900) "" else ":$port"
    val tunnelHost get() = sshHost.ifEmpty { host }
    val tunnelUser get() = sshUser.ifBlank { user }
    val canFallbackToSsh get() = auth == "account" && !ssh && sshFallback
    val usesSsh get() = ssh || canFallbackToSsh
    /** Only for a running SSH connection. Save credentials against the original profile. */
    fun forTunnel(): Profile {
        check(usesSsh && auth == "account")
        return if (ssh && !sshFallback) this else copy(ssh = true, sshFallback = false)
    }
    val canFallbackToStandard get() = session == "highperf" && codec != "hevc" && allowStandardFallback
    val observe get() = readOnly || auth == "observe"
    val session get() = when {
        auth != "account" -> "share"
        ssh && mode == "highperf" -> "virtual"
        else -> mode
    }

    // Preserve the byte-for-byte binding of existing direct/SSH-only profiles.
    // Enabling a new credential destination must require fresh confirmation.
    fun binding(): String {
        val fields = mutableListOf<Any>(id, host.lowercase(), port, service, user, auth,
            fallback.lowercase(), fallbackPort, ssh, sshHost.lowercase(), sshUser, sshPort)
        if (canFallbackToSsh) fields.add("sshFallback")
        return fields.joinToString("") { "$" + it.toString().length + ":" + it }
    }

    fun toJson() = JSONObject()
        .put("id", id).put("label", label).put("host", host).put("port", port).put("service", service)
        .put("user", user).put("mode", mode).put("resolution", resolution).put("codec", codec)
        .put("auth", auth).put("readOnly", readOnly).put("fallback", fallback)
        .put("fallbackPort", fallbackPort).put("wake", wake).put("ssh", ssh)
        .put("sshHost", sshHost).put("sshPort", sshPort).put("sshUser", sshUser)
        .put("sshFallback", canFallbackToSsh)
        .put("allowStandardFallback", allowStandardFallback)
        .put("muteOnConnect", muteOnConnect)
        .put("reduced", reduced).put("remember", remember)
        .putOpt("standardQuality", standardQuality.takeUnless { reduced || it == StandardQuality.AUTO }?.code)

    companion object {
        fun fromJson(v: JSONObject) = Profile(
            id = v.getString("id"), label = v.optString("label"), host = v.getString("host"),
            port = v.optInt("port", 5900), service = v.optString("service"), user = v.optString("user"),
            mode = v.optString("mode", "highperf"), resolution = v.optString("resolution", "window@auto"),
            codec = v.optString("codec", "h264"), auth = v.optString("auth", "account"),
            readOnly = v.optBoolean("readOnly"), fallback = v.optString("fallback"),
            fallbackPort = v.optInt("fallbackPort", 5900), wake = v.optString("wake"), ssh = v.optBoolean("ssh"),
            sshHost = v.optString("sshHost"), sshUser = v.optString("sshUser"), sshPort = v.optInt("sshPort", 22),
            standardQuality = StandardQuality.saved(v.optBoolean("reduced"), v.optString("standardQuality")),
            remember = v.optBoolean("remember"),
            allowStandardFallback = v.optBoolean("allowStandardFallback", true),
            muteOnConnect = v.optBoolean("muteOnConnect"),
            sshFallback = v.optBoolean("sshFallback") && !v.optBoolean("ssh") &&
                v.optString("auth", "account") == "account"
        )
    }
}

/** One UTF-16 unit per replacement so IME composition and selection offsets survive.
 * This is only for addresses. Keep spaces and invalid characters visible for validation. */
internal fun addressText(value: String): String {
    if (value.none { it in '\uff01'..'\uff5e' || it == '\u3002' || it == '\uff61' }) return value
    return buildString(value.length) {
        for (c in value) append(when (c) {
            in '\uff01'..'\uff5e' -> c - 0xfee0
            '\u3002', '\uff61' -> '.'
            else -> c
        })
    }
}

/** Strip one matching IPv6 bracket pair only. In particular, [] must never turn
 * into an empty SSH override and silently select the primary destination. */
internal fun hostText(value: String): String {
    val text = addressText(value)
    if (text.startsWith('[') && text.endsWith(']')) {
        val inside = text.substring(1,text.lastIndex)
        if (validIpv6(inside)) return inside
    }
    return text
}

// Only the primary editor accepts a Screen Sharing address. A missing port keeps the current field.
internal fun screenSharingAddress(value: String): Pair<String,Int?>? {
    val text = addressText(value)
    val uri = text.startsWith("vnc://",ignoreCase=true)
    val address = if (uri) text.substring(6).removeSuffix("/") else text
    // Split after ']' or at the first colon, never at the end of a bare IPv6 literal.
    val end = if (address.startsWith('[')) address.indexOf(']') + 1
        else address.indexOf(':').let { if (it < 0) address.length else it }
    val literal = address.substring(0,end)
    if (!validHost(literal)) return null
    if (end == address.length) return if (uri) hostText(literal) to null else null
    if (address[end] != ':') return null
    val digits = address.substring(end+1)
    if (digits.length !in 1..5 || digits.any { it !in '0'..'9' }) return null
    val port = digits.toInt()
    return if (port in 1..65535) hostText(literal) to port else null
}

private fun validIpv4(value: String): Boolean {
    val octets = value.split('.')
    return octets.size == 4 && octets.all {
        it.length in 1..3 && (it.length == 1 || it[0] != '0') &&
            it.all { c -> c in '0'..'9' } && it.toInt() <= 255
    }
}

/** Parse only literal syntax. No DNS resolution or interface lookup while editing. */
private fun validIpv6(value: String): Boolean {
    if (value.length > 253 || ':' !in value) return false
    val literal = value.substringBefore('%')
    if (literal.length != value.length) {
        val zone = value.substringAfter('%')
        if (zone.isEmpty() || zone.any { it !in 'a'..'z' && it !in 'A'..'Z' && it !in '0'..'9' && it !in "_.-" }) return false
        if (zone.all { it in '0'..'9' } && (zone.toUIntOrNull() ?: 0u) == 0u) return false
    }
    // An embedded dotted quad occupies the last two groups.
    val ip = if ('.' in literal) {
        if (!validIpv4(literal.substringAfterLast(':'))) return false
        literal.substringBeforeLast(':') + ":0:0"
    } else literal
    val compressed = ip.indexOf("::")
    if (compressed != ip.lastIndexOf("::")) return false
    var groups = 0
    for (side in ip.split("::")) {
        if (side.isEmpty()) continue
        for (part in side.split(':')) {
            if (part.length !in 1..4 || part.any { it !in '0'..'9' && it !in 'a'..'f' && it !in 'A'..'F' }) return false
            groups++
        }
    }
    return if (compressed >= 0) groups < 8 else groups == 8
}

fun validHost(host: String): Boolean {
    val name = hostText(host)
    if (name.isEmpty() || name.length > 253) return false
    if (':' in name) return validIpv6(name)
    // Legacy numeric forms can silently map a typo such as 127.0.1 to a different endpoint.
    if (name.all { it in '0'..'9' || it == '.' }) return validIpv4(name)
    return name.removeSuffix(".").split('.').all { part ->
        part.length in 1..63 && !part.startsWith('-') && !part.endsWith('-') &&
            part.all { it.isLetterOrDigit() || it == '-' || it == '_' }
    }
}

fun validAccountField(value: String) = value.toByteArray().size in 1..63 &&
    '\u0000' !in value && value.toByteArray().toString(Charsets.UTF_8) == value

fun wakePacket(address: String): ByteArray {
    val text = addressText(address)
    require(text.matches(Regex("[a-fA-F0-9]{2}([:-]?[a-fA-F0-9]{2}){5}")))
    val mac = text.filter { it != ':' && it != '-' }.chunked(2).map { it.toInt(16).toByte() }
    require(mac.any { it.toInt() != 0 } && (mac.first().toInt() and 1) == 0)
    return ByteArray(102) { if (it < 6) (-1).toByte() else mac[it % 6] }
}

fun safeFileName(s: String): Boolean = s.isNotBlank() && s.toByteArray().size <= 255 &&
    !s.startsWith('.') && !s.endsWith(' ') && !s.endsWith('.') &&
    s.none { it.isISOControl() || it in "/\\:*?\"<>|" || it in '\u202a'..'\u202e' || it in '\u2066'..'\u2069' }
