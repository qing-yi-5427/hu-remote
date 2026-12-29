package top.qyvega.hu

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import org.json.JSONObject
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/** Deliberately not a data class. Never stringify these fields in errors or diagnostics. */
class Login(val password: String = "", val privateKey: ByteArray? = null, val passphrase: String = "") {
    fun erase() { privateKey?.fill(0) }
}

class Vault(context: Context) {
    private val prefs = context.getSharedPreferences("connections", Context.MODE_PRIVATE)
    private val alias = "hu.mac.login.v1"

    private fun key(create: Boolean): SecretKey {
        val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (store.getKey(alias, null) as? SecretKey)?.let { return it }
        check(create)
        return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore").run {
            init(KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(256).setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE).build())
            generateKey()
        }
    }

    fun contains(id: String) = prefs.contains("mac.$id")

    fun profiles() = prefs.all.filterKeys { it.startsWith("mac.") }.values.mapNotNull {
        runCatching { Profile.fromJson(JSONObject(it as String)) }.getOrNull()
    }.sortedBy { it.title.lowercase() }

    fun load(p: Profile): Login {
        if (!p.remember || p.auth != "account") return Login()
        val encoded = prefs.getString("secret.${p.id}", null) ?: return Login()
        val bytes = Base64.decode(encoded, Base64.NO_WRAP)
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.DECRYPT_MODE, key(create = false), GCMParameterSpec(128, bytes, 0, 12))
        cipher.updateAAD(p.binding().toByteArray())
        val plain = cipher.doFinal(bytes, 12, bytes.size - 12)
        return try {
            val v = JSONObject(plain.toString(Charsets.UTF_8))
            Login(v.getString("password"),
                v.optString("key").takeIf { it.isNotEmpty() }?.let { Base64.decode(it, Base64.NO_WRAP) },
                v.optString("passphrase"))
        } finally { plain.fill(0) }
    }

    fun save(p: Profile, login: Login) {
        val edit = prefs.edit().putString("mac.${p.id}", p.toJson().toString())
        if (!p.remember || p.auth != "account") {
            edit.remove("secret.${p.id}")
        } else {
            val obj = JSONObject().put("password", login.password)
            if (p.usesSsh && login.privateKey != null) {
                obj.put("key", Base64.encodeToString(login.privateKey, Base64.NO_WRAP))
                    .put("passphrase", login.passphrase)
            }
            val plain = obj.toString().toByteArray()
            try {
                val cipher = Cipher.getInstance("AES/GCM/NoPadding")
                cipher.init(Cipher.ENCRYPT_MODE, key(create = true))
                cipher.updateAAD(p.binding().toByteArray())
                check(cipher.iv.size == 12)
                edit.putString("secret.${p.id}", Base64.encodeToString(cipher.iv + cipher.doFinal(plain), Base64.NO_WRAP))
            } finally { plain.fill(0) }
        }
        edit.apply()
    }

    fun delete(id: String) { prefs.edit().remove("mac.$id").remove("secret.$id").apply() }
}
