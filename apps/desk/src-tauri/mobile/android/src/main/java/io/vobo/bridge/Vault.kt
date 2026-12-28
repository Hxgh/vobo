package io.vobo.bridge

import android.util.AtomicFile
import java.io.File
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

private const val STORE_KEY_ALIAS = "vobo.store"

/**
 * Reads an existing legacy AndroidKeyStore-wrapped data key (if present) so
 * pre-existing VOBO\x01 encrypted files can migrate once to plain 0600 JSON.
 * Never creates new keystore entries.
 */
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
