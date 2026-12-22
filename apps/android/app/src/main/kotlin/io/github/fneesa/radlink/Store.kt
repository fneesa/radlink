package io.github.fneesa.radlink

import android.annotation.TargetApi
import android.content.Context
import android.os.Build
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/** What the app remembers. */
class Store(context: Context) {
    private val prefs = context.applicationContext.getSharedPreferences("radlink", Context.MODE_PRIVATE)

    private fun set(key: String, value: String?) = prefs.edit().putString(key, value).apply()

    val server get() = prefs.getString("server", null)
    val device get() = prefs.getString("device", null)
    val serverName get() = prefs.getString("server_name", null)

    /** Without opening the token, which takes a while. */
    val joined get() = prefs.contains("token")

    /** Null also if the key that protects the token is gone; the device then has to join again. */
    val token: String?
        get() = prefs.getString("token", null)?.let { runCatching { Seal.open(it) }.getOrNull() }

    var group: String?
        get() = prefs.getString("group", null)
        set(v) = set("group", v)

    var ptt: PttChoice
        get() = PttChoice.parse(prefs.getString("ptt", null))
        set(v) = set("ptt", v.text())

    var tones: Boolean
        get() = prefs.getBoolean("tones", true)
        set(v) = prefs.edit().putBoolean("tones", v).apply()

    /** False after the user has turned RADLINK off; it then does not start with the phone. */
    var on: Boolean
        get() = prefs.getBoolean("on", true)
        set(v) = prefs.edit().putBoolean("on", v).apply()

    var updateChecked: Long
        get() = prefs.getLong("update_checked", 0)
        set(v) = prefs.edit().putLong("update_checked", v).apply()

    fun join(server: String, joined: Joined) {
        prefs.edit()
            .putString("server", server)
            .putString("server_name", joined.server)
            .putString("device", joined.device)
            .putString("token", Seal.close(joined.token))
            .remove("group")
            .putBoolean("on", true)
            .apply()
    }

    /** The button and the tones belong to the phone, not to the server. */
    fun forget() = prefs.edit().remove("server").remove("server_name").remove("device").remove("token").remove("group").apply()
}

/** Encrypts the token with a key that cannot leave the phone. Android 5 has no such keys. */
private object Seal {
    private const val NAME = "radlink-token"
    private const val PLAIN = "plain:"

    fun close(text: String): String {
        if (Build.VERSION.SDK_INT < 23) return PLAIN + text
        val c = Cipher.getInstance("AES/GCM/NoPadding").apply { init(Cipher.ENCRYPT_MODE, key()) }
        return Base64.encodeToString(c.iv + c.doFinal(text.toByteArray()), Base64.NO_WRAP)
    }

    fun open(sealed: String): String {
        if (sealed.startsWith(PLAIN)) return sealed.removePrefix(PLAIN)
        val b = Base64.decode(sealed, Base64.NO_WRAP)
        val c = Cipher.getInstance("AES/GCM/NoPadding")
        c.init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(128, b, 0, 12))
        return String(c.doFinal(b, 12, b.size - 12))
    }

    @TargetApi(23)
    private fun key(): SecretKey {
        val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (store.getKey(NAME, null) as? SecretKey)?.let { return it }
        val spec = KeyGenParameterSpec.Builder(NAME, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .build()
        return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore").run {
            init(spec)
            generateKey()
        }
    }
}
