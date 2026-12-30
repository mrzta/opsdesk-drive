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
import android.net.ConnectivityManager
import android.net.Uri
import android.os.Build
import android.os.SystemClock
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
import java.time.YearMonth
import java.time.ZoneId
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withPermit
import kotlinx.coroutines.withContext

fun isVideo(node: NodeSummary) = node.mimeType.startsWith("video/")

/** Also those that this phone cannot show, such as raw files of a camera. An SVG is a drawing in words. */
fun isPhoto(node: NodeSummary) = node.mimeType.startsWith("image/") && node.mimeType != "image/svg+xml"

fun inPhotos(node: NodeSummary) = !node.isDir && (isPhoto(node) || isVideo(node))

/** What somebody hears who does not see the picture. */
fun describe(node: NodeSummary): String {
    val taken = node.datedAt?.let { java.time.LocalDateTime.ofEpochSecond(it, 0, java.time.ZoneOffset.UTC) }
    val time = java.time.format.DateTimeFormatter.ofLocalizedDateTime(
        java.time.format.FormatStyle.LONG, java.time.format.FormatStyle.SHORT,
    )
    return (if (isVideo(node)) "Video" else "Photo") + ", " + (taken?.format(time) ?: node.name) +
        if (node.starred) ", starred" else ""
}

/** When the photo was taken. If nothing says when, the day it came into the drive. */
fun dayOf(node: NodeSummary): LocalDate {
    // A clock that was wrong is not a reason to show a picture above all others for years.
    val said = node.datedAt?.let { runCatching { LocalDate.ofEpochDay(Math.floorDiv(it, 86_400L)) }.getOrNull() }
    return said?.takeIf { it <= LocalDate.now().plusDays(1) }
        ?: Instant.ofEpochSecond(node.addedAt).atZone(ZoneId.systemDefault()).toLocalDate()
}

class Day(val date: LocalDate, val photos: List<NodeSummary>)

/** By day, the newest first. */
fun daysOf(photos: List<NodeSummary>): List<Day> =
    photos.groupBy(::dayOf).toSortedMap(reverseOrder()).map { (day, all) ->
        // Those that do not say when come after the others of their day.
        val newest = compareByDescending<NodeSummary> { it.datedAt ?: Long.MIN_VALUE }
        Day(day, all.sortedWith(newest.thenByDescending { it.name }.thenBy { it.nodeId }))
    }

/** A line or a tile of the timeline. */
sealed interface Cell { val key: String }
class MonthCell(val month: YearMonth) : Cell { override val key = "m$month" }
class DayCell(val day: Day) : Cell { override val key = "d${day.date}" }
class PhotoCell(val node: NodeSummary, val date: LocalDate) : Cell { override val key get() = node.nodeId }

/** The timeline from top to bottom. With small tiles, days would mostly be gaps, so there are only months. */
fun cellsOf(days: List<Day>, onlyMonths: Boolean): List<Cell> {
    val cells = ArrayList<Cell>()
    var month: YearMonth? = null
    for (day in days) {
        val its = YearMonth.from(day.date)
        if (its != month) cells += MonthCell(its)
        month = its
        if (!onlyMonths) cells += DayCell(day)
        day.photos.mapTo(cells) { PhotoCell(it, day.date) }
    }
    return cells
}

/** Photos of this day in earlier years. */
class Memory(val years: Int, val photos: List<NodeSummary>) {
    val title get() = if (years == 1) "1 year ago" else "$years years ago"
    val cover get() = coverOf(photos)
}

/** A photo is there at once, while a video may first have to be opened. */
fun coverOf(photos: List<NodeSummary>) = photos.firstOrNull { !isVideo(it) } ?: photos[0]

fun memoriesOf(days: List<Day>, today: LocalDate = LocalDate.now()): List<Memory> =
    days.filter { it.date.year < today.year && it.date.month == today.month && it.date.dayOfMonth == today.dayOfMonth }
        .map { day -> Memory(today.year - day.date.year, day.photos.filter { it.datedAt != null }) }
        .filter { it.photos.isNotEmpty() }

/** Photos that belong together. One that people made is a name in the photos' own sealed details. */
class Album(val name: String, val own: Boolean, val photos: List<NodeSummary>)

private val WHATSAPP = Regex("^(IMG|VID)-\\d{8}-WA\\d+.*", RegexOption.IGNORE_CASE)

/** Those that the app finds by itself come first, then the person's own by name. */
fun albumsOf(days: List<Day>): List<Album> {
    val photos = days.flatMap { it.photos }
    val found = listOf<Pair<String, (NodeSummary) -> Boolean>>(
        "Starred" to { it.starred },
        "Videos" to ::isVideo,
        "Screenshots" to { it.name.startsWith("Screenshot", ignoreCase = true) },
        "WhatsApp" to { WHATSAPP.matches(it.name) },
    ).map { (name, belongs) -> Album(name, false, photos.filter(belongs)) }.filter { it.photos.isNotEmpty() }
    val own = sortedMapOf<String, MutableList<NodeSummary>>(String.CASE_INSENSITIVE_ORDER.thenBy { it })
    for (photo in photos) photo.albums.forEach { own.getOrPut(it) { mutableListOf() } += photo }
    return found + own.map { (name, its) -> Album(name, true, its) }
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
    /** Why the last part did not come, which the player does not tell. */
    @Volatile var problem: Exception? = null
        private set

    override fun getSize() = size

    override fun readAt(position: Long, buffer: ByteArray, offset: Int, length: Int): Int {
        if (position >= size) return -1
        if (length == 0) return 0
        val part = try {
            file.read(position.toULong(), length.toUInt())
        } catch (e: Exception) {
            // Also when it was closed while the player was still reading.
            problem = e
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

/**
 * Small copies of pictures and videos. The first device that has one makes it, and stores it sealed in the
 * drive for the others. Here they are kept sealed as well.
 */
class Thumbnails(private val context: Context) {
    private val dir = File(context.noBackupFilesDir, "previews")
    private val recent = object : LruCache<String, Bitmap>(64 * 1024 * 1024) {
        override fun sizeOf(key: String, value: Bitmap) = value.width * value.height * 4
    }
    private val failed = HashSet<String>()
    private val network = context.getSystemService(ConnectivityManager::class.java)
    private val atOnce = Semaphore(3)

    /** One that a tile on screen waits for. */
    private class Asked(val node: NodeSummary, val drive: DriveClient) {
        val answer = CompletableDeferred<ByteArray?>()
    }

    private val asked = ArrayList<Asked>()
    private val asking = Semaphore(2)
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    /** Stays the same when a photo is starred, renamed or put into an album. */
    private fun key(node: NodeSummary) = node.contentId.ifEmpty { olderKey(node) }

    private fun olderKey(node: NodeSummary) = "${node.nodeId}-${node.version}"

    /** For the smallest tiles, a quarter of the size is enough, and four times as many fit into the memory. */
    fun ready(node: NodeSummary, tiny: Boolean = false): Bitmap? =
        recent.get(key(node)) ?: if (tiny) recent.get(key(node) + TINY) else null

    /** From this phone, from the drive, or made from the whole file if there is a [drive] to ask. */
    suspend fun of(node: NodeSummary, drive: DriveClient?, tiny: Boolean = false): Bitmap? {
        val key = key(node)
        ready(node, tiny)?.let { return it }
        if (tiny) {
            val bytes = withContext(Dispatchers.IO) { kept(key) }
            if (bytes != null) return withContext(Dispatchers.IO) { shown(bytes, 2)?.also { recent.put(key + TINY, it) } }
        }
        return withContext(Dispatchers.IO) {
            stored(key)?.let { return@withContext it.also { recent.put(key, it) } }
            // As earlier versions of the app kept it.
            kept(olderKey(node))?.let { bytes ->
                store(bytes, key)
                File(dir, olderKey(node)).delete()
                drive?.runCatching { storePhotoPreview(node.nodeId, bytes) }
                return@withContext shown(bytes)?.also { recent.put(key, it) }
            }
            if (drive == null || key in synchronized(failed) { failed.toSet() }) return@withContext null
            try {
                fetched(node, drive)?.let { bytes ->
                    shown(bytes, if (tiny) 2 else 1)?.let {
                        recent.put(if (tiny) key + TINY else key, it)
                        store(bytes, key)
                        return@withContext it
                    }
                }
                // Another device may have made one by the time there is a connection that costs nothing.
                if (network.isActiveNetworkMetered && (isVideo(node) || node.sizeBytes > SMALL_PICTURE)) return@withContext null
                atOnce.withPermit {
                    val made = if (isVideo(node)) frameOf(drive, node) else {
                        if (node.sizeBytes > LARGEST_PICTURE) null else decodePicture(drive.previewFile(node.nodeId).data, SIDE)
                    }
                    if (made == null) synchronized(failed) { failed += key }
                    made?.also {
                        recent.put(key, it)
                        val bytes = jpeg(it)
                        store(bytes, key)
                        // So that no other device has to fetch the whole file for it.
                        runCatching { drive.storePhotoPreview(node.nodeId, bytes) }
                    }
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: com.opsdesk.drive.ffi.DriveException.InvalidArgument) {
                // Too large to open in memory.
                synchronized(failed) { failed += key }
                null
            } catch (e: com.opsdesk.drive.ffi.DriveException) {
                // The server or the way there. It is asked again the next time.
                null
            } catch (e: Exception) {
                synchronized(failed) { failed += key }
                null
            }
        }
    }

    /** With all others that are waited for at the same moment, in one request. */
    private suspend fun fetched(node: NodeSummary, drive: DriveClient): ByteArray? {
        val mine = Asked(node, drive)
        synchronized(asked) { asked += mine }
        scope.launch {
            delay(20)
            asking.withPermit { answerSome() }
        }
        try {
            return mine.answer.await()
        } finally {
            // Scrolled away before its turn came.
            synchronized(asked) { asked -= mine }
        }
    }

    /** From the whole [picture], which somebody has opened anyway. */
    suspend fun make(node: NodeSummary, picture: Bitmap, drive: DriveClient?) = withContext(Dispatchers.IO) {
        val key = key(node)
        if (drive == null || recent.get(key) != null || File(dir, key).exists()) return@withContext
        runCatching {
            val bytes = jpeg(smaller(picture))
            store(bytes, key)
            drive.storePhotoPreview(node.nodeId, bytes)
        }
    }

    private fun answerSome() {
        // What came on screen last is what the person looks at now.
        val some = synchronized(asked) {
            val drive = asked.lastOrNull()?.drive ?: return
            asked.filter { it.drive === drive }.takeLast(AT_ONCE).also { asked -= it.toSet() }
        }
        runCatching { some[0].drive.photoPreviews(some.map { it.node.nodeId }) }.onSuccess { found ->
            val pictures = found.associate { it.nodeId to it.picture }
            some.forEach { it.answer.complete(pictures[it.node.nodeId]) }
        }.onFailure { problem -> some.forEach { it.answer.completeExceptionally(problem) } }
    }

    /** From the original on this phone, so that nobody has to fetch it back for this. */
    fun ofPhone(original: Uri): ByteArray? {
        if (Build.VERSION.SDK_INT < 29) return null
        return runCatching { jpeg(context.contentResolver.loadThumbnail(original, Size(SIDE, SIDE), null)) }.getOrNull()
    }

    /** [hash] is the BLAKE3 hash of the whole file. */
    fun keep(hash: String, picture: ByteArray) = store(picture, hash.take(32))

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

    private fun stored(key: String): Bitmap? = kept(key)?.let(::shown)

    private fun kept(key: String): ByteArray? {
        val file = File(dir, key)
        if (!file.exists()) return null
        return runCatching { ByteArrayOutputStream().also { SealedFile.open(file, it, "preview|$key") }.toByteArray() }.getOrNull()
    }

    /** Straight into the memory of the graphics chip, so that scrolling does not wait for it. */
    private fun shown(picture: ByteArray, less: Int = 1): Bitmap? = BitmapFactory.decodeByteArray(
        picture, 0, picture.size,
        BitmapFactory.Options().apply {
            inPreferredConfig = Bitmap.Config.HARDWARE
            inSampleSize = less
        },
    )

    private fun jpeg(bitmap: Bitmap): ByteArray {
        for (quality in intArrayOf(80, 65, 45, 25)) {
            val bytes = ByteArrayOutputStream().also { bitmap.compress(Bitmap.CompressFormat.JPEG, quality, it) }
            if (bytes.size() <= LARGEST_PREVIEW || quality == 25) return bytes.toByteArray()
        }
        throw IllegalStateException()
    }

    private fun store(picture: ByteArray, key: String) {
        // Without room for it, it is fetched or made again next time.
        runCatching { SealedFile.seal(picture.inputStream(), picture.size.toLong(), File(dir, key), "preview|$key") }
    }

    /** Removes those of files that are gone, and the oldest when there are too many. Not each time, as it takes a while. */
    fun tidy(nodes: List<NodeSummary>) {
        val now = SystemClock.elapsedRealtime()
        if (tidied != 0L && now - tidied < 6 * 60 * 60_000L) return
        tidied = now
        val known = nodes.filter(::inPhotos).flatMapTo(HashSet()) { listOf(key(it), olderKey(it)) }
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

    @Volatile private var tidied = 0L

    private companion object {
        const val SIDE = 480
        /** What a tile may cost with a connection that is paid for by the amount. */
        val SMALL_PICTURE = 1024uL * 1024u
        const val TINY = "-tiny"
        const val MOST = 20_000
        const val AT_ONCE = 60
        const val LARGEST_PREVIEW = 60_000
        val LARGEST_PICTURE = 50uL * 1024u * 1024u
    }
}

/** The photos as they were last listed, sealed on this phone, to show them at once and without a connection. */
class KeptPhotos(context: Context) {
    private val file = File(context.noBackupFilesDir, "photo-list")
    private var written: List<NodeSummary>? = null

    fun load(account: String): List<NodeSummary> = runCatching {
        val text = ByteArrayOutputStream().also { SealedFile.open(file, it, label(account)) }.toString("UTF-8")
        val all = org.json.JSONArray(text)
        (0 until all.length()).map { at ->
            val it = all.getJSONArray(at)
            val albums = it.getJSONArray(9)
            NodeSummary(
                nodeId = it.getString(0), parentId = it.getString(1).ifEmpty { null }, isDir = false,
                name = it.getString(2), path = it.getString(3), sizeBytes = it.getLong(4).toULong(),
                mimeType = it.getString(5), version = it.getLong(6).toULong(), updatedAt = it.getLong(7),
                addedAt = it.getLong(7), takenAt = null, datedAt = if (it.isNull(8)) null else it.getLong(8),
                starred = it.getBoolean(10), albums = (0 until albums.length()).map(albums::getString),
                contentId = it.getString(11),
            )
        }
    }.getOrDefault(emptyList())

    /** [still] is false once somebody has signed out, who must not leave anything here. */
    @Synchronized
    fun store(account: String, photos: List<NodeSummary>, still: () -> Boolean) {
        if (photos == written || !still()) return
        val all = org.json.JSONArray()
        for (photo in photos) all.put(
            org.json.JSONArray().put(photo.nodeId).put(photo.parentId.orEmpty()).put(photo.name).put(photo.path)
                .put(photo.sizeBytes.toLong()).put(photo.mimeType).put(photo.version.toLong()).put(photo.addedAt)
                .put(photo.datedAt ?: org.json.JSONObject.NULL).put(org.json.JSONArray(photo.albums)).put(photo.starred)
                .put(photo.contentId)
        )
        val bytes = all.toString().toByteArray()
        runCatching { SealedFile.seal(bytes.inputStream(), bytes.size.toLong(), file, label(account)) }
            .onSuccess { written = photos }
    }

    @Synchronized
    fun clear() {
        written = null
        file.delete()
    }

    private fun label(account: String) = "photo-list|$account"
}
