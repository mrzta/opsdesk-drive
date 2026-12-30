package com.opsdesk.drive

import android.content.Context
import com.opsdesk.drive.ffi.NodeSummary
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.OutputStream
import org.json.JSONArray
import org.json.JSONObject

/**
 * A file kept on this phone. [missing] means that it is no longer in the drive, and [ahead] that the drive went
 * back to an older one, so that this may be the only copy.
 */
data class Kept(
    val id: String, val version: Long, val name: String, val path: String, val mime: String,
    val missing: Boolean = false, val content: String = "", val ahead: Boolean = false,
) {
    val file get() = "$id-$version.sealed"
    val label get() = "$id:$version"
}

/** Files kept for use without a connection, encrypted with a key that never leaves this phone. */
class OfflineFiles(context: Context) {
    private val dir = File(context.noBackupFilesDir, "offline")
    private val index = File(dir, "index.sealed")

    @Synchronized
    fun all(): List<Kept> {
        if (!index.exists()) return emptyList()
        val text = ByteArrayOutputStream().also { SealedFile.open(index, it, "index") }.toString("UTF-8")
        val list = JSONArray(text)
        return List(list.length()) { at ->
            val one = list.getJSONObject(at)
            Kept(
                one.getString("node_id"), one.getLong("version"), one.getString("name"),
                one.getString("path"), one.getString("mime"), one.optBoolean("missing"),
                one.optString("content"), one.optBoolean("ahead"),
            )
        }
    }

    @Synchronized
    fun keep(node: NodeSummary, plain: File) {
        val kept = Kept(
            node.nodeId, node.version.toLong(), node.name, node.path, node.mimeType, content = node.contentId,
        )
        val before = all()
        plain.inputStream().use { SealedFile.seal(it, plain.length(), File(dir, kept.file), kept.label) }
        save(before.filter { it.id != kept.id } + kept)
        before.filter { it.id == kept.id && it.file != kept.file }.forEach { File(dir, it.file).delete() }
    }

    @Synchronized
    fun remove(id: String) {
        val before = all()
        save(before.filter { it.id != id })
        before.filter { it.id == id }.forEach { File(dir, it.file).delete() }
    }

    /** Follows changes in the drive and returns the files that need a new copy. */
    @Synchronized
    fun follow(nodes: Map<String, NodeSummary>): List<NodeSummary> {
        val before = all()
        val after = before.map {
            val node = nodes[it.id] ?: return@map it.copy(missing = true)
            // The person went on with an older copy of the drive. What is newer here stays as it is.
            val version = node.version.toLong()
            val other = version == it.version && it.content.isNotEmpty() && it.content != node.contentId
            it.copy(
                name = node.name, path = node.path, mime = node.mimeType, missing = false,
                ahead = it.ahead || version < it.version || other,
            )
        }
        if (after != before) save(after)
        return after.filter { !it.ahead }
            .mapNotNull { kept -> nodes[kept.id]?.takeIf { it.version.toLong() > kept.version } }
    }

    @Synchronized
    fun read(kept: Kept, out: OutputStream) = SealedFile.open(File(dir, kept.file), out, kept.label)

    @Synchronized
    fun clear() {
        dir.deleteRecursively()
    }

    private fun save(all: List<Kept>) {
        val list = JSONArray()
        all.forEach {
            list.put(
                JSONObject().put("node_id", it.id).put("version", it.version).put("name", it.name)
                    .put("path", it.path).put("mime", it.mime).put("missing", it.missing)
                    .put("content", it.content).put("ahead", it.ahead)
            )
        }
        val text = list.toString().toByteArray()
        SealedFile.seal(text.inputStream(), text.size.toLong(), index, "index")
    }
}
