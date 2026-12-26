package com.opsdesk.drive;

import android.app.NativeActivity;
import android.content.ClipData;
import android.content.Context;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.os.Bundle;
import android.provider.OpenableColumns;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Log;

import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.ByteBuffer;
import java.security.KeyStore;
import java.util.Base64;
import java.util.UUID;
import java.util.concurrent.ConcurrentLinkedQueue;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

public final class OpsDeskDriveBridge extends NativeActivity {
    private static final String TAG = "OpsDeskDrive";
    private static final String KEY_ALIAS = "opsdesk_drive_session";
    private static final int PICK_FILE = 6001;
    private static final ConcurrentLinkedQueue<String> picked = new ConcurrentLinkedQueue<>();
    private static volatile OpsDeskDriveBridge activity;
    private static volatile boolean pickingAllowed;
    private static volatile Context appContext;

    @Override
    protected void onCreate(Bundle state) {
        AppLock.onCreate(this);
        // Plaintext copies left by an earlier run are of no further use.
        if (activity == null) delete(new File(getCacheDir(), "picked"));
        // Set first: super.onCreate starts the Rust thread, which may call straight back.
        activity = this;
        appContext = getApplicationContext();
        super.onCreate(state);
    }

    private static volatile boolean askedToNotify;

    public static String transferNotice(String text) {
        OpsDeskDriveBridge shown = activity;
        // Asked when there is something to tell, not before the person has even signed in.
        if (!askedToNotify && !text.isEmpty() && shown != null && android.os.Build.VERSION.SDK_INT >= 33) {
            askedToNotify = true;
            shown.runOnUiThread(() ->
                shown.requestPermissions(new String[] {"android.permission.POST_NOTIFICATIONS"}, 6002));
        }
        TransferService.show(appContext, text);
        return "";
    }

    @Override
    protected void onStart() {
        super.onStart();
        AppLock.onStart();
    }

    @Override
    protected void onStop() {
        AppLock.onStop();
        super.onStop();
    }

    // Each method below takes and returns a string, so that Rust needs one way to call them. For
    // actions, an empty answer means success.

    public static String pickFile(String unused) {
        pickingAllowed = true;
        AppLock.picking = true;
        Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
        intent.addCategory(Intent.CATEGORY_OPENABLE);
        intent.setType("*/*");
        activity.startActivityForResult(intent, PICK_FILE);
        return "";
    }

    /** Polled by Rust: finished copies, one per line. "?" stands for a file that could not be read. */
    public static String takePicked(String unused) {
        StringBuilder all = new StringBuilder();
        for (String path = picked.poll(); path != null; path = picked.poll()) {
            if (all.length() > 0) all.append('\n');
            all.append(path);
        }
        return all.toString();
    }

    public static String photoBackup(String command) {
        return PhotoBackupJob.command(activity, command);
    }

    @Override
    protected void onActivityResult(int request, int result, Intent data) {
        super.onActivityResult(request, result, data);
        if (request == PICK_FILE && result == RESULT_OK && data != null && data.getData() != null) {
            Uri uri = data.getData();
            Context context = getApplicationContext();
            // A large or cloud-backed file takes a while, so not on the UI thread.
            new Thread(() -> copyPicked(context, uri)).start();
        }
    }

    private static void copyPicked(Context context, Uri uri) {
        synchronized (OpsDeskDriveBridge.class) {
            if (!pickingAllowed) return;
            // Its own folder, so that a file name can never replace anything else in the cache.
            File folder = new File(new File(context.getCacheDir(), "picked"), UUID.randomUUID().toString());
            try (InputStream input = context.getContentResolver().openInputStream(uri)) {
                String name = null;
                try (Cursor cursor = context.getContentResolver().query(uri, null, null, null, null)) {
                    if (cursor != null && cursor.moveToFirst()) {
                        int index = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME);
                        if (index >= 0) name = cursor.getString(index);
                    }
                }
                // The name comes from another app and must stay a single path component.
                if (name != null) name = name.replaceAll("[/\\p{Cntrl}]", "_");
                if (name == null || name.isEmpty() || name.equals(".") || name.equals("..")) name = "picked-file";
                if (!folder.mkdirs()) throw new java.io.IOException("no folder");
                File out = new File(folder, name);
                try (OutputStream output = new FileOutputStream(out)) {
                    byte[] buffer = new byte[65536];
                    int read;
                    while ((read = input.read(buffer)) >= 0) output.write(buffer, 0, read);
                }
                picked.add(out.getAbsolutePath());
            } catch (Exception e) {
                // A partial copy must not be uploaded. The message may hold the file name, so it is not logged.
                delete(folder);
                picked.add("?");
                Log.w(TAG, "could not read the picked file: " + e.getClass().getSimpleName());
            }
        }
    }

    public static String clearSession(String unused) {
        synchronized (OpsDeskDriveBridge.class) {
            pickingAllowed = false;
            if (activity != null) delete(new File(activity.getCacheDir(), "picked"));
        }
        picked.clear();
        return "";
    }

    private static void delete(File file) {
        File[] children = file.listFiles();
        if (children != null) {
            for (File child : children) delete(child);
        }
        file.delete();
    }

    public static String openFile(String path) {
        try {
            Uri uri = OpsDeskDriveFiles.uriFor(activity, new File(path));
            Intent view = new Intent(Intent.ACTION_VIEW);
            view.setDataAndType(uri, OpsDeskDriveFiles.mimeType(path));
            view.setClipData(ClipData.newRawUri(null, uri));
            view.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
            activity.startActivity(Intent.createChooser(view, "Open file"));
            return "";
        } catch (Exception e) {
            Log.w(TAG, "could not open a file: " + e.getClass().getSimpleName());
            return "failed";
        }
    }

    public static String shareText(String text) {
        Intent share = new Intent(Intent.ACTION_SEND);
        share.setType("text/plain");
        share.putExtra(Intent.EXTRA_TEXT, text);
        activity.startActivity(Intent.createChooser(share, "Share"));
        return "";
    }

    public static String copyText(String text) {
        try {
            if (appContext == null) return "failed";
            android.content.ClipboardManager clipboard = (android.content.ClipboardManager)
                appContext.getSystemService(Context.CLIPBOARD_SERVICE);
            if (clipboard == null) return "failed";
            clipboard.setPrimaryClip(ClipData.newPlainText("OpsDesk Drive link", text));
            return "";
        } catch (Exception e) {
            Log.w(TAG, "could not copy the link: " + e.getClass().getSimpleName());
            return "failed";
        }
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
        if (packet.length < 4) throw new java.io.IOException("invalid sealed secret");
        int ivLength = buffer.getInt();
        if (ivLength < 12 || ivLength > 1024 || packet.length - 4 < ivLength + 16) {
            throw new java.io.IOException("invalid sealed secret");
        }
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
