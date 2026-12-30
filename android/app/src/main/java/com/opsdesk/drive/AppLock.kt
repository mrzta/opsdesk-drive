package com.opsdesk.drive

import android.app.Activity
import android.content.Context
import android.hardware.biometrics.BiometricManager
import android.hardware.biometrics.BiometricManager.Authenticators
import android.hardware.biometrics.BiometricPrompt
import android.os.Build
import android.os.CancellationSignal
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import java.io.File
import java.io.IOException
import java.security.KeyStore
import java.util.Base64
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException
import kotlinx.coroutines.suspendCancellableCoroutine
import org.json.JSONObject

/**
 * Seals the session with a key that Android only hands out after a fingerprint, face or screen lock.
 * While the lock is on, this is the only copy of the session, except that photo backup and finding photos keep
 * their own while they are turned on: they work without anybody there. Those are sealed too, but open without a
 * fingerprint. So the lock keeps people out of the app, and is no protection against somebody who takes the
 * phone itself apart.
 */
class AppLock(private val context: Context) {
    private val file = File(context.filesDir, "lock.json")

    val on: Boolean get() = file.exists()

    val available: Boolean
        get() = Build.VERSION.SDK_INT >= 30 && context.getSystemService(BiometricManager::class.java)
            ?.canAuthenticate(ALLOWED) == BiometricManager.BIOMETRIC_SUCCESS

    /** Seconds that the app may be out of sight before it locks. */
    var timeout: Long
        get() = runCatching { read().getLong("timeout_secs") }.getOrDefault(0)
        set(value) {
            runCatching { write(read().put("timeout_secs", value)) }
        }

    suspend fun turnOn(activity: Activity, session: Session) {
        val cipher = Cipher.getInstance(CIPHER).apply { init(Cipher.ENCRYPT_MODE, newKey()) }
        val allowed = ask(activity, cipher, "Confirm it's you")
        val sealed = allowed.iv + allowed.doFinal(session.json().toByteArray())
        write(JSONObject().put("sealed", Base64.getEncoder().encodeToString(sealed)).put("timeout_secs", 0))
    }

    suspend fun open(activity: Activity): Session {
        val packet = Base64.getDecoder().decode(read().getString("sealed"))
        val cipher = Cipher.getInstance(CIPHER)
        cipher.init(Cipher.DECRYPT_MODE, store().getKey(ALIAS, null), GCMParameterSpec(128, packet, 0, IV))
        val allowed = ask(activity, cipher, "Unlock OpsDesk Drive")
        return Session.from(JSONObject(String(allowed.doFinal(packet, IV, packet.size - IV))))
    }

    fun forget() {
        file.delete()
        runCatching { store().deleteEntry(ALIAS) }
    }

    private suspend fun ask(activity: Activity, cipher: Cipher, title: String): Cipher =
        suspendCancellableCoroutine { waiting ->
            if (Build.VERSION.SDK_INT < 30) throw IOException("no app lock")
            val stop = CancellationSignal()
            waiting.invokeOnCancellation { stop.cancel() }
            val answer = object : BiometricPrompt.AuthenticationCallback() {
                override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
                    val allowed = result.cryptoObject?.cipher
                    if (!waiting.isActive) return
                    if (allowed != null) waiting.resume(allowed)
                    else waiting.resumeWithException(IOException("no key"))
                }

                override fun onAuthenticationError(code: Int, message: CharSequence) {
                    if (waiting.isActive) waiting.resumeWithException(NotUnlocked(message.toString()))
                }
            }
            BiometricPrompt.Builder(activity).setTitle(title).setAllowedAuthenticators(ALLOWED).build()
                .authenticate(BiometricPrompt.CryptoObject(cipher), stop, activity.mainExecutor, answer)
        }

    private fun read() = JSONObject(file.readText())

    private fun write(lock: JSONObject) = file.replaceWith(lock.toString())

    private fun store() = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }

    private fun newKey(): SecretKey {
        if (Build.VERSION.SDK_INT < 30) throw IOException("no app lock")
        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        generator.init(
            KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .setUserAuthenticationRequired(true)
                .setUserAuthenticationParameters(
                    0, KeyProperties.AUTH_BIOMETRIC_STRONG or KeyProperties.AUTH_DEVICE_CREDENTIAL,
                )
                .build()
        )
        return generator.generateKey()
    }

    class NotUnlocked(message: String) : IOException(message)

    private companion object {
        const val ALIAS = "opsdesk_drive_lock"
        const val CIPHER = "AES/GCM/NoPadding"
        const val IV = 12
        const val ALLOWED = Authenticators.BIOMETRIC_STRONG or Authenticators.DEVICE_CREDENTIAL
    }
}
