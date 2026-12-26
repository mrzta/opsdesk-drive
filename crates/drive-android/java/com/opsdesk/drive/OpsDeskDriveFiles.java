package com.opsdesk.drive;

import android.content.ContentProvider;
import android.content.ContentValues;
import android.content.Context;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.provider.OpenableColumns;
import android.webkit.MimeTypeMap;

import java.io.File;
import java.io.FileNotFoundException;
import java.io.IOException;
import java.util.Locale;

/**
 * Lends one downloaded file, read only, to the app the user opens it with. Stands in for
 * androidx FileProvider, which would need Gradle. Not exported: others get in only by a URI grant.
 */
public final class OpsDeskDriveFiles extends ContentProvider {
    private static final String AUTHORITY = "com.opsdesk.drive.files";

    static Uri uriFor(Context context, File file) throws IOException {
        String root = context.getCacheDir().getCanonicalPath() + "/";
        String path = file.getCanonicalPath();
        if (!path.startsWith(root)) throw new FileNotFoundException("not a cached file");
        return new Uri.Builder().scheme("content").authority(AUTHORITY)
                .path(path.substring(root.length())).build();
    }

    static String mimeType(String name) {
        String extension = name.substring(name.lastIndexOf('.') + 1).toLowerCase(Locale.ROOT);
        String mime = MimeTypeMap.getSingleton().getMimeTypeFromExtension(extension);
        return mime == null ? "application/octet-stream" : mime;
    }

    private File resolve(Uri uri) throws FileNotFoundException {
        try {
            File cache = getContext().getCacheDir().getCanonicalFile();
            File file = new File(cache, uri.getPath()).getCanonicalFile();
            if (!file.getPath().startsWith(cache.getPath() + "/") || !file.isFile()) {
                throw new FileNotFoundException("no such file");
            }
            return file;
        } catch (IOException e) {
            throw new FileNotFoundException("no such file");
        }
    }

    @Override
    public ParcelFileDescriptor openFile(Uri uri, String mode) throws FileNotFoundException {
        if (!"r".equals(mode)) throw new FileNotFoundException("read only");
        return ParcelFileDescriptor.open(resolve(uri), ParcelFileDescriptor.MODE_READ_ONLY);
    }

    @Override
    public Cursor query(Uri uri, String[] projection, String selection, String[] args, String order) {
        File file;
        try {
            file = resolve(uri);
        } catch (FileNotFoundException e) {
            return null;
        }
        String[] columns = projection != null ? projection
                : new String[] {OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE};
        Object[] row = new Object[columns.length];
        for (int i = 0; i < columns.length; i++) {
            if (OpenableColumns.DISPLAY_NAME.equals(columns[i])) row[i] = file.getName();
            if (OpenableColumns.SIZE.equals(columns[i])) row[i] = file.length();
        }
        MatrixCursor cursor = new MatrixCursor(columns, 1);
        cursor.addRow(row);
        return cursor;
    }

    @Override
    public String getType(Uri uri) {
        return mimeType(uri.getPath());
    }

    @Override
    public boolean onCreate() {
        return true;
    }

    @Override
    public Uri insert(Uri uri, ContentValues values) {
        throw new UnsupportedOperationException();
    }

    @Override
    public int delete(Uri uri, String selection, String[] args) {
        throw new UnsupportedOperationException();
    }

    @Override
    public int update(Uri uri, ContentValues values, String selection, String[] args) {
        throw new UnsupportedOperationException();
    }
}
