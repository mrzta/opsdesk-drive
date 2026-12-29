package com.opsdesk.drive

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
import com.opsdesk.drive.ffi.DriveClient
import com.opsdesk.drive.ffi.DriveException
import com.opsdesk.drive.ffi.NodeSummary
import java.io.File
import java.io.FileNotFoundException
import java.security.MessageDigest
import java.util.UUID
import java.util.concurrent.Executors
import org.json.JSONObject

/**
 * Puts the drive in Android's Files app and in the pickers of other apps.
 *
 * A new document stays on the phone, as `new:<uuid>`, until whoever writes it closes it, and is then
 * uploaded. Its record stays behind, so that the ID that other apps hold keeps working.
 */
class DriveDocuments : DocumentsProvider() {
    /** A document made on this phone. [node] is set once it is uploaded. */
    private class Made(
        val name: String, val parent: String?, val mime: String, val owner: String,
        val ready: Boolean, val node: String?,
    ) {
        fun with(parent: String? = this.parent, ready: Boolean = this.ready, node: String? = this.node) =
            Made(name, parent, mime, owner, ready, node)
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

    /** Open writers by document. Its lock also keeps uploads and deletes of new documents apart. */
    private val writers = HashMap<String, Writer>()

    private val records get() = File(context!!.filesDir, "documents")
    private val session get() = File(context!!.filesDir, "session.json")

    override fun onCreate(): Boolean {
        // Closing a document uploads it, which must not happen on the main thread.
        writes = Handler(HandlerThread("documents").apply { start() }.looper)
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
            retries.execute { runCatching { retry(parentId) } }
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
        synchronized(writers) {
            val made = made(id)?.takeIf { it.node == null }
                ?: throw FileNotFoundException("Files already in the drive are read-only here. Save a new copy instead.")
            save(id, made.with(ready = false))
            writers.getOrPut(id, ::Writer).open++
        }
        val flags = ParcelFileDescriptor.parseMode(mode) or
            if (mode == "w") ParcelFileDescriptor.MODE_TRUNCATE else 0
        try {
            ParcelFileDescriptor.open(data, flags, writes) { closed(id, it == null) }
        } catch (e: java.io.IOException) {
            closed(id, false)
            throw e
        }
    }

    /** Unlinked as soon as it is open, so that no readable copy stays behind. */
    private fun openCopy(id: String): ParcelFileDescriptor {
        val copy = File(File(context!!.cacheDir, "documents").apply { mkdirs() }, UUID.randomUUID().toString())
        try {
            val waiting = synchronized(writers) {
                (made(id)?.node == null && id.startsWith(NEW)).also { if (it) data(id).copyTo(copy) }
            }
            if (!waiting) live().drive.downloadFile(made(id)?.node ?: id, copy.path)
            return ParcelFileDescriptor.open(copy, ParcelFileDescriptor.MODE_READ_ONLY)
        } finally {
            copy.delete()
        }
    }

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
                if (writer.failed) return@synchronized
                val ready = made.with(ready = true)
                save(id, ready)
                // If this fails, it stays listed as waiting and is tried again.
                send(id, ready)
            }
        }
        context!!.contentResolver.notifyChange(DocumentsContract.buildDocumentUri(AUTHORITY, id), null)
        refreshAll()
    }

    /** The caller holds the lock. */
    private fun send(id: String, made: Made) {
        val live = live()
        val parent = made.parent?.takeIf { folder -> live.nodes().any { it.isDir && it.nodeId == folder } }
        val file = data(id)
        val sent = live.drive.uploadFile(file.path, made.name, made.mime, parent, false)
        live.changed()
        save(id, made.with(parent = parent, node = sent.nodeId))
        file.delete()
    }

    private fun retry(shown: String) {
        synchronized(writers) {
            val sent = allMade().filter { (id, it) -> it.ready && it.node == null && id !in writers }
                .count { (id, it) -> runCatching { send(id, it) }.isSuccess }
            if (sent > 0) context!!.contentResolver.notifyChange(childrenOf(shown), null)
        }
    }

    override fun createDocument(parentId: String, mimeType: String, displayName: String): String = asking {
        val live = live()
        val parent = parentId.takeIf { it != TOP }
        if (parent != null && live.nodes().none { it.isDir && it.nodeId == parent }) {
            throw FileNotFoundException("That folder is no longer there.")
        }
        val id = if (mimeType == Document.MIME_TYPE_DIR) {
            live.drive.createFolder(displayName, parent).also { live.changed() }
        } else {
            val id = NEW + UUID.randomUUID()
            records.mkdirs()
            data(id).writeBytes(ByteArray(0))
            save(id, Made(displayName, parent, mimeType, live.owner, false, null))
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
                record(id).delete()
                data(id).delete()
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

    private fun data(id: String) = file(id, "data")

    /** Only of the account that is signed in, so that it never ends up in another one. */
    private fun made(id: String): Made? {
        if (!id.startsWith(NEW)) return null
        val json = runCatching { JSONObject(record(id).readText()) }.getOrNull() ?: return null
        val text = { name: String -> if (json.isNull(name)) null else json.getString(name) }
        val made = Made(
            json.getString("name"), text("parent"), json.getString("mime"), json.getString("owner"),
            json.getBoolean("ready"), text("node_id"),
        )
        return made.takeIf { it.owner == live().owner }
    }

    private fun save(id: String, made: Made) = record(id).replaceWith(
        JSONObject().put("name", made.name).put("parent", made.parent ?: JSONObject.NULL).put("mime", made.mime)
            .put("owner", made.owner).put("ready", made.ready).put("node_id", made.node ?: JSONObject.NULL).toString()
    )

    private fun allMade(): Map<String, Made> = records.listFiles().orEmpty().filter { it.extension == "json" }
        .mapNotNull { file -> (NEW + file.nameWithoutExtension).let { id -> made(id)?.let { id to it } } }.toMap()

    @Synchronized
    private fun live(): Live {
        val saved = SessionStore(context!!).load() ?: throw FileNotFoundException(CLOSED)
        current?.let { if (it.token == saved.token) return it }
        // By the account, as a new password or new keys must not strand what is still to be uploaded.
        val email = SessionStore(context!!).email.lowercase()
        val owner = MessageDigest.getInstance("SHA-256")
            .digest("opsdesk-drive android documents owner v3\u0000${saved.server}\u0000$email".toByteArray())
            .joinToString("") { "%02x".format(it) }
        return Live(saved.token, owner, saved.connect(context!!))
            .also { current = it }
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
        val data = data(id)
        add(id, made.name, made.mime, data.length(), data.lastModified(), dir = false, waiting = true)
    }

    private fun MatrixCursor.add(
        id: String, name: String, mime: String, size: Long?, changed: Long?, dir: Boolean, waiting: Boolean,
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
            .add(Document.COLUMN_SUMMARY, if (waiting) "Waiting to upload" else null)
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

    private companion object {
        const val AUTHORITY = "com.opsdesk.drive.documents"
        const val TOP = "root"
        const val NEW = "new:"
        const val UNKNOWN = "application/octet-stream"
        const val CLOSED = "Open OpsDesk Drive to sign in or unlock"
        val ROOT_COLUMNS = arrayOf(
            Root.COLUMN_ROOT_ID, Root.COLUMN_DOCUMENT_ID, Root.COLUMN_TITLE, Root.COLUMN_SUMMARY,
            Root.COLUMN_FLAGS, Root.COLUMN_ICON,
        )
        val DOCUMENT_COLUMNS = arrayOf(
            Document.COLUMN_DOCUMENT_ID, Document.COLUMN_DISPLAY_NAME, Document.COLUMN_MIME_TYPE,
            Document.COLUMN_SIZE, Document.COLUMN_LAST_MODIFIED, Document.COLUMN_FLAGS, Document.COLUMN_SUMMARY,
        )
    }
}
