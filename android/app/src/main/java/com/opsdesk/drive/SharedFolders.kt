package com.opsdesk.drive

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import com.opsdesk.drive.ffi.DriveClient
import com.opsdesk.drive.ffi.DriveException
import com.opsdesk.drive.ffi.FolderRole
import com.opsdesk.drive.ffi.NodeSummary
import com.opsdesk.drive.ffi.SharedFolder
import com.opsdesk.drive.ffi.TrashItem

/** A folder that several people share, open on this phone. Nothing of it is written to disk. */
class OpenShared(val folder: SharedFolder, val drive: DriveClient) {
    /** Null until it was read. */
    var nodes by mutableStateOf<List<NodeSummary>?>(null)
        private set
    /** The folder in it that is open, or none at its top. */
    var place by mutableStateOf<String?>(null)
    /** Its own trash, while that is shown. */
    var trash by mutableStateOf<List<TrashItem>?>(null)
    var problem by mutableStateOf<String?>(null)
        private set
    var olderCopy by mutableStateOf(false)
        private set
    var refreshing by mutableStateOf(false)
    private var ids: Set<String> = emptySet()

    val name get() = folder.name ?: "Shared folder"
    val mayChange get() = folder.role != FolderRole.VIEWER
    val isMine get() = folder.role == FolderRole.OWNER

    operator fun contains(id: String) = id in ids

    fun show(found: List<NodeSummary>) {
        ids = found.mapTo(HashSet()) { it.nodeId }
        nodes = found
        problem = null
        olderCopy = false
        // Somebody else may have removed the folder that is open.
        if (place !in ids) place = null
    }

    fun failed(why: Throwable, text: String) {
        problem = text
        olderCopy = why is DriveException.OlderCopy
        // Taken out of it, or it was deleted: nothing of it stays on screen.
        if (why is DriveException.NotFound) {
            nodes = null
            trash = null
        }
    }

    /** What is in the open folder. */
    fun here() = nodes.orEmpty().filter { it.parentId == place }

    fun up() {
        place = nodes?.find { it.nodeId == place }?.parentId
    }
}
