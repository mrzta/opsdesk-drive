package com.opsdesk.drive.ui

import android.Manifest
import android.app.Activity
import android.os.Build
import android.text.format.DateUtils
import android.text.format.Formatter
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.Crossfade
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.outlined.DriveFileMove
import androidx.compose.material.icons.automirrored.outlined.Logout
import androidx.compose.material.icons.automirrored.outlined.Sort
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.AudioFile
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Description
import androidx.compose.material.icons.filled.Folder
import androidx.compose.material.icons.filled.FolderZip
import androidx.compose.material.icons.filled.Image
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.Movie
import androidx.compose.material.icons.filled.PictureAsPdf
import androidx.compose.material.icons.filled.TableChart
import androidx.compose.material.icons.filled.Search
import androidx.compose.material.icons.filled.Star
import androidx.compose.material.icons.outlined.AccountCircle
import androidx.compose.material.icons.outlined.CloudOff
import androidx.compose.material.icons.outlined.Code
import androidx.compose.material.icons.outlined.ContentCopy
import androidx.compose.material.icons.outlined.CreateNewFolder
import androidx.compose.material.icons.outlined.Delete
import androidx.compose.material.icons.outlined.DeleteForever
import androidx.compose.material.icons.outlined.Devices
import androidx.compose.material.icons.outlined.Dns
import androidx.compose.material.icons.outlined.Download
import androidx.compose.material.icons.outlined.DriveFileRenameOutline
import androidx.compose.material.icons.outlined.Fingerprint
import androidx.compose.material.icons.outlined.Folder
import androidx.compose.material.icons.outlined.GridView
import androidx.compose.material.icons.outlined.Group
import androidx.compose.material.icons.outlined.History
import androidx.compose.material.icons.outlined.ImageSearch
import androidx.compose.material.icons.outlined.ErrorOutline
import androidx.compose.material.icons.outlined.Info
import androidx.compose.material.icons.outlined.Key
import androidx.compose.material.icons.outlined.Link
import androidx.compose.material.icons.outlined.Lock
import androidx.compose.material.icons.outlined.MoveToInbox
import androidx.compose.material.icons.outlined.OfflinePin
import androidx.compose.material.icons.outlined.Password
import androidx.compose.material.icons.outlined.PersonRemove
import androidx.compose.material.icons.outlined.PhonelinkErase
import androidx.compose.material.icons.outlined.PhotoAlbum
import androidx.compose.material.icons.outlined.PhotoLibrary
import androidx.compose.material.icons.outlined.Restore
import androidx.compose.material.icons.outlined.Security
import androidx.compose.material.icons.outlined.Share
import androidx.compose.material.icons.outlined.StarOutline
import androidx.compose.material.icons.outlined.SystemUpdate
import androidx.compose.material.icons.outlined.Timeline
import androidx.compose.material.icons.outlined.UploadFile
import androidx.compose.material.icons.outlined.ViewList
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.FloatingActionButton
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.ListItem
import androidx.compose.material3.ListItemDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarDuration
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.SnackbarResult
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TextField
import androidx.compose.material3.TextFieldDefaults
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleResumeEffect
import com.opsdesk.drive.BuildConfig
import com.opsdesk.drive.DriveModel
import com.opsdesk.drive.Gate
import com.opsdesk.drive.Page
import com.opsdesk.drive.PhotoView
import com.opsdesk.drive.Sort
import com.opsdesk.drive.Tab
import com.opsdesk.drive.WaitingDocument
import com.opsdesk.drive.Transfer
import com.opsdesk.drive.Updates
import com.opsdesk.drive.ffi.NodeSummary
import com.opsdesk.drive.ffi.TrashItem
import com.opsdesk.drive.ffi.shownAddress
import com.opsdesk.drive.inPhotos
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.launch

@Composable
fun DriveScreens(model: DriveModel, activity: Activity) {
    LifecycleResumeEffect(Unit) {
        model.lookForUpdate()
        onPauseOrDispose {}
    }
    Crossfade(model.gate, label = "gate") { gate ->
        when (gate) {
            Gate.Opening -> Surface(Modifier.fillMaxSize()) {}
            Gate.SignIn -> SignInScreen(model)
            is Gate.Code -> CodeScreen(model)
            is Gate.OwnPassword -> OwnPasswordScreen(model, gate)
            Gate.Scanning -> ScanScreen(model)
            is Gate.Linking -> LinkingScreen(model, gate)
            is Gate.LinkedTo -> LinkedToScreen(model, gate)
            is Gate.RecoveryKey -> RecoveryKeyScreen(model, gate)
            Gate.Locked -> LockedScreen(model, activity)
            Gate.Open -> {
                val places = rememberSaveableStateHolder()
                val page = model.page
                val preview = model.preview
                val gallery = model.gallery
                when {
                    gallery != null -> GalleryScreen(model, gallery)
                    preview != null -> PreviewScreen(model, preview)
                    page == Page.Shared -> SharedFolderScreen(model)
                    page != null -> PageScreen(model, page, activity)
                    // Keeps the place in the list for when the person comes back.
                    else -> places.SaveableStateProvider("drive") { Drive(model) }
                }
            }
        }
    }
}

@Composable
private fun LockedScreen(model: DriveModel, activity: Activity) {
    // Asks as soon as the app is in front, and not while it is still behind the screen lock.
    LifecycleResumeEffect(Unit) {
        model.unlock(activity)
        onPauseOrDispose {}
    }
    Surface(Modifier.fillMaxSize()) {
        Column(
            Modifier.fillMaxSize().padding(32.dp),
            Arrangement.spacedBy(16.dp, Alignment.CenterVertically), Alignment.CenterHorizontally,
        ) {
            Icon(Icons.Outlined.Lock, null, Modifier.size(56.dp), MaterialTheme.colorScheme.primary)
            Text("OpsDesk Drive is locked", style = MaterialTheme.typography.titleLarge)
            model.unlockProblem?.let { Text(it, textAlign = TextAlign.Center) }
            Button({ model.unlock(activity) }) { Text("Unlock") }
            TextButton(model::signOut) { Text("Sign out") }
        }
    }
}

@Composable
fun Messages(model: DriveModel): SnackbarHostState {
    val snackbars = remember { SnackbarHostState() }
    LaunchedEffect(Unit) {
        model.messages.collectLatest {
            // Whoever deleted the wrong photo needs a moment to notice, and a long text one to be read.
            val answer = snackbars.showSnackbar(
                it.text, if (it.undo != null) "Undo" else null,
                duration = if (it.undo != null || it.text.length > 60) SnackbarDuration.Long else SnackbarDuration.Short,
            )
            if (answer == SnackbarResult.ActionPerformed) it.undo?.invoke()
        }
    }
    return snackbars
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun PageScreen(model: DriveModel, page: Page, activity: Activity) {
    BackHandler { model.page = page.back }
    val snackbars = Messages(model)
    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text(page.title) },
                navigationIcon = {
                    IconButton({ model.page = page.back }) { Icon(Icons.AutoMirrored.Filled.ArrowBack, "Back") }
                },
            )
        },
        snackbarHost = { SnackbarHost(snackbars) },
    ) { Box(Modifier.padding(it)) { PageContents(model, page, activity) } }
}

/** What is open on top of the list. */
private sealed interface Dialog {
    data object NewFolder : Dialog
    data class Rename(val node: NodeSummary) : Dialog
    data class Move(val ids: Set<String>) : Dialog
    data object Receive : Dialog
    data class Request(val folder: NodeSummary) : Dialog
    data class Share(val node: NodeSummary) : Dialog
    data class SharePeople(val folder: NodeSummary) : Dialog
    data class Forever(val item: TrashItem) : Dialog
    data object EmptyTrash : Dialog
    data object SignOut : Dialog
    data class AddToAlbum(val ids: Set<String>) : Dialog
    data class RenameAlbum(val name: String) : Dialog
    data class DeleteAlbum(val name: String) : Dialog
}

private fun icon(tab: Tab) = when (tab) {
    Tab.Files -> Icons.Outlined.Folder
    Tab.Photos -> Icons.Outlined.PhotoLibrary
    Tab.Starred -> Icons.Outlined.StarOutline
    Tab.Trash -> Icons.Outlined.Delete
    Tab.Account -> Icons.Outlined.AccountCircle
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun Drive(model: DriveModel) {
    val snackbars = Messages(model)
    var selected by remember { mutableStateOf<Set<String>>(emptySet()) }
    var dialog by remember { mutableStateOf<Dialog?>(null) }
    var chosen by remember { mutableStateOf<NodeSummary?>(null) }
    var adding by remember { mutableStateOf(false) }
    val searching = model.searching
    val query = model.query
    val stopSearching = {
        model.searching = false
        model.query = ""
    }
    LifecycleResumeEffect(Unit) {
        model.refreshIfOld()
        onPauseOrDispose {}
    }
    val pick = rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments(), model::upload)
    var saving by remember { mutableStateOf<NodeSummary?>(null) }
    val save = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("*/*")) { to ->
        saving?.let { if (to != null) model.saveTo(it, to) }
        saving = null
    }

    BackHandler(model.tab != Tab.Files) { model.tab = Tab.Files }
    BackHandler(model.tab == Tab.Files && model.folder != null) { model.up() }
    BackHandler(model.tab == Tab.Photos && model.album != null) { model.album = null }
    BackHandler(searching) { stopSearching() }
    // Choosing ends the wait for the first photo, and with nothing chosen the selecting is over.
    val select = { ids: Set<String> ->
        selected = ids
        model.selecting = false
    }
    BackHandler(selected.isNotEmpty() || model.selecting) { select(emptySet()) }
    LaunchedEffect(model.received) { if (model.received.isNotEmpty()) dialog = Dialog.Receive }
    LaunchedEffect(model.transfers.isNotEmpty()) {
        // Asked when there is something to tell, not before.
        if (model.transfers.isNotEmpty() && Build.VERSION.SDK_INT >= 33) {
            model.askFor(Manifest.permission.POST_NOTIFICATIONS)
        }
    }

    Scaffold(
        topBar = {
            if ((selected.isNotEmpty() || model.selecting) && model.tab == Tab.Photos) {
                PhotoSelectionBar(model, selected, select) { dialog = it }
            } else if (selected.isNotEmpty()) {
                SelectionBar(
                    selected.size, { selected = emptySet() },
                    { dialog = Dialog.Move(selected) },
                    {
                        model.moveToTrash(selected)
                        selected = emptySet()
                    },
                )
            } else if (searching) SearchBar(
                query, { model.query = it }, if (model.tab == Tab.Photos) "Search your photos" else "Search your drive", stopSearching,
            )
            else Column {
                TopBar(model, { dialog = it }) { model.searching = true }
                NewVersions(model)
            }
        },
        bottomBar = {
            Column {
                TransferBar(model.transfers)
                NavigationBar {
                    Tab.entries.forEach { tab ->
                        NavigationBarItem(
                            selected = model.tab == tab,
                            onClick = {
                                stopSearching()
                                select(emptySet())
                                // The tab that is open goes back to its start.
                                if (tab == Tab.Photos && model.tab == tab) model.album = null
                                model.tab = tab
                                // Photo backup may have added some.
                                if (tab == Tab.Photos) model.refresh()
                            },
                            icon = { Icon(icon(tab), null) },
                            label = { Text(tab.title) },
                        )
                    }
                }
            }
        },
        floatingActionButton = {
            if (model.tab == Tab.Files && !searching && selected.isEmpty()) {
                FloatingActionButton({ adding = true }) { Icon(Icons.Filled.Add, "Add") }
            }
        },
        snackbarHost = { SnackbarHost(snackbars) },
    ) { inside ->
        val toggle = { node: NodeSummary ->
            selected = if (node.nodeId in selected) selected - node.nodeId else selected + node.nodeId
        }
        val open = { node: NodeSummary ->
            if (selected.isNotEmpty()) {
                toggle(node)
            } else {
                if (model.tab != Tab.Photos && node.isDir) stopSearching()
                model.open(node)
            }
        }
        PullToRefreshBox(model.pulled && model.loaded, model::refreshByHand, Modifier.fillMaxSize().padding(inside)) {
            val problem = model.loadError
            when {
                model.tab == Tab.Account -> Account(model) { dialog = Dialog.SignOut }
                model.olderCopy -> OlderCopy(model)
                !model.loaded && problem != null && !(model.tab == Tab.Photos && model.days.isNotEmpty()) ->
                    Empty(Icons.Outlined.CloudOff, "Can't show your files", problem) {
                        OutlinedButton(model::refresh) { Text("Try again") }
                        if (model.kept.isNotEmpty()) {
                            TextButton({ model.page = Page.Offline }) { Text("Files on this phone") }
                        }
                    }
                !model.loaded && !(model.tab == Tab.Photos && model.days.isNotEmpty()) -> Box(Modifier.fillMaxSize(), Alignment.Center) { CircularProgressIndicator() }
                // Read when it is opened, so the first look waits for it.
                model.tab == Tab.Trash -> model.trash?.let { Trash(it, model::restore) { item -> dialog = Dialog.Forever(item) } }
                    ?: Box(Modifier.fillMaxSize(), Alignment.Center) { CircularProgressIndicator() }
                model.tab == Tab.Photos && searching -> FoundPhotos(model, query, selected, { all, node ->
                    if (selected.isNotEmpty()) toggle(node) else model.showPhotos(all, node)
                }, toggle) {
                    stopSearching()
                    model.page = Page.Finder
                }
                model.tab == Tab.Photos -> PhotosTab(model, selected, select) {
                    Empty(
                        Icons.Outlined.PhotoLibrary, "No photos yet",
                        "Photo backup puts new photos and videos here by itself.",
                    ) { if (!model.backup.on) Button({ model.page = Page.Backup }) { Text("Set up photo backup") } }
                }
                else -> Files(model, query, selected, open, toggle) { chosen = it }
            }
        }
    }

    if (adding) {
        ModalBottomSheet({ adding = false }) {
            Action(Icons.Outlined.UploadFile, "Upload files") {
                adding = false
                model.willPick()
                pick.launch(arrayOf("*/*"))
            }
            Action(Icons.Outlined.CreateNewFolder, "New folder") {
                adding = false
                dialog = Dialog.NewFolder
            }
            Spacer(Modifier.height(16.dp))
        }
    }

    chosen?.let { node ->
        ModalBottomSheet({ chosen = null }, sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)) {
            val then = { work: () -> Unit ->
                chosen = null
                work()
            }
            Column(Modifier.verticalScroll(rememberScrollState())) {
            ListItem(
                headlineContent = { Text(node.name, maxLines = 2, overflow = TextOverflow.Ellipsis) },
                supportingContent = { Text(detail(node)) },
                leadingContent = { FileIcon(node) },
                colors = ListItemDefaults.colors(containerColor = Color.Transparent),
            )
            HorizontalDivider(Modifier.padding(vertical = 8.dp))
            Action(Icons.Outlined.Share, "Share a link") { then { dialog = Dialog.Share(node) } }
            if (node.isDir) {
                Action(Icons.Outlined.Group, "Share with people") { then { dialog = Dialog.SharePeople(node) } }
            }
            val starred = node.nodeId in model.starred
            Action(
                if (starred) Icons.Filled.Star else Icons.Outlined.StarOutline,
                if (starred) "Remove from Starred" else "Add to Starred",
            ) { then { model.star(node) } }
            if (node.isDir) {
                Action(Icons.Outlined.MoveToInbox, "Ask others for files") { then { dialog = Dialog.Request(node) } }
            } else {
                val kept = model.kept.any { it.id == node.nodeId }
                Action(Icons.Outlined.OfflinePin, if (kept) "Remove from this phone" else "Keep on this phone") {
                    then { if (kept) model.dropOffline(node.nodeId) else model.keepOffline(node) }
                }
                Action(Icons.Outlined.Download, "Save a copy") {
                    then {
                        saving = node
                        model.willPick()
                        save.launch(node.name)
                    }
                }
            }
            Action(Icons.Outlined.DriveFileRenameOutline, "Rename") { then { dialog = Dialog.Rename(node) } }
            Action(Icons.AutoMirrored.Outlined.DriveFileMove, "Move") { then { dialog = Dialog.Move(setOf(node.nodeId)) } }
            if (!node.isDir) {
                Action(Icons.Outlined.ContentCopy, "Make a copy") { then { model.makeCopy(node) } }
                Action(Icons.Outlined.History, "Earlier versions") { then { model.page = Page.Versions(node) } }
            }
            Action(Icons.Outlined.Delete, "Move to Trash") { then { model.moveToTrash(setOf(node.nodeId)) } }
            Spacer(Modifier.height(16.dp))
            }
        }
    }

    val close = { dialog = null }
    when (val now = dialog) {
        null -> {}
        Dialog.NewFolder -> NameDialog("New folder", "", "Create", close, onYes = model::createFolder)
        is Dialog.Rename -> NameDialog("Rename", now.node.name, "Rename", close) { model.rename(now.node, it) }
        is Dialog.Move -> PlaceDialog("Move to", now.ids, model.nodes, close) {
            model.move(now.ids, it)
            selected = emptySet()
        }
        Dialog.Receive -> {
            val count = model.received.size
            PlaceDialog(
                if (count == 1) "Upload \"${model.received.first().name}\" to" else "Upload $count files to",
                emptySet(), model.nodes,
                {
                    close()
                    model.forgetReceived()
                },
            ) {
                model.uploadReceived(it)
                close()
            }
        }
        is Dialog.Request -> RequestDialog(model, now.folder, close)
        is Dialog.Share -> ShareDialog(now.node, close) { days, password -> model.share(now.node, days, password) }
        is Dialog.SharePeople -> ConfirmDialog(
            "Share \"${now.folder.name}\" with people?",
            "It moves to Shared folders with everything in it. There you invite others on this server.\n\n" +
                "It leaves Files and Photos, and the synced folder on your computers. Links to anything in it stop working.\n\n" +
                "The old folder goes to the trash with the earlier versions of its files. Until you empty the trash, " +
                "the files use your space twice.",
            "Share", close,
        ) { model.shareWithPeople(now.folder) }
        is Dialog.Forever -> ConfirmDialog(
            "Delete for good?", "\"${now.item.name}\" can't be brought back after this.", "Delete", close,
        ) { model.deleteForever(now.item) }
        Dialog.EmptyTrash -> ConfirmDialog(
            "Empty the trash?", "Everything in the trash will be deleted for good. This cannot be undone.",
            "Empty trash", close, model::emptyTrash,
        )
        is Dialog.AddToAlbum -> AlbumDialog(model, close) {
            model.addToAlbum(now.ids, it)
            selected = emptySet()
        }
        is Dialog.RenameAlbum -> NameDialog("Rename album", now.name, "Rename", close) { model.renameAlbum(now.name, it) }
        is Dialog.DeleteAlbum -> ConfirmDialog(
            "Delete this album?", "The photos in \"${now.name}\" stay in your drive.", "Delete", close,
        ) { model.deleteAlbum(now.name) }
        Dialog.SignOut -> {
            val lost = when (val count = model.waiting.count { !it.broken }) {
                0 -> ""
                1 -> " \"${model.waiting.first { !it.broken }.name}\" from another app is not in your drive yet, and will be lost."
                else -> " $count files from other apps are not in your drive yet, and will be lost."
            }
            ConfirmDialog(
                "Sign out?",
                "Everything from your drive is removed from this phone. It stays in your drive and on your other " +
                    "devices. Photos in the phone's own gallery stay too. You need your password to sign in again.$lost",
                "Sign out", close, model::signOut,
            )
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun TopBar(model: DriveModel, show: (Dialog) -> Unit, onSearch: () -> Unit) {
    val inFolder = model.tab == Tab.Files && model.folder != null
    val album = model.album?.takeIf { model.tab == Tab.Photos }
    var more by remember { mutableStateOf(false) }
    var sorting by remember { mutableStateOf(false) }
    TopAppBar(
        title = {
            val name = if (inFolder) model.nodes.find { it.nodeId == model.folder }?.name else album?.name
            Text(
                name ?: if (model.tab == Tab.Files) "OpsDesk Drive" else model.tab.title,
                maxLines = 1, overflow = TextOverflow.Ellipsis,
            )
        },
        navigationIcon = {
            if (inFolder) IconButton(model::up) { Icon(Icons.AutoMirrored.Filled.ArrowBack, "Back") }
            else if (album != null) IconButton({ model.album = null }) { Icon(Icons.AutoMirrored.Filled.ArrowBack, "Back") }
        },
        actions = {
            if (model.tab == Tab.Trash && !model.trash.isNullOrEmpty()) {
                TextButton({ show(Dialog.EmptyTrash) }) { Text("Empty trash") }
            }
            // Holding a photo down does the same, which nobody is told.
            if (model.tab == Tab.Photos && model.days.isNotEmpty() && (album != null || model.photoView != PhotoView.Albums)) {
                TextButton({ model.selecting = true }) { Text("Select") }
            }
            if (model.tab == Tab.Photos) IconButton(onSearch) { Icon(Icons.Filled.Search, "Search") }
            if (model.tab == Tab.Photos && model.days.isNotEmpty()) Box {
                IconButton({ more = true }) { Icon(Icons.Filled.MoreVert, "More") }
                DropdownMenu(more, { more = false }) {
                    val item = @Composable { text: String, on: Boolean, work: () -> Unit ->
                        DropdownMenuItem({ Text(text) }, {
                            more = false
                            work()
                        }, enabled = on)
                    }
                    // Two fingers do the same.
                    item("Larger photos", model.tiles > 0) { model.showTiles(model.tiles - 1) }
                    item("Smaller photos", model.tiles < TILES.lastIndex) { model.showTiles(model.tiles + 1) }
                    if (album?.own == true) {
                        item("Rename album", true) { show(Dialog.RenameAlbum(album.name)) }
                        item("Delete album", true) { show(Dialog.DeleteAlbum(album.name)) }
                    }
                }
            }
            if (model.tab == Tab.Files || model.tab == Tab.Starred) {
                IconButton(onSearch) { Icon(Icons.Filled.Search, "Search") }
                IconButton({ model.showGrid(!model.grid) }) {
                    if (model.grid) Icon(Icons.Outlined.ViewList, "Show as a list")
                    else Icon(Icons.Outlined.GridView, "Show as a grid")
                }
                Box {
                    IconButton({ sorting = true }) { Icon(Icons.AutoMirrored.Outlined.Sort, "Sort") }
                    DropdownMenu(sorting, { sorting = false }) {
                        Sort.entries.forEach {
                            DropdownMenuItem(
                                text = { Text("Sort by ${it.title.lowercase()}") },
                                onClick = {
                                    model.sortBy(it)
                                    sorting = false
                                },
                                trailingIcon = { if (model.sort == it) Text("✓") },
                            )
                        }
                    }
                }
            }
        },
    )
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun SearchBar(query: String, onChange: (String) -> Unit, hint: String, onClose: () -> Unit) {
    val focus = remember { FocusRequester() }
    LaunchedEffect(Unit) { focus.requestFocus() }
    TopAppBar(
        title = {
            TextField(
                query, onChange, Modifier.fillMaxWidth().focusRequester(focus),
                placeholder = { Text(hint) },
                singleLine = true,
                colors = TextFieldDefaults.colors(
                    focusedContainerColor = Color.Transparent,
                    unfocusedContainerColor = Color.Transparent,
                    focusedIndicatorColor = Color.Transparent,
                    unfocusedIndicatorColor = Color.Transparent,
                ),
            )
        },
        navigationIcon = { IconButton(onClose) { Icon(Icons.AutoMirrored.Filled.ArrowBack, "Stop searching") } },
        actions = {
            if (query.isNotEmpty()) IconButton({ onChange("") }) { Icon(Icons.Filled.Close, "Clear") }
        },
    )
}

@Composable
fun TransferBar(transfers: List<Transfer>) {
    AnimatedVisibility(transfers.isNotEmpty()) {
        val now = transfers.firstOrNull() ?: return@AnimatedVisibility
        Surface(color = MaterialTheme.colorScheme.secondaryContainer) {
            Column {
                Row(Modifier.padding(start = 16.dp, end = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                    val more = if (transfers.size > 1) " and ${transfers.size - 1} more" else ""
                    Text(
                        "${now.doing} ${now.name}$more",
                        Modifier.weight(1f), maxLines = 1, overflow = TextOverflow.Ellipsis,
                        style = MaterialTheme.typography.bodyMedium,
                    )
                    IconButton({ now.cancelled = true }) { Icon(Icons.Filled.Close, "Cancel") }
                }
                val done = now.progress
                if (done == null) LinearProgressIndicator(Modifier.fillMaxWidth())
                else LinearProgressIndicator({ done }, Modifier.fillMaxWidth())
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun SelectionBar(count: Int, onClose: () -> Unit, onMove: () -> Unit, onTrash: () -> Unit) = TopAppBar(
    title = { Text("$count selected") },
    navigationIcon = { IconButton(onClose) { Icon(Icons.Filled.Close, "Stop selecting") } },
    actions = {
        IconButton(onMove) { Icon(Icons.AutoMirrored.Outlined.DriveFileMove, "Move") }
        IconButton(onTrash) { Icon(Icons.Outlined.Delete, "Move to Trash") }
    },
    colors = TopAppBarDefaults.topAppBarColors(MaterialTheme.colorScheme.secondaryContainer),
)

/** For photos: albums, sharing and saving come before moving them between folders. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun PhotoSelectionBar(
    model: DriveModel, selected: Set<String>, select: (Set<String>) -> Unit, show: (Dialog) -> Unit,
) {
    var more by remember { mutableStateOf(false) }
    val photos = { model.photos(selected) }
    // Nothing yet, right after "Select".
    val any = selected.isNotEmpty()
    TopAppBar(
        title = { Text(if (any) selected.size.toString() else "Select photos") },
        navigationIcon = { IconButton({ select(emptySet()) }) { Icon(Icons.Filled.Close, "Stop selecting") } },
        actions = {
            IconButton({
                model.sendFiles(photos())
                select(emptySet())
            }, enabled = any) { Icon(Icons.Outlined.Share, "Share") }
            IconButton({ show(Dialog.AddToAlbum(selected)) }, enabled = any) { Icon(Icons.Outlined.PhotoAlbum, "Add to an album") }
            IconButton({
                model.moveToTrash(selected)
                select(emptySet())
            }, enabled = any) { Icon(Icons.Outlined.Delete, "Move to Trash") }
            Box {
                IconButton({ more = true }, enabled = any) { Icon(Icons.Filled.MoreVert, "More") }
                DropdownMenu(more, { more = false }) {
                    val item = @Composable { text: String, work: () -> Unit ->
                        DropdownMenuItem({ Text(text) }, {
                            more = false
                            work()
                            select(emptySet())
                        })
                    }
                    val starred = photos().all { it.starred }
                    item(if (starred) "Remove from Starred" else "Add to Starred") { model.starAll(selected, !starred) }
                    model.album?.takeIf { it.own }?.let { item("Take out of this album") { model.removeFromAlbum(selected, it.name) } }
                    item("Save to this phone") { model.saveToPhone(photos()) }
                    item("Move to a folder") { show(Dialog.Move(selected)) }
                }
            }
        },
        colors = TopAppBarDefaults.topAppBarColors(MaterialTheme.colorScheme.secondaryContainer),
    )
}

@Composable
private fun Files(
    model: DriveModel, query: String, selected: Set<String>,
    open: (NodeSummary) -> Unit, select: (NodeSummary) -> Unit, more: (NodeSummary) -> Unit,
) {
    Column(Modifier.fillMaxSize()) {
        if (model.tab == Tab.Files && query.isBlank()) {
            WaitingFiles(model)
            if (model.folder == null) ListItem(
                headlineContent = { Text(Page.SharedFolders.title) },
                supportingContent = { Text("Files that you use together with others") },
                leadingContent = {
                    Box(
                        Modifier.size(44.dp).background(MaterialTheme.colorScheme.secondaryContainer, RoundedCornerShape(11.dp)),
                        Alignment.Center,
                    ) { Icon(Icons.Outlined.Group, null, Modifier.size(24.dp), MaterialTheme.colorScheme.onSecondaryContainer) }
                },
                modifier = Modifier.clickable { model.page = Page.SharedFolders },
            )
        }
        FileList(model, query, selected, open, select, more)
    }
}

/** What other apps saved here and the server does not have yet. Otherwise nobody would know. */
@Composable
private fun WaitingFiles(model: DriveModel) {
    val (broken, whole) = model.waiting.partition { it.broken }
    val names = { files: List<WaitingDocument> ->
        files.take(3).joinToString { it.name } + if (files.size > 3) " and ${files.size - 3} more" else ""
    }
    if (whole.isNotEmpty()) ListItem(
        headlineContent = { Text("Not in your drive yet") },
        supportingContent = { Text("Saved from another app, and only on this phone until now: ${names(whole)}") },
        leadingContent = { Icon(Icons.Outlined.CloudOff, null) },
        trailingContent = { TextButton(model::refresh) { Text("Try now") } },
    )
    if (broken.isNotEmpty()) ListItem(
        headlineContent = { Text("Not saved completely") },
        supportingContent = { Text("Another app stopped halfway. Save it again there: ${names(broken)}") },
        leadingContent = { Icon(Icons.Outlined.CloudOff, null) },
        trailingContent = { TextButton(model::forgetBroken) { Text("Dismiss") } },
    )
}

@Composable
private fun FileList(
    model: DriveModel, query: String, selected: Set<String>,
    open: (NodeSummary) -> Unit, select: (NodeSummary) -> Unit, more: (NodeSummary) -> Unit,
) {
    val nodes = model.nodes
    val folder = model.folder
    val showing = photosShowing(model, if (model.tab == Tab.Files) query else "").orEmpty()
    val listed = remember(nodes, folder, query, model.tab, model.starred, model.sort) {
        nodes.filter {
            when {
                model.tab == Tab.Starred && it.nodeId !in model.starred -> false
                query.isNotBlank() -> it.name.contains(query.trim(), ignoreCase = true)
                model.tab == Tab.Starred -> true
                else -> it.parentId == folder
            }
        }.sortedWith(model.sort.order)
    }
    // Photos that show it come after what has it in the name, the best first.
    val shown = remember(listed, showing) {
        if (showing.isEmpty()) listed else (listed + showing).distinctBy { it.nodeId }
    }
    when {
        shown.isEmpty() && query.isNotBlank() -> Empty(Icons.Filled.Search, "Nothing found", "Try another word.")
        shown.isEmpty() && model.tab == Tab.Starred ->
            Empty(Icons.Outlined.StarOutline, "Nothing starred yet", "Star the files you use most to find them here.")
        shown.isEmpty() ->
            Empty(Icons.Outlined.UploadFile, "Nothing here yet", "Tap + to upload a file or make a folder.")
        model.grid -> LazyVerticalGrid(
            GridCells.Adaptive(160.dp), Modifier.fillMaxSize(),
            contentPadding = PaddingValues(12.dp, 4.dp, 12.dp, 96.dp),
            horizontalArrangement = Arrangement.spacedBy(12.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            items(shown, { it.nodeId }) {
                FileCard(model, it, it.nodeId in selected, Modifier.animateItem(), open, select, more)
            }
        }
        else -> LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(bottom = 96.dp)) {
            items(shown, { it.nodeId }) { node ->
                FileRow(
                    model, node, node.nodeId in selected, node.nodeId in model.starred,
                    model.kept.any { it.id == node.nodeId }, Modifier.animateItem(), open, select, more,
                )
            }
        }
    }
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
internal fun FileRow(
    model: DriveModel, node: NodeSummary, selected: Boolean, starred: Boolean, kept: Boolean, modifier: Modifier,
    open: (NodeSummary) -> Unit, select: (NodeSummary) -> Unit, more: (NodeSummary) -> Unit,
) {
    ListItem(
        headlineContent = { Text(node.name, maxLines = 1, overflow = TextOverflow.Ellipsis) },
        supportingContent = {
            Row(verticalAlignment = Alignment.CenterVertically) {
                if (starred) {
                    Icon(Icons.Filled.Star, "Starred", Modifier.padding(end = 4.dp).size(14.dp))
                }
                if (kept) {
                    Icon(Icons.Outlined.OfflinePin, "On this phone", Modifier.padding(end = 4.dp).size(14.dp))
                }
                Text(detail(node), maxLines = 1)
            }
        },
        leadingContent = {
            // A list is for looking through a lot, so it does not fetch every picture in it.
            if (inPhotos(node)) Preview(model, node, false, Modifier.size(44.dp).clip(RoundedCornerShape(11.dp))) { FileIcon(node) }
            else FileIcon(node)
        },
        trailingContent = { IconButton({ more(node) }) { Icon(Icons.Filled.MoreVert, "More for ${node.name}") } },
        colors = ListItemDefaults.colors(
            containerColor = if (selected) MaterialTheme.colorScheme.secondaryContainer else Color.Transparent,
        ),
        modifier = modifier.combinedClickable(onLongClick = { select(node) }) { open(node) }
            .semantics { this.selected = selected },
    )
}

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun FileCard(
    model: DriveModel, node: NodeSummary, selected: Boolean, modifier: Modifier,
    open: (NodeSummary) -> Unit, select: (NodeSummary) -> Unit, more: (NodeSummary) -> Unit,
) {
    Card(
        modifier.clip(CardDefaults.shape).combinedClickable(onLongClick = { select(node) }) { open(node) }
            .semantics { this.selected = selected },
        colors = CardDefaults.cardColors(
            if (selected) MaterialTheme.colorScheme.secondaryContainer else MaterialTheme.colorScheme.surfaceContainer
        ),
    ) {
        Box(Modifier.fillMaxWidth().aspectRatio(1.6f), Alignment.Center) {
            if (inPhotos(node)) Preview(model, node, true, Modifier.fillMaxSize()) { FileIcon(node, 64) }
            else FileIcon(node, 64)
        }
        Row(Modifier.padding(start = 14.dp, bottom = 6.dp), verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f)) {
                Text(node.name, maxLines = 1, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.titleSmall)
                Text(
                    detail(node), maxLines = 1, overflow = TextOverflow.Ellipsis,
                    style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
            IconButton({ more(node) }) { Icon(Icons.Filled.MoreVert, "More for ${node.name}") }
        }
    }
}

@Composable
internal fun FileIcon(node: NodeSummary, size: Int = 44) = FileIcon(node.isDir, node.name.lowercase(), node.mimeType, size)

@Composable
private fun FileIcon(isDir: Boolean, name: String, type: String, size: Int = 44) {
    val (icon, color) = when {
        isDir -> Icons.Filled.Folder to MaterialTheme.colorScheme.primary
        type.startsWith("image/") -> Icons.Filled.Image to Color(0xFF2E9E5B)
        type.startsWith("video/") -> Icons.Filled.Movie to Color(0xFFD9534F)
        type.startsWith("audio/") -> Icons.Filled.AudioFile to Color(0xFF9C5BD0)
        type == "application/pdf" || name.endsWith(".pdf") -> Icons.Filled.PictureAsPdf to Color(0xFFD9453A)
        listOf(".zip", ".7z", ".rar", ".gz").any(name::endsWith) -> Icons.Filled.FolderZip to Color(0xFFC98A12)
        listOf(".xls", ".xlsx", ".csv", ".ods").any(name::endsWith) -> Icons.Filled.TableChart to Color(0xFF2E9E5B)
        else -> Icons.Filled.Description to Color(0xFF4A83D9)
    }
    Box(
        Modifier.size(size.dp).background(color.copy(alpha = 0.14f), RoundedCornerShape((size / 4).dp)),
        Alignment.Center,
    ) { Icon(icon, null, Modifier.size((size * 0.55).dp), color) }
}

@Composable
internal fun detail(node: NodeSummary): String {
    val changed = ago(node.updatedAt * 1000).replaceFirstChar(Char::uppercase)
    return if (node.isDir) changed else "${size(node.sizeBytes)} · $changed"
}

private fun ago(then: Long): String {
    val now = System.currentTimeMillis()
    // The server's clock may be a little ahead of the phone's.
    return if (then > now - DateUtils.MINUTE_IN_MILLIS) "just now" else DateUtils.getRelativeTimeSpanString(
        then, now, DateUtils.MINUTE_IN_MILLIS, DateUtils.FORMAT_ABBREV_ALL,
    ).toString()
}

@Composable
fun size(bytes: ULong) = Formatter.formatShortFileSize(LocalContext.current, bytes.toLong())

@Composable
internal fun Trash(all: List<TrashItem>, restore: (TrashItem) -> Unit, forever: ((TrashItem) -> Unit)?) {
    // What is in a folder comes back with it, so only the folder is shown.
    val items = remember(all) {
        val ids = all.mapTo(HashSet()) { it.nodeId }
        all.filter { it.parentId !in ids }
    }
    if (items.isEmpty()) {
        Empty(Icons.Outlined.Delete, "Trash is empty", "Deleted files wait here before they are gone for good.")
        return
    }
    LazyColumn(Modifier.fillMaxSize()) {
        items(items, { it.nodeId }) { item ->
            // A day that has begun counts as a day.
            val seconds = item.expiresAt - System.currentTimeMillis() / 1000
            val days = (seconds / 86_400 + if (seconds % 86_400 > 0) 1 else 0).coerceAtLeast(0)
            ListItem(
                headlineContent = { Text(item.name, maxLines = 1, overflow = TextOverflow.Ellipsis) },
                supportingContent = {
                    val left = when {
                        item.expiresAt == Long.MAX_VALUE -> "Kept until you delete it"
                        days == 1L -> "1 day left"
                        else -> "$days days left"
                    }
                    Text(if (item.isDir) left else "${size(item.sizeBytes)} · $left")
                },
                leadingContent = { FileIcon(item.isDir, item.name.lowercase(), item.mimeType) },
                trailingContent = {
                    Row {
                        IconButton({ restore(item) }) { Icon(Icons.Outlined.Restore, "Restore ${item.name}") }
                        if (forever != null) IconButton({ forever(item) }) {
                            Icon(Icons.Outlined.DeleteForever, "Delete ${item.name} for good")
                        }
                    }
                },
            )
        }
    }
}

@Composable
private fun Account(model: DriveModel, onSignOut: () -> Unit) {
    Column(
        Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp),
    ) {
        model.usage?.let { usage ->
            Card(Modifier.fillMaxWidth()) {
                Column(Modifier.padding(20.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    Text("Storage", style = MaterialTheme.typography.titleMedium)
                    // Not every server can tell how much is free.
                    val limit = usage.limitBytes
                    if (limit != null) {
                        val kept = usage.usedBytes + usage.reclaimableBytes
                        LinearProgressIndicator(
                            { (kept.toDouble() / limit.toDouble()).toFloat().coerceIn(0f, 1f) },
                            Modifier.fillMaxWidth(),
                        )
                        Text("${size(kept)} of ${size(limit)} used")
                    } else if (usage.freeBytes > 0u) {
                        val total = usage.usedBytes + usage.freeBytes
                        LinearProgressIndicator(
                            { (usage.usedBytes.toDouble() / total.toDouble()).toFloat() },
                            Modifier.fillMaxWidth().height(8.dp),
                        )
                        Text("${size(usage.usedBytes)} used, ${size(usage.freeBytes)} free")
                    } else {
                        Text("${size(usage.usedBytes)} used")
                    }
                    // A server from before it could make backups does not say.
                    usage.backupsOn?.let { on ->
                        val last = usage.lastBackupAt
                        val late = last == null || System.currentTimeMillis() - last > 2 * DateUtils.DAY_IN_MILLIS
                        Text(
                            when {
                                !on -> "The server makes no backups"
                                last == null -> "The server has not made a backup yet"
                                else -> "Server backed up " + ago(last)
                            },
                            color = if (on && late) MaterialTheme.colorScheme.error
                            else MaterialTheme.colorScheme.onSurfaceVariant,
                            style = MaterialTheme.typography.bodyMedium,
                        )
                    }
                }
            }
        }
        Card(Modifier.fillMaxWidth()) {
            Fact(Icons.Outlined.AccountCircle, "Signed in as", model.email)
            Fact(Icons.Outlined.Dns, "Server", shownAddress(model.server))
        }
        // Only for the one who manages the server. Statistics, limits and email are in the Windows app.
        if (model.usage?.isAdmin == true) Card(Modifier.fillMaxWidth()) {
            Action(Icons.Outlined.Group, Page.People.title) { model.page = Page.People }
        }
        listOf(
            listOf(
                Icons.Outlined.Link to Page.Links, Icons.Outlined.OfflinePin to Page.Offline,
                Icons.Outlined.PhotoLibrary to Page.Backup, Icons.Outlined.ImageSearch to Page.Finder,
                Icons.Outlined.Timeline to Page.Activity,
                Icons.Outlined.History to Page.Keeping,
            ),
            listOf(
                Icons.Outlined.Fingerprint to Page.Lock, Icons.Outlined.Security to Page.TwoStep,
                Icons.Outlined.Password to Page.Password, Icons.Outlined.Key to Page.RecoveryKey,
                Icons.Outlined.Devices to Page.Devices, Icons.Outlined.PhonelinkErase to Page.LostDevice,
            ),
        ).forEach { group ->
            Card(Modifier.fillMaxWidth()) {
                group.forEach { (icon, page) -> Action(icon, page.title) { model.page = page } }
            }
        }
        Card(Modifier.fillMaxWidth()) {
            Action(Icons.AutoMirrored.Outlined.Logout, "Sign out", onSignOut)
            Action(Icons.Outlined.PersonRemove, Page.DeleteAccount.title) { model.page = Page.DeleteAccount }
        }
        if (Updates.HERE) UpdateCard(model)
        Card(Modifier.fillMaxWidth()) {
            Fact(Icons.Outlined.Info, "Version", BuildConfig.VERSION_NAME)
            Fact(Icons.Outlined.Lock, "Encryption", "On this phone, before anything is sent")
            Fact(Icons.Outlined.Code, "Licence", "Open source, AGPL 3.0")
        }
    }
}

@Composable
private fun OlderCopy(model: DriveModel) {
    var sure by remember { mutableStateOf(false) }
    Empty(
        Icons.Outlined.History, "The server went back in time",
        "It is showing an older copy of your drive than this phone has seen, so newer files may be missing. " +
            "Nothing was changed. If you restored the server from a backup, you can go on with the older copy: " +
            "photos on this phone are backed up again, and files kept on this phone stay as they are. " +
            "If you did not, don't, and find out what happened to the server first.",
    ) {
        OutlinedButton(model::refresh) { Text("Check again") }
        TextButton({ sure = true }) { Text("Go on with the older copy") }
    }
    if (sure) AlertDialog(
        { sure = false },
        confirmButton = {
            TextButton({
                sure = false
                model.acceptOlderCopy()
            }) { Text("Go on") }
        },
        dismissButton = { TextButton({ sure = false }) { Text("Cancel") } },
        title = { Text("Go on with the older copy?") },
        text = {
            Text(
                "Only do this if you know that the server was restored from a backup. If you locked out a lost " +
                    "device since that backup was made, do that again afterwards."
            )
        },
    )
}

@Composable
private fun UpdateCard(model: DriveModel) {
    val new = model.update
    Card({ if (new == null) model.lookForUpdate(asked = true) else model.installUpdate() }, Modifier.fillMaxWidth()) {
        Fact(
            Icons.Outlined.SystemUpdate, if (new == null) "Check for a new version" else "Update the app",
            model.updateStatus ?: new?.let { "Version ${it.version} is on GitHub" },
        )
    }
}

/** New versions on GitHub, for the top of the first screen. They stay there until they are installed. */
@Composable
fun NewVersions(model: DriveModel) {
    var how by remember { mutableStateOf(false) }
    // What the server tells the one who manages it, such as a backup that did not work.
    model.usage?.warnings.orEmpty().takeIf { it.isNotEmpty() }?.let { said ->
        ListItem(
            headlineContent = { Text(said.first()) },
            supportingContent = said.drop(1).takeIf { it.isNotEmpty() }?.let { more -> { Text(more.joinToString(" ")) } },
            leadingContent = { Icon(Icons.Outlined.ErrorOutline, null) },
            colors = ListItemDefaults.colors(containerColor = MaterialTheme.colorScheme.errorContainer),
        )
    }
    // The server goes first, since a newer app may need something that an older server does not have.
    model.serverUpdate?.let {
        if (model.usage?.serverUpdatesItself == true) NewVersion("New server version: $it", "Your server installs it overnight")
        else NewVersion("New server version: $it", "It now runs ${model.usage?.serverVersion?.removePrefix("v")}", "How") { how = true }
    }
    model.update?.let {
        val wait = if (model.updatesItself) "Installs itself overnight" else "From GitHub"
        NewVersion("New app version: ${it.version}", model.updateStatus ?: wait, "Update", model::installUpdate)
    }
    if (how) AlertDialog(
        { how = false },
        confirmButton = { TextButton({ model.shareText(SERVER_UPDATE) }) { Text("Send it to a computer") } },
        dismissButton = { TextButton({ how = false }) { Text("Close") } },
        title = { Text("Update your server") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                Text(
                    "Sign in to the server, as when you set it up, and run this line. Your files, passwords and " +
                        "settings stay. After that, the server updates itself."
                )
                SelectionContainer { Text(SERVER_UPDATE, fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall) }
            }
        },
    )
}

private const val SERVER_UPDATE =
    "curl -fsSL https://github.com/mrzta/opsdesk-drive/releases/latest/download/install.sh | sudo bash"

@Composable
private fun NewVersion(title: String, detail: String, button: String? = null, onClick: () -> Unit = {}) {
    ListItem(
        headlineContent = { Text(title) },
        supportingContent = { Text(detail) },
        leadingContent = { Icon(Icons.Outlined.SystemUpdate, null) },
        trailingContent = button?.let { { Button(onClick) { Text(it) } } },
        colors = ListItemDefaults.colors(containerColor = MaterialTheme.colorScheme.secondaryContainer),
    )
}

@Composable
private fun Fact(icon: ImageVector, title: String, detail: String?) {
    ListItem(
        headlineContent = { Text(title) },
        supportingContent = detail?.let { { Text(it) } },
        leadingContent = { Icon(icon, null) },
        colors = ListItemDefaults.colors(containerColor = Color.Transparent),
    )
}

/** Scrolls, so that pulling down to refresh also works here. */
@Composable
internal fun Empty(icon: ImageVector, title: String, detail: String, more: @Composable () -> Unit = {}) {
    Column(
        Modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(32.dp),
        Arrangement.spacedBy(12.dp, Alignment.CenterVertically), Alignment.CenterHorizontally,
    ) {
        Box(
            Modifier.size(96.dp).background(MaterialTheme.colorScheme.secondaryContainer, MaterialTheme.shapes.extraLarge),
            Alignment.Center,
        ) { Icon(icon, null, Modifier.size(44.dp), MaterialTheme.colorScheme.onSecondaryContainer) }
        Text(title, style = MaterialTheme.typography.titleLarge)
        Text(detail, textAlign = TextAlign.Center, color = MaterialTheme.colorScheme.onSurfaceVariant)
        more()
    }
}

@Composable
internal fun Action(icon: ImageVector, text: String, onClick: () -> Unit) {
    ListItem(
        headlineContent = { Text(text) },
        leadingContent = { Icon(icon, null) },
        colors = ListItemDefaults.colors(containerColor = Color.Transparent),
        modifier = Modifier.combinedClickable(onClick = onClick),
    )
}

@Composable
internal fun ConfirmDialog(title: String, text: String, yes: String, close: () -> Unit, onYes: () -> Unit) {
    AlertDialog(
        close, title = { Text(title) }, text = { Text(text) },
        confirmButton = {
            TextButton({
                close()
                onYes()
            }) { Text(yes) }
        },
        dismissButton = { TextButton(close) { Text("Cancel") } },
    )
}

@Composable
internal fun NameDialog(
    title: String, before: String, yes: String, close: () -> Unit, label: String = "Name", onYes: (String) -> Unit,
) {
    var name by remember { mutableStateOf(before) }
    val focus = remember { FocusRequester() }
    LaunchedEffect(Unit) { focus.requestFocus() }
    AlertDialog(
        close, title = { Text(title) },
        text = {
            OutlinedTextField(
                name, { name = it }, Modifier.focusRequester(focus), label = { Text(label) }, singleLine = true,
            )
        },
        confirmButton = {
            TextButton({
                close()
                onYes(name.trim())
            }, enabled = name.isNotBlank() && name.trim() != before) { Text(yes) }
        },
        dismissButton = { TextButton(close) { Text("Cancel") } },
    )
}

@Composable
internal fun PlaceDialog(
    title: String, moving: Set<String>, nodes: List<NodeSummary>, close: () -> Unit,
    topName: String = "Top of the drive", onChoose: (String?) -> Unit,
) {
    val from = remember(moving, nodes) { nodes.filter { it.nodeId in moving }.map { it.parentId }.toSet() }
    val places = remember(moving, nodes) {
        // A folder can't go into itself or anything below it.
        val parents = nodes.associate { it.nodeId to it.parentId }
        nodes.filter { it.isDir && setOf(it.nodeId) != from }.filter { place ->
            generateSequence(place.nodeId) { parents[it] }.take(nodes.size + 1).none(moving::contains)
        }.sortedBy { it.path.lowercase() }
    }
    val top = from != setOf(null)
    val choose = { to: String? ->
        onChoose(to)
        if (moving.isNotEmpty()) close()
    }
    AlertDialog(
        close, title = { Text(title, maxLines = 2, overflow = TextOverflow.Ellipsis) },
        text = {
            LazyColumn {
                if (top) item { Action(Icons.Outlined.Folder, topName) { choose(null) } }
                items(places, { it.nodeId }) {
                    Action(Icons.Outlined.Folder, it.path.trim('/').ifEmpty { it.name }) { choose(it.nodeId) }
                }
                if (places.isEmpty() && !top) item { Text("There is no other folder yet.") }
            }
        },
        confirmButton = { TextButton(close) { Text("Cancel") } },
    )
}

@Composable
private fun RequestDialog(model: DriveModel, folder: NodeSummary, close: () -> Unit) {
    var days by remember { mutableStateOf<Int?>(7) }
    var files by remember { mutableStateOf("20") }
    var size by remember { mutableStateOf("1024") }
    val count = files.toUIntOrNull()?.takeIf { it in 1u..10_000u }
    val megabytes = size.toULongOrNull()?.takeIf { it in 1uL..1_048_576uL }
    val number = KeyboardOptions(keyboardType = KeyboardType.Number)
    AlertDialog(
        close, title = { Text("Ask others for files") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                Text("Anyone with the link can send files into \"${folder.name}\", encrypted before they are sent.")
                DayChips(days) { days = it }
                OutlinedTextField(
                    files, { files = it }, label = { Text("Most files") }, singleLine = true,
                    isError = count == null, keyboardOptions = number,
                )
                OutlinedTextField(
                    size, { size = it }, label = { Text("Largest file, in MB") }, singleLine = true,
                    isError = megabytes == null, keyboardOptions = number,
                )
            }
        },
        confirmButton = {
            TextButton(
                {
                    close()
                    model.requestFiles(folder, megabytes!! * 1024u * 1024u, count!!, days)
                },
                enabled = count != null && megabytes != null,
            ) { Text("Make a link") }
        },
        dismissButton = { TextButton(close) { Text("Cancel") } },
    )
}

@Composable
internal fun DayChips(days: Int?, choose: (Int?) -> Unit) = Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
    listOf(1 to "1 day", 7 to "7 days", null to "Always").forEach { (value, label) ->
        FilterChip(days == value, { choose(value) }, { Text(label) })
    }
}

@Composable
fun ShareDialog(node: NodeSummary, close: () -> Unit, onShare: (Int?, String) -> Unit) {
    var days by remember { mutableStateOf<Int?>(7) }
    var password by remember { mutableStateOf("") }
    AlertDialog(
        close, title = { Text("Share a link") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                Text("Anyone with the link can open \"${node.name}\". How long should it work?")
                DayChips(days) { days = it }
                OutlinedTextField(
                    password, { password = it }, label = { Text("Password (optional)") }, singleLine = true,
                    visualTransformation = PasswordVisualTransformation(),
                )
            }
        },
        confirmButton = {
            TextButton({
                close()
                onShare(days, password)
            }) { Text("Share") }
        },
        dismissButton = { TextButton(close) { Text("Cancel") } },
    )
}
