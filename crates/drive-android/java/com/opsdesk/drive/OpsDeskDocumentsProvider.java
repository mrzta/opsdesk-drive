package com.opsdesk.drive;

import android.database.Cursor;
import android.database.MatrixCursor;
import android.net.Uri;
import android.os.Bundle;
import android.os.CancellationSignal;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.ParcelFileDescriptor;
import android.provider.DocumentsContract;
import android.provider.DocumentsContract.Document;
import android.provider.DocumentsContract.Root;
import android.provider.DocumentsProvider;
import android.util.Log;
import android.webkit.MimeTypeMap;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileNotFoundException;
import java.io.IOException;
import java.util.Locale;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.atomic.AtomicBoolean;

/** Shows the drive in the system Files app. The work is done in Rust (src/documents.rs). */
public final class OpsDeskDocumentsProvider extends DocumentsProvider {
    private static final String TAG = "OpsDeskDocuments";
    private static final String AUTHORITY = "com.opsdesk.drive.documents";
    private static final String ROOT = "root";
    private static final String SIGNED_OUT = "Open OpsDesk Drive and sign in";

    private static final String[] ROOT_COLUMNS = {
        Root.COLUMN_ROOT_ID, Root.COLUMN_DOCUMENT_ID, Root.COLUMN_TITLE,
        Root.COLUMN_SUMMARY, Root.COLUMN_FLAGS, Root.COLUMN_ICON,
    };
    private static final String[] DOCUMENT_COLUMNS = {
        Document.COLUMN_DOCUMENT_ID, Document.COLUMN_DISPLAY_NAME, Document.COLUMN_MIME_TYPE,
        Document.COLUMN_SIZE, Document.COLUMN_LAST_MODIFIED, Document.COLUMN_FLAGS,
        Document.COLUMN_SUMMARY,
    };

    static {
        System.loadLibrary("drive_android");
    }

    private static native String nativeCall(String request);

    private final ExecutorService retries = Executors.newSingleThreadExecutor();
    private final AtomicBoolean retrying = new AtomicBoolean();
    private Handler writes;

    @Override
    public boolean onCreate() {
        // Close callbacks upload, so they must stay off the main thread.
        HandlerThread thread = new HandlerThread("opsdesk-documents");
        thread.start();
        writes = new Handler(thread.getLooper());
        return true;
    }

    @Override
    public Cursor queryRoots(String[] projection) {
        MatrixCursor cursor = new MatrixCursor(projection != null ? projection : ROOT_COLUMNS);
        cursor.newRow()
                .add(Root.COLUMN_ROOT_ID, ROOT)
                .add(Root.COLUMN_DOCUMENT_ID, ROOT)
                .add(Root.COLUMN_TITLE, "OpsDesk Drive")
                .add(Root.COLUMN_SUMMARY, sessionFile().exists() ? null : SIGNED_OUT)
                .add(Root.COLUMN_FLAGS, Root.FLAG_SUPPORTS_CREATE | Root.FLAG_SUPPORTS_IS_CHILD)
                .add(Root.COLUMN_ICON, android.R.drawable.ic_menu_save);
        return cursor;
    }

    @Override
    public Cursor queryDocument(String documentId, String[] projection)
            throws FileNotFoundException {
        MatrixCursor cursor = new MatrixCursor(projection != null ? projection : DOCUMENT_COLUMNS);
        addRow(cursor, call("get", "id", documentId));
        return cursor;
    }

    @Override
    public Cursor queryChildDocuments(String parentDocumentId, String[] projection,
            String sortOrder) throws FileNotFoundException {
        MatrixCursor cursor = new MatrixCursor(projection != null ? projection : DOCUMENT_COLUMNS);
        try {
            JSONArray docs = call("children", "parent", parentDocumentId).getJSONArray("docs");
            for (int i = 0; i < docs.length(); i++) {
                addRow(cursor, docs.getJSONObject(i));
            }
            retryUploads(parentDocumentId);
        } catch (FileNotFoundException | JSONException e) {
            // An empty folder would look like lost files, so say what went wrong.
            Bundle extras = new Bundle();
            extras.putString(DocumentsContract.EXTRA_ERROR, e.getMessage());
            cursor.setExtras(extras);
        }
        cursor.setNotificationUri(getContext().getContentResolver(), childrenUri(parentDocumentId));
        return cursor;
    }

    @Override
    public boolean isChildDocument(String parentDocumentId, String documentId) {
        try {
            return call("is_child", "parent", parentDocumentId, "id", documentId)
                    .optBoolean("child");
        } catch (FileNotFoundException e) {
            return false;
        }
    }

    @Override
    public ParcelFileDescriptor openDocument(String documentId, String mode,
            CancellationSignal signal) throws FileNotFoundException {
        if (mode.indexOf('w') < 0) {
            return openCopy(documentId);
        }
        File data = new File(path(call("edit", "id", documentId)));
        int flags = ParcelFileDescriptor.parseMode(mode);
        if (mode.equals("w")) {
            flags |= ParcelFileDescriptor.MODE_TRUNCATE;
        }
        try {
            return ParcelFileDescriptor.open(data, flags, writes,
                    error -> closed(documentId, error == null));
        } catch (IOException e) {
            closed(documentId, false);
            throw new FileNotFoundException(e.getMessage());
        }
    }

    /** Download to the cache, open, and unlink at once so no plaintext copy is left behind. */
    private ParcelFileDescriptor openCopy(String documentId) throws FileNotFoundException {
        File copy = new File(path(call("fetch", "id", documentId)));
        try {
            return ParcelFileDescriptor.open(copy, ParcelFileDescriptor.MODE_READ_ONLY);
        } finally {
            if (!copy.delete()) {
                Log.w(TAG, "could not delete a cached copy");
            }
        }
    }

    private void closed(String documentId, boolean ok) {
        try {
            call("close", "id", documentId, "ok", ok);
        } catch (FileNotFoundException e) {
            // The writer has gone; the file stays listed as waiting and is retried.
            Log.w(TAG, "upload failed: " + e.getMessage());
        }
        getContext().getContentResolver().notifyChange(
                DocumentsContract.buildDocumentUri(AUTHORITY, documentId), null);
        notifyAllFolders();
    }

    @Override
    public String createDocument(String parentDocumentId, String mimeType, String displayName)
            throws FileNotFoundException {
        JSONObject made = call("create", "parent", parentDocumentId, "mime", mimeType,
                "name", displayName);
        getContext().getContentResolver().notifyChange(childrenUri(parentDocumentId), null);
        return made.optString("id");
    }

    @Override
    public void deleteDocument(String documentId) throws FileNotFoundException {
        call("delete", "id", documentId);
        revokeDocumentPermission(documentId);
        notifyAllFolders();
    }

    private void retryUploads(String parentDocumentId) {
        if (!retrying.compareAndSet(false, true)) {
            return;
        }
        retries.execute(() -> {
            try {
                if (call("retry").optInt("uploaded") > 0) {
                    getContext().getContentResolver()
                            .notifyChange(childrenUri(parentDocumentId), null);
                }
            } catch (FileNotFoundException e) {
                Log.w(TAG, "retry failed: " + e.getMessage());
            } finally {
                retrying.set(false);
            }
        });
    }

    private static Uri childrenUri(String documentId) {
        return DocumentsContract.buildChildDocumentsUri(AUTHORITY, documentId);
    }

    /** The parent of a changed document is not known here, so refresh whatever is showing. */
    private void notifyAllFolders() {
        getContext().getContentResolver().notifyChange(
                Uri.parse("content://" + AUTHORITY + "/document"), null);
    }

    private File sessionFile() {
        return new File(getContext().getFilesDir(), "session.json");
    }

    /** Call Rust with the current session; {@code pairs} are extra request keys and values. */
    private JSONObject call(String op, Object... pairs) throws FileNotFoundException {
        File file = sessionFile();
        if (!file.exists()) {
            throw new FileNotFoundException(SIGNED_OUT);
        }
        JSONObject request = new JSONObject();
        try (FileInputStream input = new FileInputStream(file)) {
            byte[] raw = new byte[(int) file.length()];
            for (int at = 0; at < raw.length; ) {
                int read = input.read(raw, at, raw.length - at);
                if (read < 0) {
                    throw new IOException("short read");
                }
                at += read;
            }
            JSONObject session = new JSONObject(new String(raw, "UTF-8"));
            String token = session.getString("token");
            String kek = session.getString("kek");
            if (session.optBoolean("android_encrypted")) {
                token = OpsDeskDriveBridge.decryptSecret(token);
                kek = OpsDeskDriveBridge.decryptSecret(kek);
            }
            request.put("server", session.getString("server"));
            request.put("token", token);
            request.put("kek", kek);
        } catch (Exception e) {
            throw new FileNotFoundException(SIGNED_OUT);
        }
        try {
            request.put("op", op);
            request.put("files_dir", getContext().getFilesDir().getAbsolutePath());
            request.put("cache_dir", getContext().getCacheDir().getAbsolutePath());
            for (int i = 0; i + 1 < pairs.length; i += 2) {
                request.put((String) pairs[i], pairs[i + 1]);
            }
            JSONObject reply = new JSONObject(nativeCall(request.toString()));
            if (reply.has("error")) {
                throw new FileNotFoundException(reply.getString("error"));
            }
            return reply.getJSONObject("ok");
        } catch (JSONException | RuntimeException e) {
            throw new FileNotFoundException(e.getMessage());
        }
    }

    private static String path(JSONObject reply) throws FileNotFoundException {
        try {
            return reply.getString("path");
        } catch (JSONException e) {
            throw new FileNotFoundException(e.getMessage());
        }
    }

    private static void addRow(MatrixCursor cursor, JSONObject doc) {
        String id = doc.optString("id");
        String name = doc.optString("name");
        boolean dir = doc.optBoolean("dir");
        int flags = 0;
        if (dir) {
            flags |= Document.FLAG_DIR_SUPPORTS_CREATE;
        }
        if (doc.optBoolean("writable")) {
            flags |= Document.FLAG_SUPPORTS_WRITE;
        }
        if (!ROOT.equals(id)) {
            flags |= Document.FLAG_SUPPORTS_DELETE;
        }
        cursor.newRow()
                .add(Document.COLUMN_DOCUMENT_ID, id)
                .add(Document.COLUMN_DISPLAY_NAME, name)
                .add(Document.COLUMN_MIME_TYPE, mimeType(doc.optString("mime"), name))
                .add(Document.COLUMN_SIZE, dir ? null : doc.optLong("size"))
                .add(Document.COLUMN_LAST_MODIFIED,
                        doc.optLong("modified") > 0 ? doc.optLong("modified") : null)
                .add(Document.COLUMN_FLAGS, flags)
                .add(Document.COLUMN_SUMMARY,
                        doc.optBoolean("waiting") ? "Waiting to upload" : null);
    }

    /** Other clients know few types; "open" dialogs filter on them, so go by the extension. */
    private static String mimeType(String stored, String name) {
        if (!stored.isEmpty() && !stored.equals("application/octet-stream")) {
            return stored;
        }
        String extension = name.substring(name.lastIndexOf('.') + 1).toLowerCase(Locale.ROOT);
        String guessed = MimeTypeMap.getSingleton().getMimeTypeFromExtension(extension);
        return guessed != null ? guessed : "application/octet-stream";
    }
}
