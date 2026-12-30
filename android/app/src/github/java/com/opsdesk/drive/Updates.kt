package com.opsdesk.drive

import android.app.job.JobInfo
import android.app.job.JobScheduler
import android.content.ComponentName
import android.content.Context
import android.os.Build
import java.io.File
import java.io.IOException
import java.net.URL
import java.time.Duration
import java.time.Instant
import javax.net.ssl.HttpsURLConnection
import org.json.JSONObject

/**
 * Finds and downloads new versions, as nothing else does for the app from GitHub. Android refuses an
 * update that is not signed with the key of the installed app.
 */
object Updates {
    const val HERE = true
    const val PAGE = "https://github.com/mrzta/opsdesk-drive/releases/latest"
    private const val LATEST = "https://api.github.com/repos/mrzta/opsdesk-drive/releases/latest"
    private const val APK = "OpsDeskDrive-android.apk"

    /** No other job of the app may have this number: the second would take the place of the first. */
    private const val JOB = 7501

    class Release(val version: String, val address: String, val size: Long, val since: Instant)

    /** The newest version there is, and the app of it if that is newer than this one. */
    class Newest(val version: String, val app: Release?)

    fun find(): Newest {
        val latest = JSONObject(connect(LATEST).inputStream.use { String(it.readBytes()) })
        val version = latest.getString("tag_name").removePrefix("v")
        if (!isOlder(BuildConfig.VERSION_NAME, version)) return Newest(version, null)
        // The app is added to a release some minutes after the release itself appears.
        val assets = latest.getJSONArray("assets")
        val asset = (0 until assets.length()).map(assets::getJSONObject).find { it.getString("name") == APK }
        return Newest(version, asset?.let {
            val since = Instant.parse(latest.getString("published_at"))
            Release(version, it.getString("browser_download_url"), it.getLong("size"), since)
        })
    }

    /**
     * Whether Android lets the app install its own updates without asking: from version 12 on, once the person
     * has allowed it to install any.
     */
    fun byItself(context: Context) = Build.VERSION.SDK_INT >= 31 && context.packageManager.canRequestPackageInstalls()

    /** The server updates itself in the night after a release, and the app a day later, as the server goes first. */
    fun isDue(release: Release, now: Instant): Boolean = Duration.between(release.since, now) >= Duration.ofDays(1)

    /** Has [UpdateJob] look once a day, when the phone lies unused on Wi-Fi. */
    fun goOn(context: Context) {
        val scheduler = context.getSystemService(JobScheduler::class.java)
        if (Build.VERSION.SDK_INT < 31 || scheduler.getPendingJob(JOB) != null) return
        scheduler.schedule(
            JobInfo.Builder(JOB, ComponentName(context, UpdateJob::class.java))
                .setPeriodic(Duration.ofDays(1).toMillis()).setPersisted(true)
                .setRequiredNetworkType(JobInfo.NETWORK_TYPE_UNMETERED).setRequiresDeviceIdle(true)
                .build()
        )
    }

    /** What is not a release, such as a build from a computer, is never older. */
    fun isOlder(version: String, than: String): Boolean {
        val mine = numbers(version) ?: return false
        val theirs = numbers(than) ?: return false
        return theirs.zip(mine).firstOrNull { (a, b) -> a != b }?.let { (a, b) -> a > b } ?: false
    }

    fun download(context: Context, release: Release, progress: (Int) -> Unit): File {
        val file = File(File(context.cacheDir, "open").apply { mkdirs() }, "update.apk")
        connect(release.address).inputStream.use { from ->
            file.outputStream().use { to ->
                val piece = ByteArray(64 * 1024)
                var done = 0L
                while (true) {
                    val read = from.read(piece)
                    if (read < 0) break
                    to.write(piece, 0, read)
                    done += read
                    progress((done * 100 / release.size).toInt())
                }
                if (done != release.size) throw IOException("the download is not complete")
            }
        }
        return file
    }

    private fun connect(address: String) = (URL(address).openConnection() as HttpsURLConnection).apply {
        connectTimeout = 20_000
        readTimeout = 60_000
        setRequestProperty("User-Agent", "OpsDeskDrive")
    }

    private fun numbers(version: String): List<Int>? =
        version.removePrefix("v").split('.').mapNotNull { it.toIntOrNull() }.takeIf { it.size == 3 }
}
