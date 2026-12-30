package io.savehub.android

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import org.json.JSONObject
import java.security.KeyStore
import java.util.UUID
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

// open 只供測試替換 Android Keystore。
open class SessionStore(context: Context) {
  private val prefs = context.getSharedPreferences("installation", Context.MODE_PRIVATE)
  private val alias = "savehub-session"

  fun installationId(): String = prefs.getString("id", null) ?: UUID.randomUUID().toString().also {
    check(prefs.edit().putString("id", it).commit()) { "無法保存裝置識別碼" }
  }

  private fun key(): SecretKey {
    val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
    (store.getKey(alias, null) as? SecretKey)?.let { return it }
    val builder = KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
      .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
      .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
    return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore").run {
      init(builder.build())
      generateKey()
    }
  }

  // 伺服器網址也要驗證，避免把 refresh token 送往遭竄改的位址。
  open fun save(session: JSONObject) {
    val cipher = Cipher.getInstance("AES/GCM/NoPadding")
    cipher.init(Cipher.ENCRYPT_MODE, key())
    val payload = cipher.iv + cipher.doFinal(session.toString().toByteArray())
    check(prefs.edit().putString("session", Base64.encodeToString(payload, Base64.NO_WRAP)).commit()) {
      "無法保存登入資訊"
    }
  }

  open fun load(): JSONObject? {
    val encoded = prefs.getString("session", null) ?: return null
    val payload = Base64.decode(encoded, Base64.NO_WRAP)
    val cipher = Cipher.getInstance("AES/GCM/NoPadding")
    cipher.init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(128, payload, 0, 12))
    return JSONObject(String(cipher.doFinal(payload, 12, payload.size - 12), Charsets.UTF_8))
  }

  fun clear() {
    check(prefs.edit().remove("session").commit()) { "無法移除登入資訊" }
  }
}
