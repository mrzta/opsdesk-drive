package com.opsdesk.drive

import android.Manifest
import android.app.job.JobInfo
import android.app.job.JobParameters
import android.app.job.JobScheduler
import android.app.job.JobService
import android.content.ComponentName
import android.content.Context
import android.content.pm.PackageManager
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.Uri
import android.os.Build
import android.provider.MediaStore
import com.opsdesk.drive.ffi.DriveClient
import com.opsdesk.drive.ffi.DriveException
import java.io.File
import java.io.IOException
import java.util.TimeZone
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.concurrent.thread
import org.json.JSONObject

/** Copies new photos and videos into the "Camera" folder of the drive, if the person asked for it. */
class PhotoBackup(private val context: Context) {
    private val dir = File(context.filesDir, "photo-backup")
    private val config = File(dir, "config.json")
    private val interrupted = File(dir, "interrupted.json")
    private val records = File(dir, "records.json")
    private val previews = Thumbnails(context)
    private val statusFile = File(dir, "status.txt")

    val on: Boolean get() = config.exists()
    val wifiOnly: Boolean get() = settings()?.optBoolean("wifi_only", true) ?: true
    /** Also what was on the phone before this was turned on. */
    val everything: Boolean get() = settings()?.optBoolean("everything") ?: false
    val status: String get() = runCatching { statusFile.readText() }.getOrDefault("")

    /** Has a sealed session of its own, as it also has to work while the app is locked. */
    fun turnOn(session: Session, wifiOnly: Boolean, everything: Boolean) {
        dir.mkdirs()
        val since = settings()?.optLong("since") ?: (System.currentTimeMillis() / 1000)
        config.replaceWith(
            session.sealed().put("wifi_only", wifiOnly).put("since", since).put("everything", everything).toString()
        )
        interrupted.delete()
        schedule()
    }

    /**
     * The server ended the session. Notes what was chosen, without the session, so that photos taken
     * until the next time someone signs in are not left out.
     */
    fun interrupt(email: String) {
        settings()?.let {
            val chosen = JSONObject().put("server", it.optString("server")).put("email", email)
                .put("since", it.optLong("since")).put("wifi_only", wifiOnly).put("everything", everything)
            runCatching { interrupted.replaceWith(chosen.toString()) }
        }
        turnOff()
    }

    /** Goes on with what [interrupt] noted, if this is the same account. */
    fun resume(session: Session, email: String) {
        val chosen = runCatching { JSONObject(interrupted.readText()) }.getOrNull() ?: return
        if (chosen.optString("server") != session.server || !chosen.optString("email").equals(email, true)) {
            interrupted.delete()
            return
        }
        config.replaceWith(
            session.sealed().put("wifi_only", chosen.optBoolean("wifi_only", true))
                .put("since", chosen.optLong("since")).put("everything", chosen.optBoolean("everything")).toString()
        )
        interrupted.delete()
        schedule()
    }

    /** After the server went back to an older copy, which may lack photos that were stored before. */
    fun startOver() {
        records.delete()
        if (on) schedule()
    }

    /** Android drops the jobs when someone stops the app in its settings. */
    fun goOn() {
        if (on && scheduler().getPendingJob(HOURLY) == null) schedule()
    }

    fun turnOff() {
        config.delete()
        statusFile.delete()
        scheduler().cancel(HOURLY)
        scheduler().cancel(ON_CHANGE)
    }

    private fun schedule() {
        scheduler().schedule(job(HOURLY).setPeriodic(60 * 60 * 1000L).setPersisted(true).build())
        watch()
    }

    private fun watch() {
        val below = JobInfo.TriggerContentUri.FLAG_NOTIFY_FOR_DESCENDANTS
        val job = job(ON_CHANGE).setTriggerContentUpdateDelay(10_000).setTriggerContentMaxDelay(120_000)
        COLLECTIONS.forEach { job.addTriggerContentUri(JobInfo.TriggerContentUri(it, below)) }
        scheduler().schedule(job.build())
    }

    private fun job(id: Int): JobInfo.Builder {
        val job = JobInfo.Builder(id, ComponentName(context, PhotoBackupJob::class.java))
        return when {
            !wifiOnly -> job.setRequiredNetworkType(JobInfo.NETWORK_TYPE_ANY)
            Build.VERSION.SDK_INT >= 28 -> job.setRequiredNetwork(
                NetworkRequest.Builder()
                    .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
                    .addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED)
                    .removeCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
                    .build()
            )
            else -> job.setRequiredNetworkType(JobInfo.NETWORK_TYPE_UNMETERED)
        }
    }

    private fun scheduler() = context.getSystemService(JobScheduler::class.java)

    private fun settings() = runCatching { JSONObject(config.readText()) }.getOrNull()

    private fun report(text: String) {
        if (on) runCatching { statusFile.writeText(text) }
    }

    /** Looks for new photos and uploads them until [stopped]. */
    fun run(stopped: () -> Boolean) {
        val settings = settings() ?: return
        if (!mayRead(context)) return report("Allow access to all photos and videos to back them up.")
        val drive = Session.fromSealed(settings).connect(context)
        val vault = try {
            drive.vaultName()
        } catch (e: DriveException) {
            return report(trouble(e) ?: plain(e))
        }
        // What another account has says nothing about this one. Older notes do not name theirs.
        val done = runCatching { JSONObject(records.readText()) }.getOrNull()
            ?.takeIf { it.optString("vault", vault) == vault } ?: JSONObject()
        if (!done.has("vault")) {
            done.put("vault", vault)
            records.replaceWith(done.toString())
        }
        val finished = done.optJSONObject("done") ?: JSONObject().also { done.put("done", it) }
        val waiting = COLLECTIONS.flatMap { find(it, if (settings.optBoolean("everything")) 0 else settings.getLong("since")) }.filter { !finished.has(it.key) }
        var folder: String? = null
        var failed = 0
        var problem = ""
        val copy = File(context.cacheDir, "photo-backup.part")
        try {
            for (item in waiting) {
                if (stopped() || !on) return
                if (wifiOnly && !onWifi()) return report("Photo backup is waiting for Wi-Fi.")
                report("Backing up ${item.name}")
                try {
                    copy(item.uri, copy)
                    val into = folder ?: folderIn(drive, done.optString("folder_id")).also { folder = it }
                    done.put("folder_id", into)
                    val hash = try {
                        val stored = drive.uploadSeparateFile(copy.path, item.name, item.mime, into, true, item.takenAt)
                        previews.fromPhone(stored.nodeId, stored.version, item.uri)
                        stored.blake3Hash
                    } catch (e: DriveException) {
                        if (alreadyStored(e)) "" else throw e
                    }
                    finished.put(item.key, hash)
                    records.replaceWith(done.toString())
                } catch (e: Exception) {
                    (e as? DriveException)?.let(::trouble)?.let { return report(it) }
                    failed++
                    problem = plain(e)
                }
            }
        } finally {
            copy.delete()
            if (on) watch()
        }
        report(
            when {
                failed > 0 -> "$failed not backed up, will retry. $problem"
                waiting.isEmpty() -> "Photos are backed up."
                waiting.size == 1 -> "Backed up 1 new item."
                else -> "Backed up ${waiting.size} new items."
            }
        )
    }

    /** What to say about a problem that all other photos would have too. */
    private fun trouble(e: DriveException) = when (e) {
        is DriveException.Network -> "Photo backup will continue when the server can be reached."
        is DriveException.OlderCopy ->
            "Photo backup has stopped, because the server shows an older copy. Open Files to decide."
        is DriveException.Unauthorized -> "Sign in again to go on with photo backup."
        else -> null
    }

    /** Where photos that were backed up are on this phone, by the hash of their contents. */
    fun originals(): Map<String, Uri> {
        val done = runCatching { JSONObject(records.readText()).getJSONObject("done") }.getOrNull() ?: return emptyMap()
        return done.keys().asSequence().mapNotNull { key ->
            val hash = done.optString(key).ifEmpty { return@mapNotNull null }
            val id = key.substringBefore(':').toLongOrNull() ?: return@mapNotNull null
            hash to MediaStore.Files.getContentUri("external", id)
        }.toMap()
    }

    private fun folderIn(drive: DriveClient, remembered: String): String {
        val folders = drive.listNodes().filter { it.isDir }
        val found = folders.find { it.nodeId == remembered }
            ?: folders.find { it.parentId == null && it.name == FOLDER }
        return found?.nodeId ?: drive.createFolder(FOLDER, null)
    }

    private fun alreadyStored(e: DriveException) = when (e) {
        is DriveException.InvalidArgument -> e.`detail`.startsWith("identical content is already stored as")
        is DriveException.Server -> e.`status`.toInt() == 409 && "version conflict" in e.`detail`
        else -> false
    }

    private class Item(val uri: Uri, val key: String, val name: String, val mime: String, val takenAt: Long?)

    private fun find(collection: Uri, since: Long): List<Item> {
        val columns = arrayOf(
            MediaStore.MediaColumns._ID, MediaStore.MediaColumns.DISPLAY_NAME, MediaStore.MediaColumns.MIME_TYPE,
            MediaStore.MediaColumns.SIZE, MediaStore.MediaColumns.DATE_ADDED, TAKEN,
        )
        val items = mutableListOf<Item>()
        context.contentResolver.query(
            collection, columns, "${MediaStore.MediaColumns.DATE_ADDED} >= ?", arrayOf(since.toString()),
            "${MediaStore.MediaColumns.DATE_ADDED} ASC",
        )?.use {
            while (it.moveToNext()) {
                val id = it.getLong(0)
                val size = it.getLong(3)
                if (size <= 0) continue
                items += Item(
                    Uri.withAppendedPath(collection, id.toString()), "$id:${it.getLong(4)}:$size",
                    it.getString(1) ?: "media-$id", it.getString(2).orEmpty(),
                    if (it.isNull(5)) null else onTheClock(it.getLong(5)),
                )
            }
        }
        return items
    }

    /** From milliseconds to what the clock showed here at that time, in seconds. */
    private fun onTheClock(millis: Long) = (millis + TimeZone.getDefault().getOffset(millis)) / 1000

    private fun copy(from: Uri, to: File) {
        // With the place where it was taken, which Android otherwise leaves out.
        val whole = Build.VERSION.SDK_INT >= 29 && granted(context, Manifest.permission.ACCESS_MEDIA_LOCATION)
        val uri = if (whole) MediaStore.setRequireOriginal(from) else from
        val input = context.contentResolver.openInputStream(uri) ?: throw IOException("cannot open media")
        input.use { source -> to.outputStream().use { source.copyTo(it) } }
    }

    private fun onWifi(): Boolean {
        val network = context.getSystemService(ConnectivityManager::class.java)
        val now = network.getNetworkCapabilities(network.activeNetwork) ?: return false
        return now.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) &&
            now.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED)
    }

    companion object {
        private const val FOLDER = "Camera"
        /** Pictures had it long before it became a column of all media. */
        private const val TAKEN = "datetaken"
        private const val HOURLY = 7101
        private const val ON_CHANGE = 7102
        private val COLLECTIONS =
            listOf(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, MediaStore.Video.Media.EXTERNAL_CONTENT_URI)

        val permissions: Array<String> = when {
            Build.VERSION.SDK_INT >= 33 -> arrayOf(
                Manifest.permission.READ_MEDIA_IMAGES, Manifest.permission.READ_MEDIA_VIDEO,
                Manifest.permission.ACCESS_MEDIA_LOCATION,
            )
            Build.VERSION.SDK_INT >= 29 ->
                arrayOf(Manifest.permission.READ_EXTERNAL_STORAGE, Manifest.permission.ACCESS_MEDIA_LOCATION)
            else -> arrayOf(Manifest.permission.READ_EXTERNAL_STORAGE)
        }

        fun mayRead(context: Context) = permissions.filter { it != Manifest.permission.ACCESS_MEDIA_LOCATION }
            .all { granted(context, it) }

        private fun granted(context: Context, permission: String) =
            context.checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED
    }
}

class PhotoBackupJob : JobService() {
    @Volatile private var stopped = false

    override fun onStartJob(parameters: JobParameters): Boolean {
        if (!running.compareAndSet(false, true)) return false
        thread(name = "photo-backup") {
            try {
                runCatching { PhotoBackup(applicationContext).run { stopped } }
            } finally {
                running.set(false)
                jobFinished(parameters, false)
            }
        }
        return true
    }

    override fun onStopJob(parameters: JobParameters): Boolean {
        stopped = true
        return true
    }

    private companion object {
        val running = AtomicBoolean()
    }
}
