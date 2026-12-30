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
import com.opsdesk.drive.ffi.ContentHash
import com.opsdesk.drive.ffi.DriveClient
import com.opsdesk.drive.ffi.DriveException
import com.opsdesk.drive.ffi.PhotoOrigin
import com.opsdesk.drive.ffi.photoDateInName
import java.io.File
import java.io.IOException
import java.util.TimeZone
import java.util.concurrent.TimeUnit
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.thread
import org.json.JSONArray
import org.json.JSONObject

/** A folder on the phone with photos or videos, such as the camera's or that of a messenger. */
class PhoneFolder(val id: String, val name: String, val count: Int, val newest: Uri)

/** Something that can leave the phone: its size, when it was changed, and the hash of what is in it. */
class FreeItem(val uri: Uri, val size: Long, val changedAt: Long?, val hash: String)

/** What can leave the phone, as the drive has it. */
class Freeable(val items: List<FreeItem>) {
    val bytes get() = items.sumOf { it.size }
}

/** How far the backup is. While it works, [at] counts up to [all]. [trouble] needs the person. */
class BackupState(val text: String, val at: Int = 0, val all: Int = 0, val trouble: Boolean = false) {
    val working get() = all > 0
}

/** Copies new photos and videos into the "Camera" folder of the drive, if the person asked for it. */
class PhotoBackup(private val context: Context) {
    private val dir = File(context.filesDir, "photo-backup")
    private val config = File(dir, "config.json")
    private val interrupted = File(dir, "interrupted.json")
    private val records = File(dir, "records.json")
    /** What was added to the records since they were written, a line for each. */
    private val added = File(dir, "records-added.txt")
    private val previews = Thumbnails(context)
    private val statusFile = File(dir, "status.json")
    private val leftOutFile = File(dir, "left-out.json")
    /** Whose notes these are. */
    private val owner = File(dir, "owner")
    /** Its date is when the server last answered. */
    private val reached = File(dir, "reached")

    val on: Boolean get() = config.exists()
    val wifiOnly: Boolean get() = settings()?.optBoolean("wifi_only", true) ?: true
    /** Also what was on the phone before this was turned on. */
    val everything: Boolean get() = settings()?.optBoolean("everything") ?: false
    val state: BackupState get() = runCatching {
        JSONObject(statusFile.readText()).let {
            // Android may have ended the app in the middle of it.
            val stale = System.currentTimeMillis() - statusFile.lastModified() > 15 * 60_000
            if (it.optInt("all") > 0 && stale) BackupState("The rest follows by itself.")
            else BackupState(it.getString("text"), it.optInt("at"), it.optInt("all"), it.optBoolean("trouble"))
        }
    }.getOrDefault(BackupState(""))

    /** The phone's folders that are not backed up. */
    var leftOut: Set<String>
        get() = runCatching {
            JSONArray(leftOutFile.readText()).let { all -> (0 until all.length()).mapTo(HashSet()) { all.getString(it) } }
        }.getOrDefault(emptySet())
        set(ids) {
            dir.mkdirs()
            // The next look at the phone uses it. A backup that is under way must not start again for this.
            leftOutFile.replaceWith(JSONArray(ids.sorted()).toString())
        }

    /** The largest first. */
    fun folders(): List<PhoneFolder> = find(0).groupBy { it.folderId }.map { (id, items) ->
        PhoneFolder(id, items[0].folder, items.size, items[0].uri)
    }.sortedByDescending { it.count }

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
        belongsTo(session, email)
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

    /** What was backed up, and which folders were left out, says nothing about another account. */
    fun belongsTo(session: Session, email: String) {
        val account = "${session.server}|${email.lowercase()}"
        val before = runCatching { owner.readText() }.getOrNull()
        if (before == account) return
        dir.mkdirs()
        if (before != null) listOf(records, added, leftOutFile).forEach { it.delete() }
        runCatching { owner.replaceWith(account) }
    }

    /** After the server went back to an older copy, which may lack photos that were stored before. */
    fun startOver() {
        records.delete()
        added.delete()
        if (on) schedule()
    }

    /** Android drops the jobs when someone stops the app in its settings. */
    fun goOn() {
        if (!on) return
        if (scheduler().getPendingJob(HOURLY) == null) schedule()
        else if (scheduler().getPendingJob(ON_CHANGE) == null) watch()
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

    /** [stuck] if it does not go on by itself, which the person has to hear even without opening the app. */
    private fun report(
        text: String, at: Int = 0, all: Int = 0, trouble: Boolean = false, stuck: Boolean = false,
        title: String = "Photo backup has stopped",
    ) {
        if (!on) return
        val before = state.text
        runCatching {
            statusFile.replaceWith(
                JSONObject().put("text", text).put("at", at).put("all", all).put("trouble", trouble || stuck).toString()
            )
        }
        if (stuck && text != before) Background.tellOfBackup(context, title, text)
        // What it is busy with says nothing about what went wrong before.
        else if (!stuck && !trouble && all == 0) Background.forgetBackup(context)
    }

    private fun readRecords(): JSONObject? {
        val all = runCatching { JSONObject(records.readText()) }.getOrNull() ?: return null
        val done = all.optJSONObject("done") ?: JSONObject().also { all.put("done", it) }
        runCatching {
            added.forEachLine { line ->
                // The last line may have been cut off.
                runCatching { JSONArray(line) }.getOrNull()?.let { done.put(it.getString(0), it.getString(1)) }
            }
        }
        return all
    }

    /** Only the new line: writing all of them after each of thousands of photos would wear out the phone. */
    private fun note(key: String, hash: String) =
        java.io.FileOutputStream(added, true).use {
            it.write((JSONArray(listOf(key, hash)).toString() + "\n").toByteArray())
            it.fd.sync()
        }

    private fun settle(all: JSONObject) {
        records.replaceWith(all.toString())
        added.delete()
    }

    /**
     * Looks for new photos and uploads them until [stopped]. Two never work at once. The open app, which
     * [takesOver], gets its turn after the photo that a job is busy with, as Android soon ends the job.
     */
    fun run(stopped: () -> Boolean, takesOver: Boolean = false, tell: (BackupState) -> Unit = {}) {
        // The open app does it already, and looks once more at the end. Without anything that keeps it awake,
        // the job that waits here does.
        if (!takesOver && appWorks && Background.running) return
        if (takesOver) appWaits = true
        try {
            while (!working.tryLock(300, TimeUnit.MILLISECONDS)) if (stopped() || !on) return
        } finally {
            if (takesOver) appWaits = false
        }
        try {
            appWorks = takesOver
            work({ stopped() || !takesOver && appWaits }, tell)
        } finally {
            appWorks = false
            working.unlock()
        }
    }

    private fun work(stopped: () -> Boolean, tell: (BackupState) -> Unit) {
        val settings = settings() ?: return
        if (!mayRead(context)) return report("Allow access to all photos and videos to back them up.", stuck = true)
        val drive = Session.fromSealed(settings).connect(context)
        val vault = try {
            drive.vaultName()
        } catch (e: DriveException) {
            if (e is DriveException.Network && reached.exists() && System.currentTimeMillis() - reached.lastModified() > 3 * DAY) {
                return report("Photo backup has not reached your server for several days.", stuck = true)
            }
            return report(trouble(e) ?: plain(e), trouble = e !is DriveException.Network, stuck = needsPerson(e))
        }
        runCatching {
            reached.createNewFile()
            reached.setLastModified(System.currentTimeMillis())
        }
        // What another account has says nothing about this one. Older notes do not name theirs.
        val done = readRecords()?.takeIf { it.optString("vault", vault) == vault } ?: JSONObject()
        val finished = done.optJSONObject("done") ?: JSONObject().also { done.put("done", it) }
        done.put("vault", vault)
        settle(done)
        val copy = File(context.cacheDir, "photo-backup.part")
        var folder: String? = null
        var count = 0
        val failed = HashMap<String, String>()
        var failingForLong = false
        val earlier = finished.keys().asSequence().groupBy({ it.substringBefore(':') }, { finished.optString(it) })
        try {
            // Once more at the end, for what was taken meanwhile.
            while (true) {
                val waiting = waiting(settings, finished).filter { it.key !in failed }
                if (waiting.isEmpty()) break
                for ((at, item) in waiting.withIndex()) {
                    if (!on) return
                    if (stopped()) return report("Backed up $count items. The rest follows by itself.")
                    if (wifiOnly && !onWifi()) return report("Photo backup is waiting for Wi-Fi.")
                    if (item.folderId in leftOut) continue
                    report("Backing up ${at + 1} of ${waiting.size}", at + 1, waiting.size)
                    tell(BackupState("", at + 1, waiting.size))
                    try {
                        // Changed since, but perhaps only its date or its folder.
                        earlier[item.id]?.let { known -> hashOf(item.uri).takeIf { it in known } }?.let { same ->
                            finished.put(item.key, same)
                            note(item.key, same)
                            continue
                        }
                        copy(item.uri, copy)
                        val into = folder ?: folderIn(drive, done.optString("folder_id")).also {
                            folder = it
                            done.put("folder_id", it)
                        }
                        val small = previews.ofPhone(item.uri)
                        val origin = PhotoOrigin(item.takenAt, item.changedAt, listOfNotNull(item.album), small)
                        val hash = drive.uploadPhoto(copy.path, item.name, item.mime, into, origin).blake3Hash
                        small?.let { previews.keep(hash, it) }
                        finished.put(item.key, hash)
                        note(item.key, hash)
                        count++
                    } catch (e: Exception) {
                        (e as? DriveException)?.let { problem ->
                            trouble(problem)?.let {
                                return report(it, trouble = problem !is DriveException.Network, stuck = needsPerson(problem))
                            }
                        }
                        failed[item.key] = plain(e)
                    }
                }
            }
            failingForLong = stillFailing(done, failed.keys)
            // What earlier versions of the app left undone.
            if (!stopped()) runCatching { completeOlder(drive, done, stopped) }
        } finally {
            copy.delete()
            runCatching { settle(done) }
            // Asking again takes the place of a job that is there already. One that Android has stopped would
            // so end the next one, which has just begun.
            if (on && !stopped()) watch()
        }
        val older = if (settings.optBoolean("everything")) 0 else {
            val skipped = leftOut
            find(0).count { it.folderId !in skipped && finished.hashOf(it) == null && it.key !in failed }
        }
        report(
            when {
                failed.isNotEmpty() ->
                    "${failed.size} not backed up yet. It tries again by itself. ${failed.values.first()}"
                older > 0 -> "New photos are backed up. $older older ones are only on this phone, because older photos " +
                    "are not included."
                else -> "Photos are backed up."
            },
            trouble = failed.isNotEmpty(), stuck = failingForLong, title = "Some photos are not backed up",
        )
    }

    /**
     * Whether some of these have failed for hours, in run after run, and the person should hear of it now.
     * Every few days is enough.
     */
    private fun stillFailing(done: JSONObject, failed: Set<String>): Boolean {
        val now = System.currentTimeMillis()
        val before = done.optJSONObject("failing") ?: JSONObject()
        val since = failed.associateWith { before.optLong(it, now) }
        done.put("failing", JSONObject(since))
        val tell = since.values.any { now - it > DAY / 4 } && now - done.optLong("told") > 3 * DAY
        if (tell) done.put("told", now)
        return tell
    }

    /** What was noted about it, or null if it was not backed up as it is now. */
    private fun JSONObject.hashOf(item: Item): String? = when {
        has(item.key) -> optString(item.key)
        // Versions before 1.0.1 did not note when it was changed.
        item.modified <= item.addedAt + 60 && has(item.olderKey) -> optString(item.olderKey)
        else -> null
    }

    private fun waiting(settings: JSONObject, finished: JSONObject): List<Item> {
        val skipped = leftOut
        return find(if (settings.optBoolean("everything")) 0 else settings.getLong("since"))
            .filter { it.folderId !in skipped && finished.hashOf(it) == null }
    }

    /** How many are waiting, for doing it now while the app is open. */
    fun left(): Int {
        val settings = settings()?.takeIf { mayRead(context) } ?: return 0
        return waiting(settings, readRecords()?.optJSONObject("done") ?: JSONObject()).size
    }

    /** Dates and small pictures for photos that are in the drive without them, from the originals here. */
    private fun completeOlder(drive: DriveClient, done: JSONObject, stopped: () -> Boolean) {
        val hashes = done.getJSONObject("done")
        val here = find(0).mapNotNull { item ->
            hashes.hashOf(item)?.ifEmpty { null }?.let { it to item }
        }.toMap()
        val end = { stopped() || !on || wifiOnly && !onWifi() }
        if (!done.optBoolean("dated")) {
            val dates = here.mapNotNull { (hash, item) ->
                (item.takenAt ?: photoDateInName(item.name) ?: item.changedAt)?.let { hash to it }
            }
            // In parts, as Android may want it to stop in between.
            for (some in dates.chunked(200)) {
                if (end()) return
                drive.fillDates(some.toMap())
            }
            done.put("dated", true)
        }
        for (photo in drive.photosWithoutPreview()) {
            if (end()) return
            val small = here[photo.content]?.let { previews.ofPhone(it.uri) } ?: continue
            previews.keep(photo.content, small)
            try {
                drive.storePhotoPreview(photo.nodeId, small)
            } catch (e: DriveException) {
                if (trouble(e) != null) throw e
                // Only about this one, such as one that was changed just now. The others must not wait for it.
            }
        }
    }

    /**
     * Photos and videos older than [days] days that are in the drive, byte for byte: each one is read
     * again and looked for there. [progress] hears how many were read, and stops this by saying false.
     */
    fun freeable(drive: DriveClient, days: Int, progress: (Int, Int) -> Boolean): Freeable {
        val until = System.currentTimeMillis() / 1000 - days * 86_400L
        // Without it, Android leaves the place out of what is read, and the photo here would be the only one with it.
        if (!mayReadPlaces(context)) return Freeable(emptyList())
        val known = readRecords()?.optJSONObject("done") ?: JSONObject()
        val old = find(0).filter { it.addedAt < until && known.hashOf(it) != null }
        val byHash = HashMap<String, MutableList<Item>>()
        for ((at, item) in old.withIndex()) {
            if (!progress(at, old.size)) return Freeable(emptyList())
            val hash = runCatching { hashOf(item.uri) }.getOrNull() ?: continue
            byHash.getOrPut(hash) { mutableListOf() } += item
        }
        val safe = drive.storedContents(byHash.keys.toList()).flatMap { byHash.getValue(it) }
        val hashes = byHash.flatMap { (hash, items) -> items.map { it.uri to hash } }.toMap()
        return Freeable(safe.map { FreeItem(it.uri, it.size, it.changedAt, hashes.getValue(it.uri)) })
    }

    /**
     * Right before they are removed: without what was changed on the phone since they were read, and what is
     * no longer in the drive.
     */
    fun stillSafe(drive: DriveClient, items: List<FreeItem>): List<FreeItem> {
        val here = find(0).associateBy { it.uri }
        val same = items.filter { item -> here[item.uri]?.let { it.size == item.size && it.changedAt == item.changedAt } == true }
        val there = drive.storedContents(same.map { it.hash }.distinct()).toHashSet()
        return same.filter { it.hash in there }
    }

    private fun hashOf(uri: Uri): String = ContentHash().use { hash ->
        original(uri).use { source ->
            val part = ByteArray(1024 * 1024)
            while (true) {
                val read = source.read(part)
                if (read < 0) break
                hash.add(if (read == part.size) part else part.copyOf(read))
            }
        }
        hash.hex()
    }

    /** What to say about a problem that all other photos would have too. */
    private fun trouble(e: DriveException) = when (e) {
        is DriveException.Network -> "Photo backup will continue when the server can be reached."
        is DriveException.OlderCopy ->
            "Photo backup has stopped, because the server shows an older copy. Open Files to decide."
        is DriveException.Unauthorized -> "Sign in again to go on with photo backup."
        else -> null
    }

    private fun needsPerson(e: DriveException) = e is DriveException.OlderCopy || e is DriveException.Unauthorized

    /** Where photos that were backed up are on this phone, by the hash of their contents. */
    fun originals(): Map<String, Uri> {
        val done = readRecords()?.optJSONObject("done") ?: return emptyMap()
        return find(0).mapNotNull { item -> done.hashOf(item)?.ifEmpty { null }?.let { it to item.uri } }.toMap()
    }

    private fun folderIn(drive: DriveClient, remembered: String): String {
        val folders = drive.listNodes().filter { it.isDir }
        val found = folders.find { it.nodeId == remembered }
            ?: folders.find { it.parentId == null && it.name == FOLDER }
        return found?.nodeId ?: drive.createFolder(FOLDER, null)
    }

    private class Item(
        val uri: Uri, val id: String, val name: String, val mime: String, val takenAt: Long?, val changedAt: Long?,
        val addedAt: Long, val modified: Long, val size: Long, val folderId: String, val folder: String,
    ) {
        val olderKey = "$id:$addedAt:$size"
        /** With when it was changed, as an edit can leave the size as it was. */
        val key = "$olderKey:$modified"

        /** Those of the camera are the photos themselves, and those the apps know by name need no album. */
        val album get() = folder.takeIf {
            it.isNotEmpty() && it != "Camera" && it != "0" && !it.startsWith("Screenshot") && !it.startsWith("WhatsApp")
        }
    }

    /** Photos and videos together, the newest first, so that what matters most today is safe first. */
    private fun find(since: Long): List<Item> =
        COLLECTIONS.flatMap { find(it, since) }.sortedByDescending {
            it.takenAt ?: photoDateInName(it.name) ?: it.changedAt ?: it.addedAt
        }

    private fun find(collection: Uri, since: Long): List<Item> {
        val columns = arrayOf(
            MediaStore.MediaColumns._ID, MediaStore.MediaColumns.DISPLAY_NAME, MediaStore.MediaColumns.MIME_TYPE,
            MediaStore.MediaColumns.SIZE, MediaStore.MediaColumns.DATE_ADDED, TAKEN,
            MediaStore.MediaColumns.DATE_MODIFIED, FOLDER_ID, FOLDER_NAME,
        )
        val items = mutableListOf<Item>()
        context.contentResolver.query(
            collection, columns, "${MediaStore.MediaColumns.DATE_ADDED} >= ?", arrayOf(since.toString()),
            null,
        )?.use {
            while (it.moveToNext()) {
                val id = it.getString(0)
                val size = it.getLong(3)
                // What this app saved here came from the drive.
                if (size <= 0 || it.getString(8) == SAVED) continue
                items += Item(
                    Uri.withAppendedPath(collection, id), id,
                    it.getString(1) ?: "media-$id", it.getString(2).orEmpty(),
                    it.getLong(5).takeIf { taken -> taken > 0 }?.let(::onTheClock),
                    it.getLong(6).takeIf { changed -> changed > 0 }?.let { changed -> onTheClock(changed * 1000) },
                    it.getLong(4), it.getLong(6), size, it.getString(7).orEmpty(), it.getString(8).orEmpty(),
                )
            }
        }
        return items
    }

    /** From milliseconds to what the clock showed here at that time, in seconds. */
    private fun onTheClock(millis: Long) = (millis + TimeZone.getDefault().getOffset(millis)) / 1000

    private fun original(from: Uri): java.io.InputStream {
        // With the place where it was taken, which Android otherwise leaves out.
        val whole = Build.VERSION.SDK_INT >= 29 && granted(context, Manifest.permission.ACCESS_MEDIA_LOCATION)
        val uri = if (whole) MediaStore.setRequireOriginal(from) else from
        return context.contentResolver.openInputStream(uri) ?: throw IOException("cannot open media")
    }

    private fun copy(from: Uri, to: File) =
        original(from).use { source -> to.outputStream().use { source.copyTo(it) } }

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
        private const val FOLDER_ID = "bucket_id"
        private const val FOLDER_NAME = "bucket_display_name"
        /** Where photos from the drive are saved on the phone, in its Pictures. */
        const val SAVED = "OpsDesk Drive"
        private const val HOURLY = 7101
        private const val ON_CHANGE = 7102
        private val COLLECTIONS =
            listOf(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, MediaStore.Video.Media.EXTERNAL_CONTENT_URI)

        private val working = ReentrantLock()
        @Volatile private var appWaits = false
        @Volatile private var appWorks = false
        private const val DAY = 24 * 60 * 60_000L

        val permissions: Array<String> = when {
            Build.VERSION.SDK_INT >= 34 -> arrayOf(
                Manifest.permission.READ_MEDIA_IMAGES, Manifest.permission.READ_MEDIA_VIDEO,
                Manifest.permission.ACCESS_MEDIA_LOCATION, Manifest.permission.READ_MEDIA_VISUAL_USER_SELECTED,
            )
            Build.VERSION.SDK_INT >= 33 -> arrayOf(
                Manifest.permission.READ_MEDIA_IMAGES, Manifest.permission.READ_MEDIA_VIDEO,
                Manifest.permission.ACCESS_MEDIA_LOCATION,
            )
            Build.VERSION.SDK_INT >= 29 ->
                arrayOf(Manifest.permission.READ_EXTERNAL_STORAGE, Manifest.permission.ACCESS_MEDIA_LOCATION)
            else -> arrayOf(Manifest.permission.READ_EXTERNAL_STORAGE)
        }

        /** All of them. Since Android 14, somebody can also choose only some. */
        fun mayRead(context: Context) = if (Build.VERSION.SDK_INT >= 33) {
            granted(context, Manifest.permission.READ_MEDIA_IMAGES) && granted(context, Manifest.permission.READ_MEDIA_VIDEO)
        } else granted(context, Manifest.permission.READ_EXTERNAL_STORAGE)

        fun mayReadOnlySome(context: Context) = Build.VERSION.SDK_INT >= 34 && !mayRead(context) &&
            granted(context, Manifest.permission.READ_MEDIA_VISUAL_USER_SELECTED)

        /** Otherwise Android leaves out where a photo was taken. */
        fun mayReadPlaces(context: Context) =
            Build.VERSION.SDK_INT < 29 || granted(context, Manifest.permission.ACCESS_MEDIA_LOCATION)

        private fun granted(context: Context, permission: String) =
            context.checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED
    }
}

class PhotoBackupJob : JobService() {
    @Volatile private var stopped = false

    override fun onStartJob(parameters: JobParameters): Boolean {
        thread(name = "photo-backup") {
            try {
                runCatching { PhotoBackup(applicationContext).run({ stopped }) }
            } finally {
                jobFinished(parameters, false)
            }
        }
        return true
    }

    override fun onStopJob(parameters: JobParameters): Boolean {
        stopped = true
        return true
    }

    /** Each request finds its own way, and whether it is still Wi-Fi is asked before each photo. */
    override fun onNetworkChanged(parameters: JobParameters) {}
}
