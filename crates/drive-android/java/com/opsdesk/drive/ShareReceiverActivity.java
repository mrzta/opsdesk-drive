package com.opsdesk.drive;

import android.app.Activity;
import android.content.ClipData;
import android.content.ContentResolver;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.os.Bundle;
import android.os.Parcelable;
import android.provider.OpenableColumns;
import android.view.Gravity;
import android.webkit.MimeTypeMap;
import android.widget.LinearLayout;
import android.widget.ProgressBar;
import android.widget.TextView;
import android.widget.Toast;

import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.util.ArrayList;
import java.util.UUID;

/** Copies share-sheet streams before their permission expires, then starts the Rust app. */
public final class ShareReceiverActivity extends Activity {
    private static final long STALE_PARTIAL_MS = 24L * 60 * 60 * 1000;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        setFinishOnTouchOutside(false);
        if (state != null) {
            Toast.makeText(this, "Sharing was interrupted. Please share again.", Toast.LENGTH_LONG).show();
            finish();
            return;
        }
        ArrayList<Uri> uris = sharedUris(getIntent());
        if (uris.isEmpty()) {
            Toast.makeText(this, "Nothing to upload: only files can be shared.", Toast.LENGTH_LONG).show();
            finish();
            return;
        }
        showWaiting();
        new Thread(() -> done(stage(uris), uris.size())).start();
    }

    @Override
    public void onBackPressed() {
    }

    @SuppressWarnings("deprecation")
    private static ArrayList<Uri> sharedUris(Intent intent) {
        ArrayList<Uri> uris = new ArrayList<>();
        if (Intent.ACTION_SEND.equals(intent.getAction())) {
            Parcelable stream = intent.getParcelableExtra(Intent.EXTRA_STREAM);
            if (stream instanceof Uri) uris.add((Uri) stream);
        } else if (Intent.ACTION_SEND_MULTIPLE.equals(intent.getAction())) {
            ArrayList<Parcelable> streams = intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM);
            if (streams != null) for (Parcelable stream : streams)
                if (stream instanceof Uri) uris.add((Uri) stream);
        }
        ClipData clip = intent.getClipData();
        if (uris.isEmpty() && clip != null)
            for (int i = 0; i < clip.getItemCount(); i++) {
                Uri uri = clip.getItemAt(i).getUri();
                if (uri != null) uris.add(uri);
            }
        return uris;
    }

    private void showWaiting() {
        LinearLayout layout = new LinearLayout(this);
        layout.setOrientation(LinearLayout.VERTICAL);
        layout.setGravity(Gravity.CENTER);
        int padding = (int) (24 * getResources().getDisplayMetrics().density);
        layout.setPadding(padding, padding, padding, padding);
        layout.addView(new ProgressBar(this));
        TextView text = new TextView(this);
        text.setText("Preparing files for OpsDesk Drive…");
        layout.addView(text);
        setContentView(layout);
    }

    private int stage(ArrayList<Uri> uris) {
        File root = new File(getNoBackupFilesDir(), "shared-uploads");
        if (!root.isDirectory() && !root.mkdirs()) return 0;
        removeStalePartials(root);
        String batchId = System.currentTimeMillis() + "-" + UUID.randomUUID();
        File partial = new File(root, batchId + ".partial");
        if (!partial.mkdirs()) return 0;
        int copied = 0;
        for (Uri uri : uris) {
            File data = new File(partial, copied + ".data");
            File meta = new File(partial, copied + ".meta");
            try {
                String scheme = uri.getScheme();
                String authority = uri.getAuthority();
                if (!ContentResolver.SCHEME_CONTENT.equals(scheme) || authority == null
                        || authority.substring(authority.lastIndexOf('@') + 1).startsWith(getPackageName()))
                    continue;
                String mime = getContentResolver().getType(uri);
                String name = displayName(uri, mime);
                if (mime == null || mime.contains("*")) mime = mimeFromName(name);
                try (InputStream input = getContentResolver().openInputStream(uri)) {
                    if (input == null) throw new IOException("no stream");
                    try (FileOutputStream output = new FileOutputStream(data)) {
                        byte[] buffer = new byte[65536];
                        int read;
                        while ((read = input.read(buffer)) >= 0) output.write(buffer, 0, read);
                        output.getFD().sync();
                    }
                }
                try (FileOutputStream output = new FileOutputStream(meta)) {
                    output.write((mime + "\n" + name).getBytes("UTF-8"));
                    output.getFD().sync();
                }
                copied++;
            } catch (Exception e) {
                data.delete();
                meta.delete();
            }
        }
        if (copied == 0 || !partial.renameTo(new File(root, batchId))) {
            remove(partial);
            return 0;
        }
        return copied;
    }

    private String displayName(Uri uri, String mime) {
        String name = null;
        try (Cursor cursor = getContentResolver().query(uri,
                new String[] {OpenableColumns.DISPLAY_NAME}, null, null, null)) {
            if (cursor != null && cursor.moveToFirst() && !cursor.isNull(0)) name = cursor.getString(0);
        } catch (Exception ignored) {
        }
        if (name == null || name.trim().isEmpty()) {
            name = uri.getLastPathSegment();
            String extension = mime == null ? null
                    : MimeTypeMap.getSingleton().getExtensionFromMimeType(mime);
            if (name != null && extension != null && name.indexOf('.') < 0) name += "." + extension;
        }
        StringBuilder safe = new StringBuilder();
        for (int i = 0; name != null && i < name.length(); i++) {
            char c = name.charAt(i);
            safe.append(c == '/' || c == '\\' || Character.isISOControl(c) ? '_' : c);
        }
        String result = safe.toString().trim();
        if (result.isEmpty() || result.equals(".") || result.equals("..")) return "shared-file";
        return result;
    }

    private static String mimeFromName(String name) {
        String extension = name.substring(name.lastIndexOf('.') + 1).toLowerCase(java.util.Locale.ROOT);
        String mime = MimeTypeMap.getSingleton().getMimeTypeFromExtension(extension);
        return mime == null ? "application/octet-stream" : mime;
    }

    private void done(int copied, int total) {
        runOnUiThread(() -> {
            if (copied < total) {
                Toast.makeText(this, (total - copied) + " of " + total
                        + " files could not be copied. Please share them again.", Toast.LENGTH_LONG).show();
            }
            if (copied > 0) {
                Intent launch = new Intent(this, OpsDeskDriveBridge.class);
                launch.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_CLEAR_TOP);
                startActivity(launch);
            }
            finish();
        });
    }

    private static void removeStalePartials(File root) {
        File[] batches = root.listFiles();
        if (batches == null) return;
        for (File batch : batches)
            if (batch.getName().endsWith(".partial")
                    && System.currentTimeMillis() - batch.lastModified() > STALE_PARTIAL_MS)
                remove(batch);
    }

    private static void remove(File batch) {
        File[] files = batch.listFiles();
        if (files != null) for (File file : files) file.delete();
        batch.delete();
    }
}
