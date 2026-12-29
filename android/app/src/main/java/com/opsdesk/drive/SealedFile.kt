package com.opsdesk.drive

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/** Files on this phone, encrypted with a key that never leaves it. */
object SealedFile {
    private const val ALIAS = "opsdesk_drive_offline"
    private const val CIPHER = "AES/GCM/NoPadding"
    private const val PIECE = 256 * 1024
    private const val TAG = 16

    /** In pieces, each bound to its place, so that none can be swapped, dropped or added. */
    fun seal(input: InputStream, length: Long, to: File, label: String) {
        to.parentFile?.mkdirs()
        val next = File(to.path + ".tmp")
        next.outputStream().use { file ->
            val from = DataInputStream(input)
            val out = DataOutputStream(file)
            val piece = ByteArray(PIECE)
            var left = length
            var at = 0L
            do {
                val size = minOf(left, PIECE.toLong()).toInt()
                from.readFully(piece, 0, size)
                left -= size
                val last = left == 0L
                val cipher = Cipher.getInstance(CIPHER).apply { init(Cipher.ENCRYPT_MODE, key()) }
                cipher.updateAAD("$label|${at++}|$last".toByteArray())
                val sealed = cipher.doFinal(piece, 0, size)
                out.writeBoolean(last)
                out.write(cipher.iv)
                out.writeInt(sealed.size)
                out.write(sealed)
            } while (!last)
            out.flush()
            file.fd.sync()
        }
        if (!next.renameTo(to)) throw IOException("could not store a file")
    }

    fun open(from: File, out: OutputStream, label: String) {
        DataInputStream(from.inputStream().buffered()).use { input ->
            var at = 0L
            do {
                val last = input.readBoolean()
                val iv = ByteArray(12).also(input::readFully)
                val size = input.readInt()
                if (size !in TAG..PIECE + TAG) throw IOException("damaged offline copy")
                val sealed = ByteArray(size).also(input::readFully)
                val cipher = Cipher.getInstance(CIPHER)
                cipher.init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(TAG * 8, iv))
                cipher.updateAAD("$label|${at++}|$last".toByteArray())
                out.write(cipher.doFinal(sealed))
            } while (!last)
            if (input.read() != -1) throw IOException("damaged offline copy")
        }
    }

    // Two at once would each make a key, and what the first one sealed would be lost.
    @Synchronized
    private fun key(): SecretKey {
        val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (store.getKey(ALIAS, null) as SecretKey?)?.let { return it }
        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        generator.init(
            KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(256)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .build()
        )
        return generator.generateKey()
    }
}
