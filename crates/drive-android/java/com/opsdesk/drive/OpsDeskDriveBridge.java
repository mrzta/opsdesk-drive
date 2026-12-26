package com.opsdesk.drive;

import android.app.NativeActivity;
import android.content.Context;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.os.Bundle;
import android.provider.OpenableColumns;
import android.webkit.MimeTypeMap;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;

import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.nio.ByteBuffer;
import java.security.KeyStore;
import java.util.Base64;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

public final class OpsDeskDriveBridge extends NativeActivity {
    private static final String KEY_ALIAS = "opsdesk_drive_session";
    private static final int PICK_FILE = 6001;
    private static Context appContext;
    private static OpsDeskDriveBridge appActivity;

    static {
        System.loadLibrary("drive_android");
    }

    public static native void nativeFilePicked(String path);

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        appContext = getApplicationContext();
        appActivity = this;
    }

    public static void pickFile(String unused) {
        Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
        intent.addCategory(Intent.CATEGORY_OPENABLE);
        intent.setType("*/*");
        appActivity.startActivityForResult(intent, PICK_FILE);
    }

    @Override
    protected void onActivityResult(int request, int result, Intent data) {
        if (request == PICK_FILE && result == RESULT_OK && data != null && data.getData() != null) {
            Uri uri = data.getData();
            try (InputStream input = getContentResolver().openInputStream(uri)) {
                String name = "picked-file";
                try (Cursor cursor = getContentResolver().query(uri, null, null, null, null)) {
                    if (cursor != null && cursor.moveToFirst()) {
                        int index = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME);
                        if (index >= 0) name = cursor.getString(index);
                    }
                }
                File out = new File(getCacheDir(), name);
                try (FileOutputStream output = new FileOutputStream(out)) {
                    byte[] buffer = new byte[65536];
                    int read;
                    while ((read = input.read(buffer)) >= 0) output.write(buffer, 0, read);
                }
                nativeFilePicked(out.getAbsolutePath());
            } catch (Exception ignored) {
            }
        }
    }

    public static void openFile(String path) {
        try {
            File file = new File(path);
            Uri uri = androidx.core.content.FileProvider.getUriForFile(
                    appContext, appContext.getPackageName() + ".fileprovider", file);
            Intent view = new Intent(Intent.ACTION_VIEW);
            view.setDataAndType(uri, getMimeType(path));
            view.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
            appContext.startActivity(Intent.createChooser(view, "Open file"));
        } catch (Exception ignored) {
        }
    }

    public static void shareText(String text) {
        Intent share = new Intent(Intent.ACTION_SEND);
        share.setType("text/plain");
        share.putExtra(Intent.EXTRA_TEXT, text);
        appContext.startActivity(Intent.createChooser(share, "Share link"));
    }

    private static String getMimeType(String path) {
        String extension = MimeTypeMap.getFileExtensionFromUrl(path);
        String mime = MimeTypeMap.getSingleton().getMimeTypeFromExtension(extension);
        return mime == null ? "application/octet-stream" : mime;
    }

    public static String encryptSecret(String plain) throws Exception {
        Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
        cipher.init(Cipher.ENCRYPT_MODE, keystoreKey());
        byte[] iv = cipher.getIV();
        byte[] ciphertext = cipher.doFinal(plain.getBytes("UTF-8"));
        ByteBuffer packet = ByteBuffer.allocate(4 + iv.length + ciphertext.length);
        packet.putInt(iv.length).put(iv).put(ciphertext);
        return Base64.getEncoder().encodeToString(packet.array());
    }

    public static String decryptSecret(String encoded) throws Exception {
        byte[] packet = Base64.getDecoder().decode(encoded);
        ByteBuffer buffer = ByteBuffer.wrap(packet);
        int ivLength = buffer.getInt();
        byte[] iv = new byte[ivLength];
        buffer.get(iv);
        byte[] ciphertext = new byte[buffer.remaining()];
        buffer.get(ciphertext);
        Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
        cipher.init(Cipher.DECRYPT_MODE, keystoreKey(), new GCMParameterSpec(128, iv));
        return new String(cipher.doFinal(ciphertext), "UTF-8");
    }

    private static SecretKey keystoreKey() throws Exception {
        KeyStore store = KeyStore.getInstance("AndroidKeyStore");
        store.load(null);
        if (store.containsAlias(KEY_ALIAS)) return (SecretKey) store.getKey(KEY_ALIAS, null);
        KeyGenerator generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore");
        generator.init(new KeyGenParameterSpec.Builder(KEY_ALIAS,
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setUserAuthenticationRequired(false)
                .build());
        return generator.generateKey();
    }
}
