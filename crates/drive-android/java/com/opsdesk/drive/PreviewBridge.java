package com.opsdesk.drive;

import android.content.ClipData;
import android.content.Context;
import android.content.Intent;
import android.net.Uri;

import java.io.File;

/** Hands a decrypted preview file to an app the user chooses. */
public final class PreviewBridge {
    public static boolean open(Context context, String path, String mime) {
        try {
            Uri uri = OpsDeskDriveFiles.uriFor(context, new File(path));
            Intent view = new Intent(Intent.ACTION_VIEW);
            view.setDataAndType(uri, mime);
            return start(context, view, uri, "Open file");
        } catch (Exception e) {
            return false;
        }
    }

    public static boolean share(Context context, String path, String mime) {
        try {
            Uri uri = OpsDeskDriveFiles.uriFor(context, new File(path));
            Intent send = new Intent(Intent.ACTION_SEND);
            send.setType(mime);
            send.putExtra(Intent.EXTRA_STREAM, uri);
            return start(context, send, uri, "Share file");
        } catch (Exception e) {
            return false;
        }
    }

    private static boolean start(Context context, Intent intent, Uri uri, String title) {
        intent.setClipData(ClipData.newRawUri("", uri));
        intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
        Intent chooser = Intent.createChooser(intent, title);
        chooser.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_GRANT_READ_URI_PERMISSION);
        context.startActivity(chooser);
        return true;
    }
}
