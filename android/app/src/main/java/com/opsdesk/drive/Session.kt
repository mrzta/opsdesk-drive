package com.opsdesk.drive

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import com.opsdesk.drive.ffi.DriveClient
import java.io.File
import java.io.IOException
import java.lang.ref.WeakReference
import java.nio.ByteBuffer
import java.security.KeyStore
import java.util.Base64
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import org.json.JSONObject

/** Reaches the vault, so it is only written to disk sealed. Kept out of logs by [toString]. */
class Session(val server: String, val token: String, val kek: String) {
    override fun toString() = "Session"

    /**
     * Remembers how new the server has been, to notice when it shows an older copy. That stays after
     * signing out, which a server can bring about. It is sealed with a key from the vault.
     *
     * The app and its background work get the same one while it is in use: each new one fetches the whole
     * list and opens every name in it again. So nobody closes it; it goes when the last one lets go of it.
     */
    fun connect(context: Context): DriveClient = synchronized(Session) {
        open?.takeIf { it.first == listOf(server, token, kek) }?.second?.get()?.let { return it }
        DriveClient.fromSession(server, token, kek).also {
            it.rememberHistoryIn(File(context.filesDir, "history").path)
            open = listOf(server, token, kek) to WeakReference(it)
        }
    }

    /** In the clear, so only to be sealed as a whole. */
    fun json() = JSONObject().put("server", server).put("token", token).put("kek", kek).toString()

    fun sealed(): JSONObject = JSONObject()
        .put("server", server)
        .put("token", Sealed.seal(token))
        .put("kek", Sealed.seal(kek))
        .put("android_encrypted", true)

    companion object {
        /** Held loosely, so that a locked app keeps nothing of the vault in memory because of this. */
        private var open: Pair<List<String>, WeakReference<DriveClient>>? = null

        fun from(json: JSONObject) = Session(json.getString("server"), json.getString("token"), json.getString("kek"))

        fun fromSealed(json: JSONObject) =
            Session(json.getString("server"), Sealed.open(json.getString("token")), Sealed.open(json.getString("kek")))
    }
}

/**
 * The session and the last server and email, in the files that earlier versions of the app wrote, so
 * that an update leaves people signed in.
 */
class SessionStore(context: Context) {
    private val files: File = context.filesDir
    private val cache: File = context.cacheDir
    private val sessionFile = File(files, "session.json")
    private val rememberedFile = File(files, "ui.json")

    /** Uses the Keystore, so not for the main thread. */
    fun load(): Session? = runCatching {
        val saved = JSONObject(sessionFile.readText())
        if (!saved.optBoolean("android_encrypted")) return null
        Session.fromSealed(saved)
    }.getOrNull()

    fun save(session: Session) = sessionFile.replaceWith(session.sealed().toString())

    /** For when the app lock holds the only copy. */
    fun forget() {
        sessionFile.delete()
    }

    /** Forget the session and every decrypted copy. */
    fun clear() {
        sessionFile.delete()
        cache.listFiles()?.forEach { it.deleteRecursively() }
    }

    /**
     * For signing out: nothing about the drive stays on the phone. The server's address does, and the sealed
     * notes about how new the server was, which protect the next sign-in.
     */
    fun clearAll(alsoIn: File) {
        clear()
        val stays = setOf("history", rememberedFile.name, "profileInstalled")
        listOf(files, alsoIn).flatMap { it.listFiles()?.asList().orEmpty() }
            .filter { it.name !in stays }.forEach { it.deleteRecursively() }
        remember(server, "")
    }

    val server: String get() = remembered().optString("server")
    val email: String get() = remembered().optString("email")

    fun remember(server: String, email: String) {
        // Losing this only means typing it again.
        runCatching { rememberedFile.replaceWith(remembered().put("server", server).put("email", email).toString()) }
    }

    private fun remembered() =
        runCatching { JSONObject(rememberedFile.readText()) }.getOrDefault(JSONObject())
}

/** In one step, so that being stopped halfway leaves the old file. */
fun File.replaceWith(text: String) {
    val next = File("$path.tmp")
    next.outputStream().use {
        it.write(text.toByteArray())
        it.fd.sync()
    }
    if (!next.renameTo(this)) throw IOException("could not replace a file")
}

/** Seals short secrets with a key that never leaves the phone's Keystore. */
private object Sealed {
    private const val ALIAS = "opsdesk_drive_session"
    private const val CIPHER = "AES/GCM/NoPadding"

    fun seal(plain: String): String {
        val cipher = Cipher.getInstance(CIPHER).apply { init(Cipher.ENCRYPT_MODE, key()) }
        val sealed = cipher.doFinal(plain.toByteArray())
        val packet = ByteBuffer.allocate(4 + cipher.iv.size + sealed.size)
        packet.putInt(cipher.iv.size).put(cipher.iv).put(sealed)
        return Base64.getEncoder().encodeToString(packet.array())
    }

    fun open(encoded: String): String {
        val packet = ByteBuffer.wrap(Base64.getDecoder().decode(encoded))
        val ivLength = packet.int
        if (ivLength !in 12..1024 || packet.remaining() < ivLength + 16) throw IOException("invalid sealed secret")
        val iv = ByteArray(ivLength).also(packet::get)
        val sealed = ByteArray(packet.remaining()).also(packet::get)
        val cipher = Cipher.getInstance(CIPHER)
        cipher.init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(128, iv))
        return String(cipher.doFinal(sealed))
    }

    @Synchronized
    private fun key(): SecretKey {
        val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (store.getKey(ALIAS, null) as SecretKey?)?.let { return it }
        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        generator.init(
            KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .build()
        )
        return generator.generateKey()
    }
}
