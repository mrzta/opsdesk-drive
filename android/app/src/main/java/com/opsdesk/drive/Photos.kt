package com.opsdesk.drive

import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.ColorSpace
import android.graphics.ImageDecoder
import android.graphics.Matrix
import android.media.ExifInterface
import android.media.MediaDataSource
import android.media.MediaMetadataRetriever
import android.net.Uri
import android.os.Build
import android.util.LruCache
import android.util.Size
import com.opsdesk.drive.ffi.DriveClient
import com.opsdesk.drive.ffi.NodeSummary
import com.opsdesk.drive.ffi.OpenFile
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.io.RandomAccessFile
import java.nio.ByteBuffer
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withPermit
import kotlinx.coroutines.withContext

fun isVideo(node: NodeSummary) = node.mimeType.startsWith("video/")

fun inPhotos(node: NodeSummary) = !node.isDir && (isPicture(node) || isVideo(node))

// As in IMG_20261227_181500.jpg, PXL_20261227_181500123.mp4 or IMG-20261227-WA0001.jpg.
private val DATED = Regex("(?<!\\d)((?:19|20)\\d\\d)([-_.]?)(0[1-9]|1[0-2])\\2(0[1-9]|[12]\\d|3[01])(?!\\d)")

/**
 * The day the picture was taken. If it does not say, the day in its name, which cameras put there, and
 * otherwise the day it was last changed in the drive.
 */
fun dayOf(node: NodeSummary): LocalDate {
    node.takenAt?.let { runCatching { LocalDate.ofEpochDay(Math.floorDiv(it, 86_400L)) }.getOrNull() }
        ?.takeIf { it <= LocalDate.now().plusDays(1) }?.let { return it }
    val named = DATED.find(node.name)?.destructured?.let { (year, _, month, day) ->
        runCatching { LocalDate.of(year.toInt(), month.toInt(), day.toInt()) }.getOrNull()
    }
    // A clock that was wrong is not a reason to show a picture above all others for years.
    return named?.takeIf { it <= LocalDate.now().plusDays(1) }
        ?: Instant.ofEpochSecond(node.updatedAt).atZone(ZoneId.systemDefault()).toLocalDate()
}

/** All pictures and videos of the drive, newest first. */
fun photosOf(nodes: List<NodeSummary>): List<Pair<LocalDate, List<NodeSummary>>> =
    nodes.filter(::inPhotos).groupBy(::dayOf).toSortedMap(reverseOrder())
        .map { (day, all) ->
            // Those that do not say when come after the others of their day.
            val newest = compareByDescending<NodeSummary> { it.takenAt ?: Long.MIN_VALUE }
            day to all.sortedWith(newest.thenByDescending { it.name }.thenBy { it.nodeId })
        }

/**
 * The right way up, and no larger than [largest] on either side whatever the picture says of itself.
 * [forModel] in the colours of ordinary screens, which is what the recognition model knows.
 */
fun decodePicture(bytes: ByteArray, largest: Int, forModel: Boolean = false): Bitmap {
    if (Build.VERSION.SDK_INT >= 28) {
        return ImageDecoder.decodeBitmap(ImageDecoder.createSource(ByteBuffer.wrap(bytes))) { decoder, info, _ ->
            val size = info.size
            val longest = maxOf(size.width, size.height)
            if (longest > largest) {
                decoder.setTargetSize(
                    (size.width.toLong() * largest / longest).toInt().coerceAtLeast(1),
                    (size.height.toLong() * largest / longest).toInt().coerceAtLeast(1),
                )
            }
            decoder.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
            if (forModel) decoder.setTargetColorSpace(ColorSpace.get(ColorSpace.Named.SRGB))
        }
    }
    val size = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeByteArray(bytes, 0, bytes.size, size)
    val options = BitmapFactory.Options().apply {
        inSampleSize = 1
        while (maxOf(size.outWidth, size.outHeight) / inSampleSize > largest) inSampleSize *= 2
    }
    val bitmap = BitmapFactory.decodeByteArray(bytes, 0, bytes.size, options) ?: throw IOException("not a picture")
    val degrees = runCatching {
        when (ExifInterface(bytes.inputStream()).getAttributeInt(ExifInterface.TAG_ORIENTATION, 0)) {
            ExifInterface.ORIENTATION_ROTATE_90 -> 90f
            ExifInterface.ORIENTATION_ROTATE_180 -> 180f
            ExifInterface.ORIENTATION_ROTATE_270 -> 270f
            else -> 0f
        }
    }.getOrDefault(0f)
    if (degrees == 0f) return bitmap
    return Bitmap.createBitmap(bitmap, 0, 0, bitmap.width, bitmap.height, Matrix().apply { postRotate(degrees) }, true)
}

/** Lets Android's player read a video while it is fetched and decrypted, so none of it is on disk. */
class RemoteVideo(private val file: OpenFile) : MediaDataSource() {
    private val size = file.sizeBytes().toLong()

    override fun getSize() = size

    override fun readAt(position: Long, buffer: ByteArray, offset: Int, length: Int): Int {
        if (position >= size) return -1
        if (length == 0) return 0
        val part = try {
            file.read(position.toULong(), length.toUInt())
        } catch (e: Exception) {
            // Also when it was closed while the player was still reading.
            throw IOException("could not read the video", e)
        }
        part.copyInto(buffer, offset)
        return if (part.isEmpty()) -1 else part.size
    }

    override fun close() = file.close()
}

/** A video that is already on this phone. */
class LocalVideo(path: File) : MediaDataSource() {
    private val file = RandomAccessFile(path, "r")

    override fun getSize() = file.length()

    @Synchronized
    override fun readAt(position: Long, buffer: ByteArray, offset: Int, length: Int): Int {
        file.seek(position)
        return file.read(buffer, offset, length)
    }

    override fun close() = file.close()
}

/** Small copies of pictures and videos, made once, sealed on this phone, and never sent anywhere. */
class Thumbnails(private val context: Context) {
    private val dir = File(context.noBackupFilesDir, "previews")
    private val recent = object : LruCache<String, Bitmap>(48 * 1024 * 1024) {
        override fun sizeOf(key: String, value: Bitmap) = value.byteCount
    }
    private val failed = HashSet<String>()
    private val atOnce = Semaphore(3)

    private fun key(id: String, version: ULong) = "$id-$version"

    fun ready(node: NodeSummary): Bitmap? = recent.get(key(node.nodeId, node.version))

    /** From this phone, or made from the file in the drive if there is a [drive] to ask. */
    suspend fun of(node: NodeSummary, drive: DriveClient?): Bitmap? {
        val key = key(node.nodeId, node.version)
        recent.get(key)?.let { return it }
        return withContext(Dispatchers.IO) {
            val file = File(dir, key)
            stored(file, key)?.let { return@withContext it.also { recent.put(key, it) } }
            if (drive == null || key in synchronized(failed) { failed.toSet() }) return@withContext null
            atOnce.withPermit {
                try {
                    val made = if (isVideo(node)) frameOf(drive, node) else {
                        if (node.sizeBytes > LARGEST_PICTURE) null else decodePicture(drive.previewFile(node.nodeId).data, SIDE)
                    }
                    if (made == null) synchronized(failed) { failed += key }
                    made?.also {
                        recent.put(key, it)
                        store(it, file, key)
                    }
                } catch (e: CancellationException) {
                    throw e
                } catch (e: com.opsdesk.drive.ffi.DriveException.Network) {
                    null
                } catch (e: Exception) {
                    synchronized(failed) { failed += key }
                    null
                }
            }
        }
    }

    /** While the original is still on this phone, so that it is not fetched back later. */
    fun fromPhone(id: String, version: ULong, original: Uri) {
        if (Build.VERSION.SDK_INT < 29) return
        runCatching {
            val small = context.contentResolver.loadThumbnail(original, Size(SIDE, SIDE), null)
            store(small, File(dir, key(id, version)), key(id, version))
        }
    }

    private fun frameOf(drive: DriveClient, node: NodeSummary): Bitmap? =
        RemoteVideo(drive.openFile(node.nodeId)).use { video ->
            val reader = MediaMetadataRetriever()
            try {
                reader.setDataSource(video)
                val sync = MediaMetadataRetriever.OPTION_CLOSEST_SYNC
                val frame = if (Build.VERSION.SDK_INT >= 27) reader.getScaledFrameAtTime(0, sync, SIDE, SIDE)
                else reader.getFrameAtTime(0, sync)
                frame?.let { smaller(it) }
            } finally {
                reader.release()
            }
        }

    private fun smaller(bitmap: Bitmap): Bitmap {
        val longest = maxOf(bitmap.width, bitmap.height)
        if (longest <= SIDE) return bitmap
        return Bitmap.createScaledBitmap(bitmap, bitmap.width * SIDE / longest, bitmap.height * SIDE / longest, true)
    }

    private fun stored(file: File, key: String): Bitmap? {
        if (!file.exists()) return null
        return runCatching {
            val bytes = ByteArrayOutputStream().also { SealedFile.open(file, it, "preview|$key") }.toByteArray()
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size)
        }.getOrNull()
    }

    private fun store(bitmap: Bitmap, file: File, key: String) {
        val bytes = ByteArrayOutputStream().also { bitmap.compress(Bitmap.CompressFormat.JPEG, 82, it) }.toByteArray()
        // Without room for it, it is made again next time.
        runCatching { SealedFile.seal(bytes.inputStream(), bytes.size.toLong(), file, "preview|$key") }
    }

    /** Removes those of files that are gone, and the oldest when there are too many. */
    fun tidy(nodes: List<NodeSummary>) {
        val known = nodes.mapTo(HashSet()) { key(it.nodeId, it.version) }
        // One that was just backed up may not be in the list yet.
        val recently = System.currentTimeMillis() - 24 * 60 * 60 * 1000L
        val (stay, go) = dir.listFiles().orEmpty().partition { it.name in known || it.lastModified() > recently }
        val tooMany = if (stay.size > MOST) stay.sortedBy { it.lastModified() }.take(stay.size - MOST) else emptyList()
        (go + tooMany).forEach { it.delete() }
    }

    fun forget() {
        recent.evictAll()
        synchronized(failed) { failed.clear() }
    }

    fun clear() {
        forget()
        dir.deleteRecursively()
    }

    private companion object {
        const val SIDE = 384
        const val MOST = 10_000
        val LARGEST_PICTURE = 50uL * 1024u * 1024u
    }
}
