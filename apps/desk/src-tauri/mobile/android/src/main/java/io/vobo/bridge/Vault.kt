package io.vobo.bridge

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.AtomicFile
import java.io.File
import java.security.KeyStore
import java.security.SecureRandom
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

private const val STORE_KEY_ALIAS = "vobo.store"

internal fun readExistingDataKey(dir: File): ByteArray? = runCatching {
    val file = AtomicFile(dir.resolve("wrapped"))
    if (!file.baseFile.isFile) return null
    val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
    val existing = store.getKey(STORE_KEY_ALIAS, null) as? SecretKey ?: return null
    val data = file.readFully()
    if (data.size != 12 + 32 + 16) return null
    val cipher = Cipher.getInstance("AES/GCM/NoPadding")
    cipher.init(Cipher.DECRYPT_MODE, existing, GCMParameterSpec(128, data, 0, 12))
    cipher.doFinal(data, 12, data.size - 12)
}.getOrNull()

internal fun dataKey(dir: File): ByteArray {
    val file = AtomicFile(dir.resolve("wrapped"))
    val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
    val cipher = Cipher.getInstance("AES/GCM/NoPadding")
    val existing = store.getKey(STORE_KEY_ALIAS, null) as? SecretKey
    if (file.baseFile.exists()) {
        val data = file.readFully()
        require(data.size == 12 + 32 + 16)
        cipher.init(Cipher.DECRYPT_MODE, requireNotNull(existing), GCMParameterSpec(128, data, 0, 12))
        return cipher.doFinal(data, 12, data.size - 12)
    }
    check(!dir.resolve("lkg.json").exists() && !dir.resolve("config.json").exists())
    val wrapping = existing ?: KeyGenerator.getInstance("AES", "AndroidKeyStore").run {
        init(KeyGenParameterSpec.Builder(STORE_KEY_ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
            .setKeySize(256).setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE).build())
        generateKey()
    }
    cipher.init(Cipher.ENCRYPT_MODE, wrapping)
    val key = ByteArray(32).also { SecureRandom().nextBytes(it) }
    val stream = file.startWrite()
    try {
        stream.write(cipher.iv + cipher.doFinal(key))
        file.finishWrite(stream)
    } catch (e: Exception) {
        file.failWrite(stream)
        throw e
    }
    return key
}
