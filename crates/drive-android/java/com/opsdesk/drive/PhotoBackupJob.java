package com.opsdesk.drive;

import android.Manifest;
import android.app.Activity;
import android.app.job.JobInfo;
import android.app.job.JobParameters;
import android.app.job.JobScheduler;
import android.app.job.JobService;
import android.content.ComponentName;
import android.content.Context;
import android.content.pm.PackageManager;
import android.database.Cursor;
import android.net.ConnectivityManager;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.NetworkRequest;
import android.net.Uri;
import android.os.Build;
import android.provider.MediaStore;

import org.json.JSONObject;

import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.atomic.AtomicBoolean;

/** Finds media and hands private copies to Rust for encrypted upload. */
public final class PhotoBackupJob extends JobService {
    private static final int PERIODIC_JOB = 7101;
    private static final int CONTENT_JOB = 7102;
    private static final int PERMISSION_REQUEST = 7103;
    private static final long PERIOD_MILLIS = 60 * 60 * 1000L;
    private static final int OK = 0;
    private static final int ALREADY_DONE = 1;
    private static final int FILE_FAILED = 2;
    private static final int NO_NETWORK = 3;
    private static final int SIGNED_OUT = 4;

    private static final AtomicBoolean RUNNING = new AtomicBoolean();
    private static volatile int runningJob;
    private static volatile boolean stopRequested;

    static {
        System.loadLibrary("drive_android");
    }

    private static native int nativeRun(String request);

    private static final class Media {
        Uri uri;
        String key;
        String name;
        String mime;
    }

    /** Requests from the Rust settings screen. */
    static String command(Activity activity, String command) {
        if (activity == null) return "";
        Context context = activity.getApplicationContext();
        if (command.equals("dir")) return dir(context).getAbsolutePath();
        if (command.equals("permission") && !mayRead(context)) {
            activity.runOnUiThread(() -> activity.requestPermissions(permissions(), PERMISSION_REQUEST));
        }
        if (command.equals("schedule")) {
            schedulePeriodic(context);
            scheduleContent(context);
        }
        if (command.equals("cancel")) {
            JobScheduler scheduler = context.getSystemService(JobScheduler.class);
            scheduler.cancel(PERIODIC_JOB);
            scheduler.cancel(CONTENT_JOB);
        }
        return "ok";
    }

    @Override
    public boolean onStartJob(JobParameters params) {
        if (!RUNNING.compareAndSet(false, true)) return false;
        runningJob = params.getJobId();
        stopRequested = false;
        Context context = getApplicationContext();
        new Thread(() -> {
            try {
                backUp(context);
            } catch (Exception e) {
                report(context, "Photo backup stopped: " + e.getMessage());
            } finally {
                RUNNING.set(false);
                jobFinished(params, false);
                if (config(context) != null) scheduleContent(context);
            }
        }, "photo-backup").start();
        return true;
    }

    @Override
    public boolean onStopJob(JobParameters params) {
        if (params.getJobId() == runningJob) stopRequested = true;
        return true;
    }

    private static void backUp(Context context) throws Exception {
        JSONObject config = config(context);
        if (config == null) return;
        if (!mayRead(context)) {
            report(context, "Allow access to all photos and videos to back them up.");
            return;
        }
        List<Media> items = new ArrayList<>();
        long since = config.getLong("since");
        find(context, MediaStore.Images.Media.EXTERNAL_CONTENT_URI, since, items);
        find(context, MediaStore.Video.Media.EXTERNAL_CONTENT_URI, since, items);

        ConnectivityManager network = context.getSystemService(ConnectivityManager.class);
        File copy = new File(context.getCacheDir(), "photo-backup.part");
        int uploaded = 0;
        int failed = 0;
        try {
            for (Media item : items) {
                config = config(context);
                if (stopRequested || config == null) return;
                JSONObject request = new JSONObject().put("dir", dir(context).getAbsolutePath()).put("key", item.key);
                if (nativeRun(request.toString()) == ALREADY_DONE) continue;

                if (config.getBoolean("wifi_only")) {
                    Network active = network.getActiveNetwork();
                    if (!isWifi(network, active)) {
                        report(context, "Photo backup is waiting for Wi-Fi.");
                        return;
                    }
                    network.bindProcessToNetwork(active);
                } else {
                    network.bindProcessToNetwork(null);
                }

                report(context, "Backing up " + item.name);
                int result;
                try {
                    copyTo(context, item.uri, copy);
                    request.put("upload", new JSONObject()
                            .put("server", config.getString("server"))
                            .put("token", OpsDeskDriveBridge.decryptSecret(config.getString("token")))
                            .put("kek", OpsDeskDriveBridge.decryptSecret(config.getString("kek")))
                            .put("path", copy.getAbsolutePath())
                            .put("name", item.name)
                            .put("mime", item.mime));
                    result = nativeRun(request.toString());
                } catch (IOException | SecurityException e) {
                    write(new File(dir(context), "error.txt"), String.valueOf(e.getMessage()));
                    result = FILE_FAILED;
                } finally {
                    copy.delete();
                }
                if (result == NO_NETWORK) {
                    report(context, "Photo backup will continue when the server can be reached.");
                    return;
                }
                if (result == SIGNED_OUT) {
                    report(context, "Sign out and in again, then switch photo backup back on.");
                    return;
                }
                if (result == OK) uploaded++;
                if (result == FILE_FAILED) failed++;
            }
        } finally {
            network.bindProcessToNetwork(null);
        }
        if (failed > 0) {
            report(context, failed + " not backed up, will retry. " + read(new File(dir(context), "error.txt")));
        } else {
            report(context, uploaded > 0 ? "Backed up " + uploaded + " new item(s)." : "Photos are backed up.");
        }
    }

    private static void find(Context context, Uri collection, long since, List<Media> items) {
        String[] columns = {
            MediaStore.MediaColumns._ID,
            MediaStore.MediaColumns.DISPLAY_NAME,
            MediaStore.MediaColumns.MIME_TYPE,
            MediaStore.MediaColumns.SIZE,
            MediaStore.MediaColumns.DATE_ADDED,
        };
        try (Cursor cursor = context.getContentResolver().query(collection, columns,
                MediaStore.MediaColumns.DATE_ADDED + " >= ?",
                new String[] {Long.toString(since)},
                MediaStore.MediaColumns.DATE_ADDED + " ASC")) {
            while (cursor != null && cursor.moveToNext()) {
                long id = cursor.getLong(0);
                long size = cursor.getLong(3);
                if (size <= 0) continue;
                Media item = new Media();
                item.uri = Uri.withAppendedPath(collection, Long.toString(id));
                item.name = cursor.getString(1) == null ? "media-" + id : cursor.getString(1);
                item.mime = cursor.getString(2) == null ? "" : cursor.getString(2);
                item.key = id + ":" + cursor.getLong(4) + ":" + size;
                items.add(item);
            }
        }
    }

    private static void copyTo(Context context, Uri uri, File out) throws IOException {
        if (Build.VERSION.SDK_INT >= 29 && granted(context, Manifest.permission.ACCESS_MEDIA_LOCATION)) {
            uri = MediaStore.setRequireOriginal(uri);
        }
        try (InputStream input = context.getContentResolver().openInputStream(uri);
                OutputStream output = new FileOutputStream(out)) {
            if (input == null) throw new IOException("cannot open media");
            byte[] buffer = new byte[65536];
            int read;
            while ((read = input.read(buffer)) >= 0) output.write(buffer, 0, read);
        }
    }

    private static boolean isWifi(ConnectivityManager manager, Network network) {
        NetworkCapabilities capabilities = network == null ? null : manager.getNetworkCapabilities(network);
        return capabilities != null
                && capabilities.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)
                && capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED);
    }

    private static void schedulePeriodic(Context context) {
        JobInfo.Builder job = builder(context, PERIODIC_JOB).setPeriodic(PERIOD_MILLIS).setPersisted(true);
        context.getSystemService(JobScheduler.class).schedule(job.build());
    }

    private static void scheduleContent(Context context) {
        int descendants = JobInfo.TriggerContentUri.FLAG_NOTIFY_FOR_DESCENDANTS;
        JobInfo.Builder job = builder(context, CONTENT_JOB)
                .addTriggerContentUri(new JobInfo.TriggerContentUri(
                        MediaStore.Images.Media.EXTERNAL_CONTENT_URI, descendants))
                .addTriggerContentUri(new JobInfo.TriggerContentUri(
                        MediaStore.Video.Media.EXTERNAL_CONTENT_URI, descendants))
                .setTriggerContentUpdateDelay(10_000)
                .setTriggerContentMaxDelay(120_000);
        context.getSystemService(JobScheduler.class).schedule(job.build());
    }

    private static JobInfo.Builder builder(Context context, int id) {
        JobInfo.Builder job = new JobInfo.Builder(id, new ComponentName(context, PhotoBackupJob.class));
        JSONObject config = config(context);
        if (config != null && !config.optBoolean("wifi_only", true)) {
            job.setRequiredNetworkType(JobInfo.NETWORK_TYPE_ANY);
        } else if (Build.VERSION.SDK_INT >= 28) {
            job.setRequiredNetwork(new NetworkRequest.Builder()
                    .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
                    .addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED)
                    .removeCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
                    .build());
        } else {
            job.setRequiredNetworkType(JobInfo.NETWORK_TYPE_UNMETERED);
        }
        return job;
    }

    private static String[] permissions() {
        if (Build.VERSION.SDK_INT >= 33) {
            return new String[] {Manifest.permission.READ_MEDIA_IMAGES,
                Manifest.permission.READ_MEDIA_VIDEO, Manifest.permission.ACCESS_MEDIA_LOCATION};
        }
        if (Build.VERSION.SDK_INT >= 29) {
            return new String[] {Manifest.permission.READ_EXTERNAL_STORAGE,
                Manifest.permission.ACCESS_MEDIA_LOCATION};
        }
        return new String[] {Manifest.permission.READ_EXTERNAL_STORAGE};
    }

    private static boolean mayRead(Context context) {
        if (Build.VERSION.SDK_INT >= 33) {
            return granted(context, Manifest.permission.READ_MEDIA_IMAGES)
                    && granted(context, Manifest.permission.READ_MEDIA_VIDEO);
        }
        if (Build.VERSION.SDK_INT >= 23) {
            return granted(context, Manifest.permission.READ_EXTERNAL_STORAGE);
        }
        return true;
    }

    private static boolean granted(Context context, String permission) {
        return context.checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED;
    }

    private static File dir(Context context) {
        File dir = new File(context.getFilesDir(), "photo-backup");
        dir.mkdirs();
        return dir;
    }

    private static JSONObject config(Context context) {
        try {
            return new JSONObject(read(new File(dir(context), "config.json")));
        } catch (Exception e) {
            return null;
        }
    }

    private static void report(Context context, String status) {
        if (config(context) != null) write(new File(dir(context), "status.txt"), status);
    }

    private static String read(File file) {
        try {
            return new String(Files.readAllBytes(file.toPath()), StandardCharsets.UTF_8);
        } catch (IOException e) {
            return "";
        }
    }

    private static void write(File file, String text) {
        try {
            Files.write(file.toPath(), text.getBytes(StandardCharsets.UTF_8));
        } catch (IOException ignored) {}
    }
}
