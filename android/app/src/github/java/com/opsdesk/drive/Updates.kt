package com.opsdesk.drive

import android.content.Context
import java.io.File
import java.io.IOException
import java.net.URL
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

    class Release(val version: String, val address: String, val size: Long)

    /** The newest version there is, and the app of it if that is newer than this one. */
    class Newest(val version: String, val app: Release?)

    fun find(): Newest {
        val latest = JSONObject(connect(LATEST).inputStream.use { String(it.readBytes()) })
        val version = latest.getString("tag_name").removePrefix("v")
        if (!isOlder(BuildConfig.VERSION_NAME, version)) return Newest(version, null)
        // The app is added to a release some minutes after the release itself appears.
        val assets = latest.getJSONArray("assets")
        val asset = (0 until assets.length()).map(assets::getJSONObject).find { it.getString("name") == APK }
        return Newest(version, asset?.let { Release(version, it.getString("browser_download_url"), it.getLong("size")) })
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
