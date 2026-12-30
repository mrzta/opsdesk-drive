package com.opsdesk.drive

import android.app.ActivityManager
import android.app.job.JobInfo
import android.app.job.JobParameters
import android.app.job.JobScheduler
import android.app.job.JobService
import android.content.ComponentName
import android.content.Context
import android.graphics.Bitmap
import android.media.ExifInterface
import android.media.MediaMetadataRetriever
import android.os.Build
import android.os.PowerManager
import android.util.Log
import com.opsdesk.drive.ffi.DriveClient
import com.opsdesk.drive.ffi.DriveException
import com.opsdesk.drive.ffi.PhotoPlace
import com.opsdesk.drive.ffi.PhotoSearch
import com.opsdesk.drive.ffi.PhotoToSee
import com.opsdesk.drive.ffi.TransferProgress
import com.opsdesk.drive.ffi.hasPhotoModel
import com.opsdesk.drive.ffi.photoModel
import java.io.File
import java.text.NumberFormat
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.concurrent.thread
import org.json.JSONObject

/**
 * Finds photos by what they show. This phone looks at the photos itself, while it is charging. What it
 * finds is sealed and shared with the owner's other devices. Neither the photos nor the words of a search
 * are seen by the server.
 */
class PhotoFinder(private val context: Context) {
    private val dir = File(context.filesDir, "photo-search")
    private val config = File(dir, "config.json")
    private val again = File(dir, "again.json")
    private val statusFile = File(dir, "status.txt")
    private val tidied = File(dir, "tidied")
    private val packs = File(dir, "packs")
    private val modelFolder = File(context.filesDir, "photo-model")

    val on: Boolean get() = config.exists()
    val anyNetwork: Boolean get() = settings()?.optBoolean("any_network") ?: false
    val status: String get() = runCatching { statusFile.readText() }.getOrDefault("")

    /** Whether searches can be answered. */
    val ready: Boolean get() = on && hasPhotoModel(modelFolder.path)

    /** Has a sealed session of its own, as it also has to work while the app is locked. */
    fun turnOn(session: Session, anyNetwork: Boolean) {
        dir.mkdirs()
        config.replaceWith(session.sealed().put("any_network", anyNetwork).toString())
        again.delete()
        schedule(0)
    }

    fun turnOff() {
        config.delete()
        statusFile.delete()
        scheduler().cancel(CHARGING)
        scheduler().cancel(NOW)
    }

    /** Also gives back the room that the model takes. What was found stays, for the next time. */
    fun turnOffAndTidy() {
        turnOff()
        modelFolder.deleteRecursively()
    }

    /** Remove what this phone keeps for the account that signs out. */
    fun forgetHere() {
        turnOff()
        dir.deleteRecursively()
    }

    /** The server ended the session. Goes on when the same account signs in again. */
    fun interrupt(email: String) {
        val chosen = settings()?.let {
            JSONObject().put("server", it.optString("server")).put("email", email).put("any_network", anyNetwork)
        }
        forgetHere()
        chosen?.let {
            dir.mkdirs()
            runCatching { again.replaceWith(it.toString()) }
        }
    }

    fun resume(session: Session, email: String) {
        val chosen = runCatching { JSONObject(again.readText()) }.getOrNull() ?: return
        again.delete()
        if (chosen.optString("server") == session.server && chosen.optString("email").equals(email, true)) {
            turnOn(session, chosen.optBoolean("any_network"))
        }
    }

    /** Turn it off and remove what was found, from the server and so from all devices. */
    fun erase(drive: DriveClient) {
        turnOff()
        open(drive).use { it.erase() }
        dir.deleteRecursively()
        modelFolder.deleteRecursively()
    }

    fun open(drive: DriveClient): PhotoSearch =
        photoModel().let { drive.openPhotoSearch(packs.path, it.model, it.dimensions) }

    fun openModel() = PhotoModel(modelFolder)

    /** Android drops the jobs when someone stops the app in its settings. */
    fun goOn() {
        if (on && scheduler().getPendingJob(CHARGING) == null) schedule(0)
    }

    /** Without waiting for the charger. Android stops it after some minutes, and the rest follows as usual. */
    fun lookNow() {
        if (on) scheduler().schedule(job(NOW).build())
    }

    private fun schedule(wait: Long) {
        scheduler().schedule(
            job(CHARGING).setRequiresCharging(true).setMinimumLatency(wait).setPersisted(true).build()
        )
    }

    private fun job(id: Int) = JobInfo.Builder(id, ComponentName(context, PhotoFinderJob::class.java))
        .setRequiredNetworkType(if (anyNetwork) JobInfo.NETWORK_TYPE_ANY else JobInfo.NETWORK_TYPE_UNMETERED)

    private fun scheduler() = context.getSystemService(JobScheduler::class.java)

    private fun settings() = runCatching { JSONObject(config.readText()) }.getOrNull()

    private fun report(text: String) {
        if (on) runCatching { statusFile.writeText(text) }
    }

    /** Looks at photos until there are none left or it is [stopped], and comes back later. */
    fun run(stopped: () -> Boolean) {
        val settings = settings() ?: return
        val stop = { stopped() || !on }
        var wait = LATER
        try {
            val memory = context.getSystemService(ActivityManager::class.java)
            if (memory.isLowRamDevice) return report("This phone has too little memory for this. A PC can do it.")
            // Not closed here: the app may be using the same one.
            Session.fromSealed(settings).connect(context).let { drive ->
                if (!hasPhotoModel(modelFolder.path)) drive.fetchPhotoModel(modelFolder.path, download(stop))
                open(drive).use { search ->
                    search.refresh()
                    openModel().use { lookAtAll(drive, search, it, stop) }
                    if (!stop() && System.currentTimeMillis() - tidied.lastModified() > BETWEEN_TIDYING) {
                        search.tidy()
                        tidied.writeText("")
                    }
                }
            }
        } catch (e: DriveException.Cancelled) {
            wait = 0
        } catch (e: Exception) {
            report(problem(e))
        } finally {
            if (on) schedule(if (stopped()) 0 else wait)
        }
    }

    private fun lookAtAll(drive: DriveClient, search: PhotoSearch, model: PhotoModel, stop: () -> Boolean) {
        val originals = PhotoBackup(context).originals()
        while (true) {
            val progress = search.progress(true)
            val next = search.nextPhotos(AT_ONCE, true)
            if (next.isEmpty()) {
                return report(
                    if (progress.seen == 1uL) "1 photo can be found by what it shows."
                    else "${number(progress.seen)} photos and videos can be found by what they show."
                )
            }
            next.forEachIndexed { at, photo ->
                if (stop()) {
                    report("Goes on while this phone is charging.")
                    return search.store()
                }
                coolDown(stop)
                val all = number(progress.seen + progress.left)
                report("Looking at your photos on this phone: ${number(progress.seen + at.toUInt())} of $all")
                lookAt(drive, search, model, photo, originals)
            }
            search.store()
        }
    }

    private fun lookAt(
        drive: DriveClient, search: PhotoSearch, model: PhotoModel, photo: PhotoToSee,
        originals: Map<String, android.net.Uri>,
    ) {
        try {
            val here = originals[photo.content]
            if (photo.isVideo) {
                for ((second, frame) in moments(drive, photo, here)) {
                    search.add(photo.content, second.toUShort(), null, model.look(frame))
                }
            } else {
                val file = here?.let { uri ->
                    // It may have been deleted from the gallery, or access taken away.
                    runCatching { context.contentResolver.openInputStream(uri)?.use { it.readBytes() } }.getOrNull()
                } ?: drive.previewFile(photo.nodeId).data
                val picture = decodePicture(file, LARGEST, forModel = true)
                search.add(photo.content, null, placeOf(file), model.look(picture))
            }
        } catch (e: DriveException.Network) {
            throw e
        } catch (e: DriveException.Unauthorized) {
            throw e
        } catch (e: Exception) {
            // Cannot be opened here, is too large, or was deleted just now. Another device may still do it.
            // Only what kind of error it was, as a message could name the file.
            Log.w("PhotoFinder", "skipped one: ${e.javaClass.simpleName} at ${e.stackTrace.firstOrNull()?.methodName}")
            search.skip(photo.content)
        } catch (e: OutOfMemoryError) {
            search.skip(photo.content)
        }
    }

    /** Some pictures out of a video, with the second at which each is. */
    private fun moments(drive: DriveClient, photo: PhotoToSee, here: android.net.Uri?): List<Pair<Int, Bitmap>> {
        val reader = MediaMetadataRetriever()
        var remote: RemoteVideo? = null
        try {
            val opened = here != null && runCatching { reader.setDataSource(context, here) }.isSuccess
            if (!opened) reader.setDataSource(RemoteVideo(drive.openFile(photo.nodeId)).also { remote = it })
            val length = reader.extractMetadata(MediaMetadataRetriever.METADATA_KEY_DURATION)?.toLongOrNull() ?: 0
            val found = MOMENTS.mapNotNull { share ->
                val at = (length * share).toLong()
                val sync = MediaMetadataRetriever.OPTION_CLOSEST_SYNC
                val frame = if (Build.VERSION.SDK_INT >= 27) reader.getScaledFrameAtTime(at * 1000, sync, LARGEST, LARGEST)
                else reader.getFrameAtTime(at * 1000, sync)
                frame?.let { (at / 1000).coerceAtMost(UShort.MAX_VALUE.toLong()).toInt() to it }
            }.distinctBy { it.first }
            if (found.isEmpty()) throw java.io.IOException("no picture in the video")
            return found
        } finally {
            reader.release()
            remote?.close()
        }
    }

    private fun placeOf(file: ByteArray): PhotoPlace? = runCatching {
        val place = FloatArray(2)
        @Suppress("DEPRECATION")
        if (ExifInterface(file.inputStream()).getLatLong(place)) PhotoPlace(place[0], place[1]) else null
    }.getOrNull()

    /** A phone that is getting warm rests until it is not. */
    private fun coolDown(stop: () -> Boolean) {
        if (Build.VERSION.SDK_INT < 29) return
        val power = context.getSystemService(PowerManager::class.java)
        while (power.currentThermalStatus >= PowerManager.THERMAL_STATUS_MODERATE && !stop()) {
            report("Waits until this phone has cooled down.")
            Thread.sleep(5_000)
        }
    }

    private fun download(stop: () -> Boolean) = object : TransferProgress {
        private var shown = ULong.MAX_VALUE

        override fun onProgress(doneBytes: ULong, totalBytes: ULong): Boolean {
            val percent = doneBytes * 100u / totalBytes.coerceAtLeast(1u)
            if (percent != shown) {
                shown = percent
                val size = totalBytes / 1_000_000u
                report("Getting what photo search needs from your server: $percent% of $size MB")
            }
            return !stop()
        }
    }

    private fun problem(e: Exception) = when (e) {
        is DriveException.NotFound -> "Your server does not have photo search yet. Update the server first."
        is DriveException.OlderCopy -> "Waits until you decide about the older copy on the server. Open Files."
        is DriveException.Network -> "Goes on when the server can be reached."
        is DriveException.Unauthorized -> "Sign in again to go on."
        else -> plain(e)
    }

    private fun number(n: ULong) = NumberFormat.getIntegerInstance().format(n.toLong())

    companion object {
        const val MOST_HITS = 200u
        private const val AT_ONCE = 16u
        /** Large enough to be made smaller again in the way the model was trained with. */
        private const val LARGEST = 1024
        private val MOMENTS = listOf(0.1, 0.35, 0.6, 0.85)
        private const val LATER = 60 * 60 * 1000L
        private const val BETWEEN_TIDYING = 12 * 60 * 60 * 1000L
        const val CHARGING = 7201
        const val NOW = 7202
    }
}

class PhotoFinderJob : JobService() {
    @Volatile private var stopped = false

    override fun onStartJob(parameters: JobParameters): Boolean {
        // The one that is running comes back by itself.
        if (!running.compareAndSet(false, true)) return false
        thread(name = "photo-finder") {
            try {
                runCatching { PhotoFinder(applicationContext).run { stopped } }
            } finally {
                running.set(false)
                jobFinished(parameters, false)
            }
        }
        return true
    }

    override fun onStopJob(parameters: JobParameters): Boolean {
        stopped = true
        // It schedules the rest itself.
        return false
    }

    private companion object {
        val running = AtomicBoolean()
    }
}
