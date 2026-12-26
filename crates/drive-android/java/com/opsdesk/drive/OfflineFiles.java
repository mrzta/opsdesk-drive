package com.opsdesk.drive;

import android.content.Context;
import android.content.Intent;
import android.net.Uri;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;

import org.json.JSONObject;

import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.security.KeyStore;

import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

/** Android Keystore storage and viewers for offline copies. */
public final class OfflineFiles {
    private static final String KEY_ALIAS = "opsdesk_drive_offline";
    private static final int CHUNK = 256 * 1024;
    private static final int TAG = 16;

    public static String handle(Context context, String request) {
        try {
            JSONObject in = new JSONObject(request);
            String result = "";
            switch (in.getString("op")) {
                case "dirs":
                    result = new JSONObject()
                            .put("store", new File(context.getNoBackupFilesDir(), "offline").getPath())
                            .put("cache", new File(context.getCacheDir(), "drive").getPath())
                            .toString();
                    break;
                case "seal":
                    try (InputStream input = new FileInputStream(in.getString("src"))) {
                        seal(input, new File(in.getString("src")).length(), in.getString("dst"), in.getString("aad"));
                    }
                    break;
                case "open":
                    try (FileOutputStream output = new FileOutputStream(in.getString("dst"))) {
                        unseal(in.getString("src"), output, in.getString("aad"));
                    }
                    break;
                case "sealText":
                    byte[] text = in.getString("text").getBytes("UTF-8");
                    seal(new ByteArrayInputStream(text), text.length, in.getString("dst"), in.getString("aad"));
                    break;
                case "openText":
                    ByteArrayOutputStream plain = new ByteArrayOutputStream();
                    unseal(in.getString("src"), plain, in.getString("aad"));
                    result = plain.toString("UTF-8");
                    break;
                case "view":
                    view(context, new File(in.getString("path")), in.getString("mime"));
                    break;
                default:
                    throw new IllegalArgumentException("unknown operation");
            }
            return new JSONObject().put("ok", result).toString();
        } catch (Exception e) {
            try {
                return new JSONObject().put("error", String.valueOf(e.getMessage())).toString();
            } catch (Exception impossible) {
                return "{\"error\":\"offline bridge failed\"}";
            }
        }
    }

    private static void view(Context context, File file, String mime) {
        try {
            Uri uri = OpsDeskDriveFiles.uriFor(context, file);
            Intent view = new Intent(Intent.ACTION_VIEW);
            view.setDataAndType(uri, mime);
            view.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
            Intent chooser = Intent.createChooser(view, "Open file");
            chooser.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_GRANT_READ_URI_PERMISSION);
            context.startActivity(chooser);
        } catch (Exception e) {
            throw new RuntimeException(e);
        }
    }

    private static void seal(InputStream input, long length, String path, String label) throws Exception {
        DataInputStream in = new DataInputStream(input);
        try (FileOutputStream file = new FileOutputStream(path);
                DataOutputStream out = new DataOutputStream(file)) {
            byte[] buffer = new byte[CHUNK];
            long remaining = length;
            long index = 0;
            boolean last;
            do {
                int size = (int) Math.min(remaining, CHUNK);
                in.readFully(buffer, 0, size);
                remaining -= size;
                last = remaining == 0;
                Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
                cipher.init(Cipher.ENCRYPT_MODE, key());
                cipher.updateAAD(aad(label, index++, last));
                byte[] sealed = cipher.doFinal(buffer, 0, size);
                out.writeBoolean(last);
                out.write(cipher.getIV());
                out.writeInt(sealed.length);
                out.write(sealed);
            } while (!last);
            out.flush();
            file.getFD().sync();
        }
    }

    private static void unseal(String path, OutputStream out, String label) throws Exception {
        try (DataInputStream in = new DataInputStream(new FileInputStream(path))) {
            long index = 0;
            boolean last;
            do {
                last = in.readBoolean();
                byte[] iv = new byte[12];
                in.readFully(iv);
                int size = in.readInt();
                if (size < TAG || size > CHUNK + TAG) throw new IOException("damaged offline copy");
                byte[] sealed = new byte[size];
                in.readFully(sealed);
                Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
                cipher.init(Cipher.DECRYPT_MODE, key(), new GCMParameterSpec(TAG * 8, iv));
                cipher.updateAAD(aad(label, index++, last));
                out.write(cipher.doFinal(sealed));
            } while (!last);
            if (in.read() != -1) throw new IOException("damaged offline copy");
        }
    }

    private static byte[] aad(String label, long index, boolean last) throws Exception {
        return (label + "|" + index + "|" + last).getBytes("UTF-8");
    }

    private static synchronized SecretKey key() throws Exception {
        KeyStore store = KeyStore.getInstance("AndroidKeyStore");
        store.load(null);
        if (store.containsAlias(KEY_ALIAS)) return (SecretKey) store.getKey(KEY_ALIAS, null);
        KeyGenerator generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore");
        generator.init(new KeyGenParameterSpec.Builder(KEY_ALIAS,
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(256)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .build());
        return generator.generateKey();
    }
}
