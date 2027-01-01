package com.opsdesk.drive.ui

import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.outlined.DriveFileMove
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.outlined.CloudOff
import androidx.compose.material.icons.outlined.CreateNewFolder
import androidx.compose.material.icons.outlined.Delete
import androidx.compose.material.icons.outlined.Download
import androidx.compose.material.icons.outlined.DriveFileRenameOutline
import androidx.compose.material.icons.outlined.Group
import androidx.compose.material.icons.outlined.History
import androidx.compose.material.icons.outlined.UploadFile
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FloatingActionButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ListItem
import androidx.compose.material3.ListItemDefaults
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.opsdesk.drive.DriveModel
import com.opsdesk.drive.Page
import com.opsdesk.drive.ffi.NodeSummary
import com.opsdesk.drive.ffi.TrashItem

private sealed interface Asking {
    data object NewFolder : Asking
    data class Rename(val node: NodeSummary) : Asking
    data class Move(val ids: Set<String>) : Asking
    data object RenameFolder : Asking
    data object Leave : Asking
    data object EmptyTrash : Asking
    data class Forever(val item: TrashItem) : Asking
}

/** What is in a folder that several people share. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SharedFolderScreen(model: DriveModel) {
    val open = model.shared
    if (open == null) {
        LaunchedEffect(Unit) { model.page = Page.SharedFolders }
        return
    }
    val snackbars = Messages(model)
    var selected by remember { mutableStateOf<Set<String>>(emptySet()) }
    var asking by remember { mutableStateOf<Asking?>(null) }
    var chosen by remember { mutableStateOf<NodeSummary?>(null) }
    var adding by remember { mutableStateOf(false) }
    var more by remember { mutableStateOf(false) }
    var saving by remember { mutableStateOf<NodeSummary?>(null) }
    val pick = rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments(), model::uploadShared)
    val save = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("*/*")) { to ->
        saving?.let { if (to != null) model.saveTo(it, to) }
        saving = null
    }
    val trash = open.trash
    val back = {
        when {
            selected.isNotEmpty() -> selected = emptySet()
            open.trash != null -> open.trash = null
            open.place != null -> open.up()
            else -> model.closeShared()
        }
    }
    BackHandler(onBack = back)
    val toTrash = { ids: Set<String> ->
        val folders = open.nodes.orEmpty().filter { it.isDir }.mapTo(HashSet()) { it.nodeId }
        selected = emptySet()
        model.inShared("Moved to the trash of this folder") { drive ->
            ids.forEach { if (it in folders) drive.trashWithContents(it) else drive.deleteNode(it) }
        }
    }

    Scaffold(
        topBar = {
            if (selected.isNotEmpty()) SelectionBar(
                selected.size, { selected = emptySet() }, { asking = Asking.Move(selected) }, { toTrash(selected) },
            )
            else TopAppBar(
                title = {
                    val name = if (trash != null) "Trash of ${open.name}" else open.nodes?.find { it.nodeId == open.place }?.name
                    Text(name ?: open.name, maxLines = 1, overflow = TextOverflow.Ellipsis)
                },
                navigationIcon = { IconButton(back) { Icon(Icons.AutoMirrored.Filled.ArrowBack, "Back") } },
                actions = {
                    if (trash != null) {
                        if (open.isMine && trash.isNotEmpty()) TextButton({ asking = Asking.EmptyTrash }) { Text("Empty trash") }
                        return@TopAppBar
                    }
                    IconButton({ model.page = Page.FolderPeople }) {
                        Icon(Icons.Outlined.Group, if (open.isMine) "Share this folder" else "Who is in this folder")
                    }
                    Box {
                        IconButton({ more = true }) { Icon(Icons.Filled.MoreVert, "More") }
                        DropdownMenu(more, { more = false }) {
                            val item = @Composable { text: String, work: () -> Unit ->
                                DropdownMenuItem({ Text(text) }, {
                                    more = false
                                    work()
                                })
                            }
                            if (open.mayChange) item("Trash of this folder") {
                                open.trash = emptyList()
                                model.refreshShared()
                            }
                            if (open.isMine) item("Rename") { asking = Asking.RenameFolder }
                            item(if (open.isMine) "Delete this shared folder" else "Leave this shared folder") { asking = Asking.Leave }
                        }
                    }
                },
            )
        },
        bottomBar = { TransferBar(model.transfers) },
        floatingActionButton = {
            if (open.mayChange && trash == null && selected.isEmpty() && open.nodes != null) {
                FloatingActionButton({ adding = true }) { Icon(Icons.Filled.Add, "Add") }
            }
        },
        snackbarHost = { SnackbarHost(snackbars) },
    ) { inside ->
        PullToRefreshBox(open.refreshing && open.nodes != null, model::refreshShared, Modifier.fillMaxSize().padding(inside)) {
            val here = remember(open.nodes, open.place, model.sort) { open.here().sortedWith(model.sort.order) }
            val problem = open.problem
            when {
                problem != null && (open.nodes == null || open.olderCopy) ->
                    Empty(Icons.Outlined.CloudOff, "Can't show this folder", problem) {
                        OutlinedButton(model::refreshShared) { Text("Try again") }
                        // Only after a backup was restored, as the text above says.
                        if (open.olderCopy) TextButton({ model.inShared("Going on with the older copy") { it.acceptOlderCopy() } }) {
                            Text("The server was restored: go on")
                        }
                    }
                open.nodes == null -> Box(Modifier.fillMaxSize(), Alignment.Center) { CircularProgressIndicator() }
                trash != null -> Trash(
                    trash, { item -> model.inShared("Restored") { it.restoreFromTrash(item.nodeId, true) } },
                    if (open.isMine) { item -> asking = Asking.Forever(item) } else null,
                )
                here.isEmpty() -> Empty(
                    Icons.Outlined.UploadFile, "Nothing here yet",
                    if (open.mayChange) "Tap + to add something for everybody." else "Nobody has added anything so far.",
                )
                else -> LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(bottom = 96.dp)) {
                    items(here, { it.nodeId }) { node ->
                        val toggle = {
                            if (open.mayChange) selected = if (node.nodeId in selected) selected - node.nodeId else selected + node.nodeId
                        }
                        FileRow(
                            model, node, node.nodeId in selected, starred = false, kept = false, Modifier.animateItem(),
                            { if (selected.isNotEmpty()) toggle() else model.openInShared(it) }, { toggle() }, { chosen = it },
                        )
                    }
                }
            }
        }
    }

    if (adding) ModalBottomSheet({ adding = false }) {
        Action(Icons.Outlined.UploadFile, "Upload files") {
            adding = false
            model.willPick()
            pick.launch(arrayOf("*/*"))
        }
        Action(Icons.Outlined.CreateNewFolder, "New folder") {
            adding = false
            asking = Asking.NewFolder
        }
        Spacer(Modifier.height(16.dp))
    }

    chosen?.let { node ->
        ModalBottomSheet({ chosen = null }) {
            val then = { work: () -> Unit ->
                chosen = null
                work()
            }
            Column {
                ListItem(
                    headlineContent = { Text(node.name, maxLines = 2, overflow = TextOverflow.Ellipsis) },
                    supportingContent = { Text(detail(node)) },
                    leadingContent = { FileIcon(node) },
                    colors = ListItemDefaults.colors(containerColor = Color.Transparent),
                )
                if (!node.isDir) Action(Icons.Outlined.Download, "Save a copy") {
                    then {
                        saving = node
                        model.willPick()
                        save.launch(node.name)
                    }
                }
                if (open.mayChange) {
                    Action(Icons.Outlined.DriveFileRenameOutline, "Rename") { then { asking = Asking.Rename(node) } }
                    Action(Icons.AutoMirrored.Outlined.DriveFileMove, "Move") { then { asking = Asking.Move(setOf(node.nodeId)) } }
                    if (!node.isDir) Action(Icons.Outlined.History, "Earlier versions") { then { model.page = Page.Versions(node, true) } }
                    Action(Icons.Outlined.Delete, "Move to Trash") { then { toTrash(setOf(node.nodeId)) } }
                }
                Spacer(Modifier.height(16.dp))
            }
        }
    }

    val close = { asking = null }
    when (val now = asking) {
        null -> {}
        Asking.NewFolder -> NameDialog("New folder", "", "Create", close) { name ->
            val into = open.place
            model.inShared("Folder created") { it.createFolder(name, into) }
        }
        is Asking.Rename -> NameDialog("Rename", now.node.name, "Rename", close) { name ->
            model.inShared("Renamed") { it.renameNode(now.node.nodeId, name, now.node.parentId) }
        }
        is Asking.Move -> PlaceDialog("Move to", now.ids, open.nodes.orEmpty(), close, "Top of ${open.name}") { to ->
            selected = emptySet()
            model.inShared("Moved") { drive -> now.ids.forEach { drive.moveNode(it, to) } }
        }
        Asking.RenameFolder -> NameDialog("Rename shared folder", open.name, "Rename", close) { model.renameShared(it) }
        Asking.EmptyTrash -> ConfirmDialog(
            "Empty the trash?", "Everything in the trash of this folder will be deleted for good, for everybody in it.",
            "Empty trash", close,
        ) { model.inShared("Trash emptied") { it.emptyTrash() } }
        is Asking.Forever -> ConfirmDialog(
            "Delete for good?", "\"${now.item.name}\" can't be brought back after this.", "Delete", close,
        ) { model.inShared("Deleted for good") { it.deleteForever(now.item.nodeId) } }
        Asking.Leave -> if (open.isMine) ConfirmDialog(
            "Delete \"${open.name}\" for everybody?",
            "Everything in it is deleted for good, for everybody in it. This cannot be undone. Save first what somebody still needs.",
            "Delete for good", close, model::leaveShared,
        ) else ConfirmDialog(
            "Leave \"${open.name}\"?",
            "You will not see it any more. To come back, you need a new invitation. What you added stays in the folder.",
            "Leave", close, model::leaveShared,
        )
    }
}
