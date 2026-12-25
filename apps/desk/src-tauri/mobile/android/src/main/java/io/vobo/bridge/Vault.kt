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

internal fun dataKey(dir: File): ByteArray {
    val alias = "vobo.store"
    val file = AtomicFile(dir.resolve("wrapped"))
    val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
    val cipher = Cipher.getInstance("AES/GCM/NoPadding")
    val existing = store.getKey(alias, null) as? SecretKey
    if (file.baseFile.exists()) {
        val data = file.readFully()
        require(data.size == 12 + 32 + 16)
        cipher.init(Cipher.DECRYPT_MODE, requireNotNull(existing), GCMParameterSpec(128, data, 0, 12))
        return cipher.doFinal(data, 12, data.size - 12)
    }
    check(!dir.resolve("lkg.json").exists() && !dir.resolve("config.json").exists())
    val wrapping = existing ?: KeyGenerator.getInstance("AES", "AndroidKeyStore").run {
        init(KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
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
