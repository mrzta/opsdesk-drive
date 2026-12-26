package com.opsdesk.drive;

import android.app.Activity;
import android.hardware.biometrics.BiometricManager.Authenticators;
import android.hardware.biometrics.BiometricPrompt;
import android.os.Build;
import android.os.CancellationSignal;
import android.os.SystemClock;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.view.WindowManager;

import java.security.KeyStore;
import java.util.Arrays;
import java.util.Base64;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

/** The Android-only parts of the app lock; policy lives in app_lock.rs. */
final class AppLock {
    private static final String KEY_ALIAS = "opsdesk_drive_lock";
    private static final int IV_LENGTH = 12;
    private static volatile Activity activity;
    static boolean picking;

    private static native void nativeResult(String data, String error);
    private static native void nativeVisibility(boolean visible, boolean picking, long now);

    static void onCreate(Activity created) {
        activity = created;
        // Keeps file names out of screenshots and the list of recent apps. Not on the emulator, where
        // it would only turn the pictures our tests take black.
        if (!Build.HARDWARE.equals("ranchu")) {
            created.getWindow().addFlags(WindowManager.LayoutParams.FLAG_SECURE);
        }
    }

    static void onStart() {
        picking = false;
        nativeVisibility(true, false, SystemClock.elapsedRealtime());
    }

    static void onStop() {
        nativeVisibility(false, picking, SystemClock.elapsedRealtime());
    }

    static String call(String op, String arg) {
        try {
            switch (op) {
                case "dir":
                    return activity.getFilesDir().getAbsolutePath();
                case "available":
                    return available() ? "yes" : "";
                case "forget":
                    keyStore().deleteEntry(KEY_ALIAS);
                    return "";
                default:
                    authenticate(op.equals("seal"), arg);
                    return "";
            }
        } catch (Exception e) {
            if (op.equals("seal") || op.equals("open")) {
                nativeResult("", "Could not use the lock key. If the screen lock changed, sign out and sign in again.");
            }
            return "";
        }
    }

    private static boolean available() {
        if (Build.VERSION.SDK_INT < 30) return false;
        android.hardware.biometrics.BiometricManager manager =
                activity.getSystemService(android.hardware.biometrics.BiometricManager.class);
        return manager != null && manager.canAuthenticate(
                Authenticators.BIOMETRIC_STRONG | Authenticators.DEVICE_CREDENTIAL)
                == android.hardware.biometrics.BiometricManager.BIOMETRIC_SUCCESS;
    }

    private static void authenticate(boolean seal, String input) throws Exception {
        Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
        final byte[] data;
        if (seal) {
            cipher.init(Cipher.ENCRYPT_MODE, newKey());
            data = input.getBytes("UTF-8");
        } else {
            byte[] packet = Base64.getDecoder().decode(input);
            SecretKey key = (SecretKey) keyStore().getKey(KEY_ALIAS, null);
            cipher.init(Cipher.DECRYPT_MODE, key, new GCMParameterSpec(128, packet, 0, IV_LENGTH));
            data = Arrays.copyOfRange(packet, IV_LENGTH, packet.length);
        }
        final Activity host = activity;
        host.runOnUiThread(() -> {
            try {
                new BiometricPrompt.Builder(host)
                        .setTitle(seal ? "Confirm it's you" : "Unlock OpsDesk Drive")
                        .setAllowedAuthenticators(Authenticators.BIOMETRIC_STRONG
                                | Authenticators.DEVICE_CREDENTIAL)
                        .build()
                        .authenticate(new BiometricPrompt.CryptoObject(cipher),
                                new CancellationSignal(), host.getMainExecutor(), callback(seal, data));
            } catch (Exception e) {
                nativeResult("", "Could not show the unlock prompt.");
            }
        });
    }

    private static BiometricPrompt.AuthenticationCallback callback(boolean seal, byte[] data) {
        return new BiometricPrompt.AuthenticationCallback() {
            @Override
            public void onAuthenticationSucceeded(BiometricPrompt.AuthenticationResult result) {
                try {
                    Cipher cipher = result.getCryptoObject().getCipher();
                    byte[] output = cipher.doFinal(data);
                    if (seal) {
                        byte[] iv = cipher.getIV();
                        byte[] packet = Arrays.copyOf(iv, iv.length + output.length);
                        System.arraycopy(output, 0, packet, iv.length, output.length);
                        nativeResult(Base64.getEncoder().encodeToString(packet), "");
                        Arrays.fill(data, (byte) 0);
                    } else {
                        nativeResult(new String(output, "UTF-8"), "");
                        Arrays.fill(output, (byte) 0);
                    }
                } catch (Exception e) {
                    nativeResult("", "The saved session could not be unlocked.");
                }
            }

            @Override
            public void onAuthenticationError(int code, CharSequence message) {
                nativeResult("", "Not unlocked: " + message);
            }
        };
    }

    private static KeyStore keyStore() throws Exception {
        KeyStore store = KeyStore.getInstance("AndroidKeyStore");
        store.load(null);
        return store;
    }

    private static SecretKey newKey() throws Exception {
        KeyGenerator generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore");
        generator.init(new KeyGenParameterSpec.Builder(KEY_ALIAS,
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .setUserAuthenticationRequired(true)
                .setUserAuthenticationParameters(0,
                        KeyProperties.AUTH_BIOMETRIC_STRONG | KeyProperties.AUTH_DEVICE_CREDENTIAL)
                .build());
        return generator.generateKey();
    }
}
