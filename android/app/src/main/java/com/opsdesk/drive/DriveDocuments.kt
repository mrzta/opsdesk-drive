package com.opsdesk.drive

import android.app.job.JobInfo
import android.app.job.JobParameters
import android.app.job.JobScheduler
import android.app.job.JobService
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.database.Cursor
import android.database.MatrixCursor
import android.net.Uri
import android.os.Bundle
import android.os.CancellationSignal
import android.os.Handler
import android.os.HandlerThread
import android.os.ParcelFileDescriptor
import android.provider.DocumentsContract
import android.provider.DocumentsContract.Document
import android.provider.DocumentsContract.Root
import android.provider.DocumentsProvider
import android.webkit.MimeTypeMap
import com.opsdesk.drive.ffi.ContentHash
import com.opsdesk.drive.ffi.DriveClient
import com.opsdesk.drive.ffi.DriveException
import com.opsdesk.drive.ffi.NodeSummary
import java.io.File
import java.io.FileNotFoundException
import java.security.MessageDigest
import java.util.UUID
import java.util.concurrent.Executors
import kotlin.concurrent.thread
import org.json.JSONObject

/** A document that another app saved and that is not in the drive yet. [broken] if that app did not finish it. */
class WaitingDocument(val name: String, val broken: Boolean)

/**
 * Puts the drive in Android's Files app and in the pickers of other apps.
 *
 * A new document stays on the phone, as `new:<uuid>`, until whoever writes it closes it. It is then encrypted,
 * and uploaded as soon as the server can be reached. Its record stays behind, so that the ID that other apps
 * hold keeps working.
 */
class DriveDocuments : DocumentsProvider() {
    /**
     * A document made on this phone. [node] is set once it is uploaded. It is [ready] while it has whole contents
     * and nobody is writing, and [broken] if it never got any.
     */
    private class Made(
        val name: String, val parent: String?, val mime: String, val owner: String,
        val ready: Boolean, val node: String?, val size: Long?, val broken: Boolean,
    ) {
        fun with(
            name: String = this.name, parent: String? = this.parent, ready: Boolean = this.ready,
            node: String? = this.node, size: Long? = this.size, broken: Boolean = false,
        ) = Made(name, parent, mime, owner, ready, node, size, broken)
    }

    private class Writer(var open: Int = 0, var failed: Boolean = false)

    private class Live(val token: String, val owner: String, val drive: DriveClient) {
        private var listed: Pair<Long, List<NodeSummary>>? = null

        /** Kept for a moment, as the Files app asks about one document at a time. */
        @Synchronized
        fun nodes(): List<NodeSummary> {
            listed?.let { (at, nodes) -> if (System.nanoTime() - at < 3_000_000_000) return nodes }
            return drive.listNodes().also { listed = System.nanoTime() to it }
        }

        @Synchronized
        fun changed() {
            listed = null
        }
    }

    private val retries = Executors.newSingleThreadExecutor()
    private lateinit var writes: Handler
    private var current: Live? = null

    /** Open writers by document. Its lock is also for the files of new documents. */
    private val writers = HashMap<String, Writer>()
    /** Being uploaded now. */
    private val sending = HashSet<String>()

    private val records get() = File(context!!.filesDir, "documents")
    private val session get() = File(context!!.filesDir, "session.json")

    override fun onCreate(): Boolean {
        // Closing a document uploads it, which must not happen on the main thread.
        writes = Handler(HandlerThread("documents").apply { start() }.looper)
        here = this
        // Of a write that Android ended.
        records.listFiles()?.filter { it.extension == "tmp" }?.forEach { it.delete() }
        return true
    }

    override fun queryRoots(projection: Array<String>?): Cursor {
        val cursor = MatrixCursor(projection ?: ROOT_COLUMNS)
        cursor.newRow()
            .add(Root.COLUMN_ROOT_ID, TOP)
            .add(Root.COLUMN_DOCUMENT_ID, TOP)
            .add(Root.COLUMN_TITLE, "OpsDesk Drive")
            .add(Root.COLUMN_SUMMARY, if (session.exists()) null else CLOSED)
            .add(Root.COLUMN_FLAGS, Root.FLAG_SUPPORTS_CREATE or Root.FLAG_SUPPORTS_IS_CHILD)
            .add(Root.COLUMN_ICON, R.mipmap.ic_launcher)
        return cursor
    }

    override fun queryDocument(documentId: String, projection: Array<String>?): Cursor = asking {
        val cursor = MatrixCursor(projection ?: DOCUMENT_COLUMNS)
        val made = made(documentId)
        when {
            documentId == TOP -> cursor.add(TOP, "OpsDesk Drive", Document.MIME_TYPE_DIR, null, null, true, false)
            made != null && made.node == null -> cursor.addWaiting(documentId, made)
            else -> cursor.addNode(documentId, node(documentId))
        }
        cursor
    }

    override fun queryChildDocuments(parentId: String, projection: Array<String>?, sortOrder: String?): Cursor {
        val cursor = MatrixCursor(projection ?: DOCUMENT_COLUMNS)
        try {
            asking {
                val nodes = live().nodes()
                val parent = parentId.takeIf { it != TOP }
                val made = allMade()
                val names = made.filter { it.value.node != null }.entries.associate { it.value.node to it.key }
                nodes.filter { it.parentId == parent }.forEach { cursor.addNode(names[it.nodeId] ?: it.nodeId, it) }
                val folders = nodes.filter { it.isDir }.mapTo(HashSet()) { it.nodeId }
                // One whose folder has gone shows at the top, which is also where it uploads to.
                made.filter { (_, it) -> it.node == null && it.parent?.takeIf(folders::contains) == parent }
                    .forEach { (id, it) -> cursor.addWaiting(id, it) }
            }
            retries.execute { runCatching { sendAll(live()) } }
        } catch (e: FileNotFoundException) {
            // An empty folder would look like lost files, so say what went wrong.
            cursor.extras = Bundle().apply { putString(DocumentsContract.EXTRA_ERROR, e.message) }
        }
        cursor.setNotificationUri(context!!.contentResolver, childrenOf(parentId))
        return cursor
    }

    /** This decides what a folder that was handed out covers, so anything unknown is not in it. */
    override fun isChildDocument(parentId: String, documentId: String): Boolean = runCatching {
        val parents = live().nodes().associate { it.nodeId to it.parentId }
        val made = made(documentId)
        val waiting = made != null && made.node == null
        val id = made?.node ?: documentId
        if (!waiting && id !in parents) return false
        if (parentId == TOP) return true
        val first = if (waiting) made.parent else parents[id]
        generateSequence(first) { parents[it] }.take(parents.size + 1).any { it == parentId }
    }.getOrDefault(false)

    override fun openDocument(id: String, mode: String, signal: CancellationSignal?): ParcelFileDescriptor = asking {
        if ('w' !in mode) return@asking openCopy(id)
        val data = data(id)
        val flags = ParcelFileDescriptor.parseMode(mode) or
            if (mode == "w") ParcelFileDescriptor.MODE_TRUNCATE else 0
        synchronized(writers) {
            val made = made(id)?.takeIf { it.node == null }
                ?: throw FileNotFoundException("Files already in the drive are read-only here. Save a new copy instead.")
            if (id in sending) throw FileNotFoundException("This file is on its way into the drive. Save a new copy instead.")
            if (id !in writers && !data.exists()) {
                if (flags and ParcelFileDescriptor.MODE_TRUNCATE == 0 && sealed(id).exists()) {
                    data.outputStream().use { SealedFile.open(sealed(id), it, id) }
                } else data.writeBytes(ByteArray(0))
            }
            save(id, made.with(ready = false))
            writers.getOrPut(id, ::Writer).open++
        }
        try {
            ParcelFileDescriptor.open(data, flags, writes) { closed(id, it == null) }
        } catch (e: java.io.IOException) {
            closed(id, false)
            throw e
        }
    }

    /** Unlinked as soon as it is open, so that no readable copy stays behind. */
    private fun openCopy(id: String): ParcelFileDescriptor {
        val copy = copyPlace()
        try {
            val waiting = synchronized(writers) {
                (made(id)?.node == null && id.startsWith(NEW)).also { if (it) contents(id, copy) }
            }
            if (!waiting) live().drive.downloadFile(made(id)?.node ?: id, copy.path)
            return ParcelFileDescriptor.open(copy, ParcelFileDescriptor.MODE_READ_ONLY)
        } finally {
            copy.delete()
        }
    }

    private fun copyPlace() =
        File(File(context!!.cacheDir, "documents").apply { mkdirs() }, UUID.randomUUID().toString())

    private fun closed(id: String, ok: Boolean) {
        runCatching {
            synchronized(writers) {
                val writer = writers[id] ?: return@synchronized
                writer.open--
                writer.failed = writer.failed || !ok
                if (writer.open > 0) return@synchronized
                writers.remove(id)
                // Gone if it was deleted while it was being written.
                val made = made(id) ?: return@synchronized
                if (writer.failed) {
                    // What it held before that is still whole.
                    data(id).delete()
                    val before = sealed(id).exists()
                    save(id, made.with(ready = before, broken = !before))
                } else written(id, made)
            }
        }
        context!!.contentResolver.notifyChange(DocumentsContract.buildDocumentUri(AUTHORITY, id), null)
        refreshAll()
        // Whatever becomes of this try and of the app, it is sent.
        DocumentsJob.ask(context!!)
        retries.execute { runCatching { sendAll(live()) } }
    }

    /** The caller holds the lock. */
    private fun written(id: String, made: Made) {
        val data = data(id)
        val size = data.length()
        // What is there from before is worth nothing any more, also if there is no room to encrypt this.
        sealed(id).delete()
        save(id, made.with(ready = true, size = size))
        data.inputStream().use { SealedFile.seal(it, size, sealed(id), id) }
        data.delete()
    }

    /** The whole contents of one that waits. The caller holds the lock. */
    private fun contents(id: String, to: File) {
        if (data(id).exists()) data(id).copyTo(to, overwrite = true)
        else to.outputStream().use { SealedFile.open(sealed(id), it, id) }
    }

    /** Uploads whatever waits, and says whether nothing is left that could go. */
    private fun sendAll(live: Live): Boolean {
        val now = System.currentTimeMillis()
        val all = synchronized(writers) {
            for ((id, it) in allMade(live)) if (it.node == null && id !in writers && id !in sending) {
                val data = data(id).takeIf { file -> file.exists() } ?: continue
                val quietFor = now - data.lastModified()
                when {
                    // From a version that did not encrypt these, or there was no room for it.
                    it.ready -> runCatching { written(id, it) }
                    // Android ended this app while the other one was writing, which could go on.
                    data.length() > 0 && !it.broken && quietFor > HOUR -> runCatching { written(id, it) }
                    // Somebody chose a place and a name, and nothing came.
                    data.length() == 0L && quietFor > 24 * HOUR ->
                        if (sealed(id).exists()) {
                            data.delete()
                            save(id, it.with(ready = true))
                        } else forget(id)
                }
            }
            allMade(live).filter { (id, it) -> it.ready && it.node == null && id !in writers }.keys
        }
        val left = all.count { id -> runCatching { send(id, live) }.isFailure }
        if (left < all.size) refreshAll()
        return left == 0
    }

    private fun send(id: String, live: Live) {
        val copy = copyPlace()
        val made = synchronized(writers) {
            val made = made(id, live)?.takeIf { it.ready && it.node == null && id !in writers } ?: return
            if (!sending.add(id)) return
            made
        }
        try {
            synchronized(writers) { contents(id, copy) }
            live.changed()
            val nodes = live.nodes()
            val parent = made.parent?.takeIf { folder -> nodes.any { it.isDir && it.nodeId == folder } }
            val siblings = nodes.filter { it.parentId == parent }
            // An earlier try may have got there without hearing of it.
            val content = hashOf(copy).take(32)
            val before = siblings.find { !it.isDir && it.contentId == content && nameKey(it.name) == nameKey(made.name) }
            val name = freeName(made.name, siblings.mapTo(HashSet()) { nameKey(it.name) })
            val node = before?.nodeId ?: live.drive.upload(copy, name, made.mime, parent).nodeId
            live.changed()
            val gone = synchronized(writers) {
                if (record(id).exists()) {
                    save(id, made.with(name = before?.name ?: name, parent = parent, node = node))
                    sealed(id).delete()
                    data(id).delete()
                    false
                } else true
            }
            // Deleted while it was on its way.
            if (gone) live.drive.deleteNode(node)
        } finally {
            copy.delete()
            synchronized(writers) { sending -= id }
        }
    }

    private fun hashOf(file: File) = ContentHash().use { hash ->
        file.inputStream().use { from ->
            val part = ByteArray(1024 * 1024)
            while (true) {
                val read = from.read(part)
                if (read < 0) break
                hash.add(if (read == part.size) part else part.copyOf(read))
            }
        }
        hash.hex()
    }

    private fun forget(id: String) {
        record(id).delete()
        data(id).delete()
        sealed(id).delete()
    }

    private fun waiting(live: Live) =
        allMade(live).values.filter { it.node == null }.map { WaitingDocument(it.name, it.broken) }

    /** Also takes back what other apps may open, as that would come back with the next person who signs in. */
    private fun signedOut() {
        synchronized(writers) {
            records.deleteRecursively()
            writers.clear()
        }
        synchronized(this) { current = null }
        val all = Uri.parse("content://$AUTHORITY/")
        context!!.revokeUriPermission(all, Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION)
        refreshAll()
        context!!.contentResolver.notifyChange(DocumentsContract.buildRootsUri(AUTHORITY), null)
    }

    override fun createDocument(parentId: String, mimeType: String, displayName: String): String = asking {
        val live = live()
        val parent = parentId.takeIf { it != TOP }
        // Without a connection, something can still be saved at the top, and gets its place later.
        val nodes = if (parent != null) live.nodes() else runCatching { live.nodes() }.getOrDefault(emptyList())
        if (parent != null && nodes.none { it.isDir && it.nodeId == parent }) {
            throw FileNotFoundException("That folder is no longer there.")
        }
        val id = if (mimeType == Document.MIME_TYPE_DIR) {
            live.drive.createFolder(displayName, parent).also { live.changed() }
        } else {
            val id = NEW + UUID.randomUUID()
            val taken = nodes.filter { it.parentId == parent }.mapTo(HashSet()) { nameKey(it.name) }
            allMade().values.filter { it.node == null && it.parent == parent }.mapTo(taken) { nameKey(it.name) }
            records.mkdirs()
            data(id).writeBytes(ByteArray(0))
            save(id, Made(freeName(displayName, taken), parent, mimeType, live.owner, false, null, null, false))
            id
        }
        context!!.contentResolver.notifyChange(childrenOf(parentId), null)
        id
    }

    override fun deleteDocument(id: String) = asking {
        if (id == TOP) throw FileNotFoundException("The drive itself can't be deleted.")
        synchronized(writers) {
            val made = made(id)
            if (made != null && made.node == null) {
                forget(id)
            } else {
                val live = live()
                live.drive.trashWithContents(made?.node ?: id)
                live.changed()
                if (made != null) record(id).delete()
            }
        }
        revokeDocumentPermission(id)
        refreshAll()
    }

    // --- What is behind an ID ---

    private fun node(id: String): NodeSummary {
        val node = made(id)?.node ?: id
        return live().nodes().find { it.nodeId == node } ?: throw FileNotFoundException("That is no longer there.")
    }

    /** Only a real UUID becomes part of a path. */
    private fun file(id: String, extension: String): File {
        val uuid = runCatching { UUID.fromString(id.removePrefix(NEW)) }.getOrNull()
        if (!id.startsWith(NEW) || uuid == null) throw FileNotFoundException("not a new document")
        return File(records, "$uuid.$extension")
    }

    private fun record(id: String) = file(id, "json")

    /** While it is being written, as Android hands this file to the other app. */
    private fun data(id: String) = file(id, "data")

    private fun sealed(id: String) = file(id, "sealed")

    /** Only of the account that is signed in, so that it never ends up in another one. */
    private fun made(id: String, live: Live? = null): Made? {
        if (!id.startsWith(NEW)) return null
        val json = runCatching { JSONObject(record(id).readText()) }.getOrNull() ?: return null
        val text = { name: String -> if (json.isNull(name)) null else json.getString(name) }
        val made = Made(
            json.getString("name"), text("parent"), json.getString("mime"), json.getString("owner"),
            json.getBoolean("ready"), text("node_id"), json.optLong("size", -1).takeIf { it >= 0 },
            json.optBoolean("broken"),
        )
        return made.takeIf { it.owner == (live ?: live()).owner }
    }

    private fun save(id: String, made: Made) = record(id).replaceWith(
        JSONObject().put("name", made.name).put("parent", made.parent ?: JSONObject.NULL).put("mime", made.mime)
            .put("owner", made.owner).put("ready", made.ready).put("node_id", made.node ?: JSONObject.NULL)
            .put("size", made.size).put("broken", made.broken).toString()
    )

    private fun allMade(live: Live? = null): Map<String, Made> =
        records.listFiles().orEmpty().filter { it.extension == "json" }
            .mapNotNull { file -> (NEW + file.nameWithoutExtension).let { id -> made(id, live)?.let { id to it } } }.toMap()

    @Synchronized
    private fun live(): Live {
        val saved = SessionStore(context!!).load() ?: throw FileNotFoundException(CLOSED)
        current?.let { if (it.token == saved.token) return it }
        return live(saved, saved.connect(context!!)).also { current = it }
    }

    private fun live(session: Session, drive: DriveClient): Live {
        // By the account, as a new password or new keys must not strand what is still to be uploaded.
        val email = SessionStore(context!!).email.lowercase()
        val owner = MessageDigest.getInstance("SHA-256")
            .digest("opsdesk-drive android documents owner v3\u0000${session.server}\u0000$email".toByteArray())
            .joinToString("") { "%02x".format(it) }
        return Live(session.token, owner, drive)
    }

    /** Android shows the message of this one kind of error to the person. */
    private fun <T> asking(work: () -> T): T = try {
        work()
    } catch (e: FileNotFoundException) {
        throw e
    } catch (e: DriveException) {
        throw FileNotFoundException(plain(e))
    } catch (e: java.io.IOException) {
        throw FileNotFoundException(plain(e))
    }

    // --- Rows ---

    private fun MatrixCursor.addNode(id: String, node: NodeSummary) = add(
        id, node.name, if (node.isDir) Document.MIME_TYPE_DIR else typeOf(node),
        node.sizeBytes.toLong().takeIf { !node.isDir }, node.updatedAt * 1000, node.isDir, false,
    )

    private fun MatrixCursor.addWaiting(id: String, made: Made) {
        val file = data(id).takeIf { it.exists() } ?: sealed(id)
        val size = if (made.ready && made.size != null) made.size else file.length()
        add(id, made.name, made.mime, size, file.lastModified(), dir = false, waiting = true, broken = made.broken)
    }

    private fun MatrixCursor.add(
        id: String, name: String, mime: String, size: Long?, changed: Long?, dir: Boolean, waiting: Boolean,
        broken: Boolean = false,
    ) {
        var flags = 0
        if (dir) flags = flags or Document.FLAG_DIR_SUPPORTS_CREATE
        if (waiting) flags = flags or Document.FLAG_SUPPORTS_WRITE
        if (id != TOP) flags = flags or Document.FLAG_SUPPORTS_DELETE
        newRow()
            .add(Document.COLUMN_DOCUMENT_ID, id)
            .add(Document.COLUMN_DISPLAY_NAME, name)
            .add(Document.COLUMN_MIME_TYPE, mime)
            .add(Document.COLUMN_SIZE, size)
            .add(Document.COLUMN_LAST_MODIFIED, changed)
            .add(Document.COLUMN_FLAGS, flags)
            .add(Document.COLUMN_SUMMARY, if (broken) "Was not saved completely" else if (waiting) "Waiting to upload" else null)
    }

    /** Pickers filter on the type, which not every client knows, so then go by the name. */
    private fun typeOf(node: NodeSummary): String {
        if (node.mimeType.isNotEmpty() && node.mimeType != UNKNOWN) return node.mimeType
        return MimeTypeMap.getSingleton().getMimeTypeFromExtension(node.name.substringAfterLast('.').lowercase())
            ?: UNKNOWN
    }

    private fun childrenOf(id: String): Uri = DocumentsContract.buildChildDocumentsUri(AUTHORITY, id)

    private fun refreshAll() =
        context!!.contentResolver.notifyChange(Uri.parse("content://$AUTHORITY/document"), null)

    companion object {
        /** Android makes it before anything else of the app. */
        @Volatile private var here: DriveDocuments? = null

        /**
         * Uploads what other apps saved while the server could not be reached. Says whether something is in the
         * drive now, and what still waits. Without a [session], with the one that this phone remembers.
         */
        fun send(session: Session? = null, drive: DriveClient? = null): Pair<Boolean, List<WaitingDocument>> {
            val documents = here ?: return false to emptyList()
            val live = if (session != null && drive != null) documents.live(session, drive) else documents.live()
            val before = documents.waiting(live)
            if (before.isEmpty()) return false to before
            documents.sendAll(live)
            val left = documents.waiting(live)
            return (left.size < before.size) to left
        }

        fun forgetBroken(session: Session, drive: DriveClient) {
            val documents = here ?: return
            synchronized(documents.writers) {
                documents.allMade(documents.live(session, drive)).filter { it.value.broken }.keys.forEach(documents::forget)
            }
            documents.refreshAll()
        }

        fun signedOut() = here?.signedOut()

        private const val HOUR = 60 * 60_000L
        private const val AUTHORITY = "com.opsdesk.drive.documents"
        private const val TOP = "root"
        private const val NEW = "new:"
        private const val UNKNOWN = "application/octet-stream"
        private const val CLOSED = "Open OpsDesk Drive to sign in or unlock"
        private val ROOT_COLUMNS = arrayOf(
            Root.COLUMN_ROOT_ID, Root.COLUMN_DOCUMENT_ID, Root.COLUMN_TITLE, Root.COLUMN_SUMMARY,
            Root.COLUMN_FLAGS, Root.COLUMN_ICON,
        )
        private val DOCUMENT_COLUMNS = arrayOf(
            Document.COLUMN_DOCUMENT_ID, Document.COLUMN_DISPLAY_NAME, Document.COLUMN_MIME_TYPE,
            Document.COLUMN_SIZE, Document.COLUMN_LAST_MODIFIED, Document.COLUMN_FLAGS, Document.COLUMN_SUMMARY,
        )
    }
}

/** Uploads what other apps saved without a connection, once there is one, also when nobody opens the app. */
class DocumentsJob : JobService() {
    override fun onStartJob(parameters: JobParameters): Boolean {
        thread(name = "documents-job") {
            // Signed out or locked, it goes on when the app is opened.
            val left = runCatching { DriveDocuments.send().second.any { !it.broken } }.getOrElse { it is DriveException.Network }
            jobFinished(parameters, left)
        }
        return true
    }

    override fun onStopJob(parameters: JobParameters) = true

    /** Each request finds its own way. */
    override fun onNetworkChanged(parameters: JobParameters) {}

    companion object {
        private const val JOB = 7401

        fun ask(context: Context) {
            val jobs = context.getSystemService(JobScheduler::class.java)
            if (jobs.getPendingJob(JOB) != null) return
            jobs.schedule(
                JobInfo.Builder(JOB, ComponentName(context, DocumentsJob::class.java))
                    .setRequiredNetworkType(JobInfo.NETWORK_TYPE_ANY).setPersisted(true).build()
            )
        }

        fun forget(context: Context) = context.getSystemService(JobScheduler::class.java).cancel(JOB)
    }
}
