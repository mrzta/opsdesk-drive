package com.opsdesk.drive.ui

import android.Manifest
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.MediaStore
import android.provider.Settings
import android.text.format.DateUtils
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.IntentSenderRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.ListItem
import androidx.compose.material3.ListItemDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.autofill.ContentType
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentType
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.unit.dp
import com.opsdesk.drive.DriveModel
import com.opsdesk.drive.Freeable
import com.opsdesk.drive.Page
import com.opsdesk.drive.PhoneFolder
import com.opsdesk.drive.PhotoBackup
import com.opsdesk.drive.ffi.ActivityEntry
import com.opsdesk.drive.ffi.DriveClient
import com.opsdesk.drive.ffi.FolderInvitation
import com.opsdesk.drive.ffi.FolderMember
import com.opsdesk.drive.ffi.OpenFolderInvite
import com.opsdesk.drive.ffi.FolderRole
import com.opsdesk.drive.ffi.Invitation
import com.opsdesk.drive.ffi.NodeSummary
import com.opsdesk.drive.ffi.PersonSummary
import com.opsdesk.drive.ffi.RetentionSettings
import com.opsdesk.drive.ffi.ShareSummary
import com.opsdesk.drive.ffi.TwoStepSetup
import com.opsdesk.drive.ffi.changePassword
import com.opsdesk.drive.ffi.confirmTwoStepSetup
import com.opsdesk.drive.ffi.createRecoveryKey
import com.opsdesk.drive.ffi.deleteAccount
import com.opsdesk.drive.ffi.disableTwoStep
import com.opsdesk.drive.ffi.getTwoStepStatus
import com.opsdesk.drive.ffi.photoModel
import com.opsdesk.drive.ffi.replaceVaultKeys
import com.opsdesk.drive.ffi.startTwoStepSetup
import com.opsdesk.drive.plain
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

@Composable
fun PageContents(model: DriveModel, page: Page, activity: Activity) {
    Box(Modifier.fillMaxSize(), Alignment.TopCenter) {
        Column(
            Modifier.widthIn(max = 640.dp).fillMaxSize().imePadding().verticalScroll(rememberScrollState())
                .padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp),
        ) {
            when (page) {
                Page.Links -> LinksPage(model)
                Page.Offline -> OfflinePage(model)
                Page.Backup -> BackupPage(model)
                Page.PhoneFolders -> PhoneFoldersPage(model)
                Page.FreeSpace -> FreeSpacePage(model)
                Page.Finder -> FinderPage(model)
                Page.Lock -> LockPage(model, activity)
                Page.TwoStep -> TwoStepPage(model)
                Page.Password -> PasswordPage(model, activity)
                Page.LostDevice -> LostDevicePage(model, activity)
                Page.DeleteAccount -> DeleteAccountPage(model)
                Page.RecoveryKey -> RecoveryKeyPage(model)
                Page.Devices -> DevicesPage(model)
                is Page.AddDevice -> AddDevicePage(page)
                Page.ScanDevice -> {
                    Explain("For a new computer. There, choose Sign in with your phone, and hold this phone up to the code.")
                    Scanner(model::willPick, model::scanned)
                }
                is Page.LetIn -> LetInPage(model, page)
                Page.Activity -> ActivityPage(model)
                Page.People -> PeoplePage(model)
                Page.Keeping -> KeepingPage(model)
                is Page.Versions -> VersionsPage(model, page.node, page.inShared)
                Page.SharedFolders -> SharedFoldersPage(model)
                Page.Shared -> {}
                Page.FolderPeople -> FolderPeoplePage(model)
                // Another invitation is another page, and not this one with another button.
                is Page.JoinFolder -> key(page.code) { JoinFolderPage(model, page.code) }
            }
        }
    }
}

// --- Parts ---

@Composable
private fun Explain(text: String) = Text(text, color = MaterialTheme.colorScheme.onSurfaceVariant)

@Composable
private fun Title(text: String) = Text(text, style = MaterialTheme.typography.titleMedium)

@Composable
private fun <T> Rows(items: List<T>, empty: String, row: @Composable (T) -> Unit) {
    if (items.isEmpty()) return Explain(empty)
    Card(Modifier.fillMaxWidth()) {
        items.forEachIndexed { at, item ->
            if (at > 0) HorizontalDivider()
            row(item)
        }
    }
}

@Composable
private fun Line(title: String, detail: String?, modifier: Modifier = Modifier, end: (@Composable () -> Unit)? = null) {
    ListItem(
        headlineContent = { Text(title) },
        supportingContent = detail?.let { { Text(it) } },
        trailingContent = end,
        colors = ListItemDefaults.colors(containerColor = Color.Transparent),
        modifier = modifier,
    )
}

@Composable
private fun Toggle(title: String, detail: String?, on: Boolean, enabled: Boolean = true, change: (Boolean) -> Unit) =
    Line(title, detail, Modifier.toggleable(on, enabled, Role.Switch, onValueChange = change)) {
        Switch(on, null, enabled = enabled)
    }

@Composable
private fun <T> Choices(options: List<Pair<T, String>>, chosen: T, choose: (T) -> Unit) = Card(Modifier.fillMaxWidth()) {
    options.forEach { (value, label) ->
        ListItem(
            headlineContent = { Text(label) },
            leadingContent = { RadioButton(chosen == value, null) },
            colors = ListItemDefaults.colors(containerColor = Color.Transparent),
            modifier = Modifier.selectable(chosen == value, role = Role.RadioButton) { choose(value) },
        )
    }
}

@Composable
private fun Input(
    label: String, value: String, type: KeyboardType = KeyboardType.Password, fill: ContentType? = null,
    change: (String) -> Unit,
) = OutlinedTextField(
    value, change, Modifier.fillMaxWidth().semantics { if (fill != null) contentType = fill },
    label = { Text(label) }, singleLine = true,
    visualTransformation = if (type == KeyboardType.Password) PasswordVisualTransformation() else VisualTransformation.None,
    keyboardOptions = KeyboardOptions(autoCorrectEnabled = false, keyboardType = type),
)

@Composable
private fun Secret(text: String) = Card(Modifier.fillMaxWidth()) {
    SelectionContainer { Text(text, Modifier.padding(20.dp), fontFamily = FontFamily.Monospace) }
}

/** Something the server has to be asked for. Shows that it is busy, or what went wrong. */
private class Asked<T>(private val get: suspend () -> Result<T>) {
    var value by mutableStateOf<T?>(null)
    private var problem by mutableStateOf<String?>(null)
    var round by mutableIntStateOf(0)

    suspend fun load() {
        get().onSuccess {
            value = it
            problem = null
        }.onFailure { problem = plain(it) }
    }

    fun again() {
        round++
    }

    @Composable
    fun Show(content: @Composable (T) -> Unit) {
        val now = value
        val wrong = problem
        when {
            now != null -> content(now)
            wrong != null -> {
                Text(wrong)
                OutlinedButton(::again) { Text("Try again") }
            }
            else -> CircularProgressIndicator()
        }
    }
}

@Composable
private fun <T> asked(model: DriveModel, inShared: Boolean = false, work: (DriveClient) -> T): Asked<T> {
    val asked = remember { Asked { model.withDrive(inShared, work) } }
    LaunchedEffect(asked.round) { asked.load() }
    return asked
}

/** For buttons that ask the server for something: one at a time, with the problem as a message. */
private class Doing(private val model: DriveModel, private val inShared: Boolean, private val launch: (suspend () -> Unit) -> Unit) {
    var busy by mutableStateOf(false)
        private set

    fun <T> start(work: (DriveClient) -> T, done: suspend (T) -> Unit) {
        if (busy) return
        busy = true
        launch {
            try {
                model.withDrive(inShared, work).onSuccess { done(it) }.onFailure { model.say(plain(it)) }
            } finally {
                busy = false
            }
        }
    }
}

@Composable
private fun doing(model: DriveModel, inShared: Boolean = false): Doing {
    val scope = rememberCoroutineScope()
    return remember { Doing(model, inShared) { work -> scope.launch { work() } } }
}

private fun day(context: Context, seconds: Long) = DateUtils.formatDateTime(
    context, seconds * 1000, DateUtils.FORMAT_SHOW_DATE or DateUtils.FORMAT_SHOW_YEAR or DateUtils.FORMAT_ABBREV_MONTH,
)

private fun moment(context: Context, seconds: Long) = DateUtils.formatDateTime(
    context, seconds * 1000, DateUtils.FORMAT_SHOW_DATE or DateUtils.FORMAT_SHOW_TIME or DateUtils.FORMAT_ABBREV_MONTH,
)

private fun nameOf(model: DriveModel, id: String) =
    model.nodes.find { it.nodeId == id }?.name ?: "Something no longer in the drive"

// --- Pages ---

@Composable
private fun LinksPage(model: DriveModel) {
    val context = LocalContext.current
    val shares = asked(model) { it.listShares() }
    val requests = asked(model) { it.listFileRequests() }
    val doing = doing(model)
    val now = System.currentTimeMillis() / 1000

    var changing by remember { mutableStateOf<Pair<LinkChange, ShareSummary>?>(null) }
    /** A request, and what was sent through it that cannot be opened. */
    var damaged by remember { mutableStateOf<Pair<String, List<String>>?>(null) }

    Title("Shared links")
    shares.Show { all ->
        Rows(all, "Nothing is shared. To share, tap the dots next to a file or folder.") { share ->
            Column {
                val url = share.url
                Line(
                    nameOf(model, share.nodeId),
                    (share.expires?.let { "Works until ${day(context, it)}" } ?: "Works until you turn it off") + when {
                        url == null -> ". Made before the app kept links, so it cannot be shown again"
                        share.hasPassword -> ", with a password"
                        else -> ""
                    },
                )
                Row(Modifier.padding(start = 4.dp, bottom = 4.dp)) {
                    if (url != null) TextButton({ model.shareText(url) }) { Text("Share link") }
                    Box {
                        var open by remember { mutableStateOf(false) }
                        val choose = { what: LinkChange ->
                            open = false
                            changing = what to share
                        }
                        TextButton({ open = true }) { Text("More") }
                        DropdownMenu(open, { open = false }) {
                            if (url != null) DropdownMenuItem({ Text("Show QR code") }, { choose(LinkChange.Qr) })
                            if (share.canChangeEnd) {
                                DropdownMenuItem({ Text("Change end date") }, { choose(LinkChange.End) })
                            }
                            DropdownMenuItem({ Text("Change password") }, { choose(LinkChange.Password) })
                            DropdownMenuItem({ Text("Turn off") }, {
                                open = false
                                doing.start({ it.revokeShare(share.shareId) }) {
                                    model.say("Link turned off")
                                    shares.again()
                                }
                            })
                        }
                    }
                }
            }
        }
    }
    changing?.let { (what, share) ->
        LinkDialog(what, share, nameOf(model, share.nodeId), { changing = null }) { work ->
            doing.start(work) { changed ->
                shares.again()
                // A new password makes a new link, which has to go to whoever had the old one.
                if (changed != null) model.shareText(changed) else model.say("End date changed")
            }
        }
    }
    damaged?.let { (request, uploads) ->
        DamagedDialog(uploads.size, { damaged = null }) {
            damaged = null
            doing.start({ it.removeUnreadableUploads(request, uploads) }) {
                model.say(if (uploads.size == 1) "Damaged file removed" else "Damaged files removed")
                requests.again()
            }
        }
    }
    Title("File requests")
    requests.Show { all ->
        Rows(all, "No requests. To let someone send you files, tap the dots next to a folder.") { request ->
            Column {
                val until = request.expiresAt
                Line(
                    "Into ${nameOf(model, request.folderId)}",
                    when {
                        request.uploadsReceived == 0uL -> "No files yet"
                        else -> "${request.uploadsPending} waiting, ${request.uploadsReceived} of ${request.maxFiles} received"
                    } + when {
                        request.ended -> ", ended"
                        until == null -> ""
                        until <= now -> ", ended"
                        else -> ", until ${day(context, until)}"
                    },
                )
                Row(Modifier.padding(start = 4.dp, bottom = 4.dp)) {
                    TextButton({
                        doing.start({ it.fetchFileRequestUploads(request.requestId) }) { (files, unreadable) ->
                            if (unreadable.isNotEmpty()) damaged = request.requestId to unreadable
                            val into = files.firstOrNull()?.folderId?.ifEmpty { null }
                                ?.let { id -> model.nodes.find { it.nodeId == id }?.name ?: "their folder" }
                                ?: "the top of your files, as their folder is gone"
                            if (files.isNotEmpty() || unreadable.isEmpty()) model.say(
                                when (files.size) {
                                    0 -> "No new files yet"
                                    1 -> "Collected 1 file into $into"
                                    else -> "Collected ${files.size} files into $into"
                                }
                            )
                            requests.again()
                            model.refresh()
                        }
                    }) { Text("Collect files") }
                    if (!request.ended) TextButton({
                        doing.start({ it.fileRequestLink(request.requestId) }) { model.shareText(it) }
                    }) { Text("Share link") }
                    if (!request.ended) TextButton({
                        doing.start({ it.disableFileRequest(request.requestId) }) {
                            model.say("Request turned off")
                            requests.again()
                        }
                    }) { Text("Turn off") }
                }
            }
        }
    }
}

/** Damaged files would wait in the list for ever, and the request with them. */
@Composable
private fun DamagedDialog(count: Int, close: () -> Unit, remove: () -> Unit) = AlertDialog(
    close,
    title = { Text(if (count == 1) "1 file cannot be opened" else "$count files cannot be opened") },
    text = {
        Text(
            if (count == 1) {
                "It is damaged, so nothing in it can be read. Ask whoever sent it to send it again. " +
                    "Until you remove it, it waits in this list."
            } else {
                "They are damaged, so nothing in them can be read. Ask whoever sent them to send them again. " +
                    "Until you remove them, they wait in this list."
            }
        )
    },
    confirmButton = { TextButton(remove) { Text("Remove") } },
    dismissButton = { TextButton(close) { Text("Keep") } },
)

private enum class LinkChange { Qr, End, Password }

/** `change` gets what to ask the server for, which gives the new link if there is one. */
@Composable
private fun LinkDialog(
    what: LinkChange, share: ShareSummary, name: String, close: () -> Unit, change: ((DriveClient) -> String?) -> Unit,
) {
    var days by remember { mutableStateOf<Int?>(7) }
    var password by remember { mutableStateOf("") }
    AlertDialog(
        close,
        title = {
            Text(
                when (what) {
                    LinkChange.Qr -> "QR code for the link"
                    LinkChange.End -> "Change end date"
                    LinkChange.Password -> "Change password"
                }
            )
        },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                when (what) {
                    LinkChange.Qr -> {
                        QrCodeView(share.url.orEmpty(), "QR code for the link to $name")
                        Text(
                            "Whoever scans it can open \"$name\"" +
                                if (share.hasPassword) ", with the password." else ", without an account."
                        )
                    }
                    LinkChange.End -> {
                        Text("How long should the link to \"$name\" work from now on?")
                        DayChips(days) { days = it }
                    }
                    LinkChange.Password -> {
                        Text(
                            "The link changes with its password. The old link stops working, so send the new " +
                                "one. It shows \"$name\" as it is now."
                        )
                        OutlinedTextField(
                            password, { password = it }, label = { Text("New password (empty for none)") },
                            singleLine = true, visualTransformation = PasswordVisualTransformation(),
                        )
                    }
                }
            }
        },
        confirmButton = {
            TextButton({
                close()
                val id = share.shareId
                val until = days?.let { System.currentTimeMillis() / 1000 + it * 86_400L }
                val locked = password.ifEmpty { null }
                when (what) {
                    LinkChange.Qr -> {}
                    LinkChange.End -> change {
                        it.changeShareEnd(id, until)
                        null
                    }
                    LinkChange.Password -> change { it.changeSharePassword(id, locked).url }
                }
            }) {
                Text(
                    when (what) {
                        LinkChange.Qr -> "Done"
                        LinkChange.End -> "Save"
                        LinkChange.Password -> "Change"
                    }
                )
            }
        },
        dismissButton = if (what == LinkChange.Qr) null else ({ TextButton(close) { Text("Cancel") } }),
    )
}

@Composable
private fun OfflinePage(model: DriveModel) {
    Explain("These files open without a connection. They are encrypted on this phone.")
    Rows(model.kept.sortedBy { it.path }, "Nothing yet. Tap the dots next to a file and choose \"Keep on this phone\".") {
        val where = when {
            it.missing -> "No longer in the drive"
            it.ahead -> "Newer than the one in the drive"
            else -> it.path
        }
        Line(it.name, where) {
            Row {
                TextButton({ model.openKept(it) }) { Text("Open") }
                TextButton({ model.dropOffline(it.id) }) { Text("Remove") }
            }
        }
    }
}

@Composable
private fun FinderPage(model: DriveModel) {
    val finder = model.finder
    val doing = doing(model)
    var on by remember { mutableStateOf(finder.on) }
    var anyNetwork by remember { mutableStateOf(finder.anyNetwork) }
    var status by remember { mutableStateOf(finder.status) }
    var sure by remember { mutableStateOf(false) }
    LaunchedEffect(on) {
        while (true) {
            status = finder.status
            delay(1000)
        }
    }
    val turnOn = {
        model.session?.let {
            finder.turnOn(it, anyNetwork)
            on = true
        }
    }
    Explain("Search for words such as \"dog on a beach\". Tap the magnifying glass in Photos.")
    Explain(
        "This phone looks at your photos itself, while it is charging. Your server sees neither the photos nor what " +
            "you search for. What was found is encrypted and shared with your other devices."
    )
    Card(Modifier.fillMaxWidth()) {
        Toggle("Find photos by what they show", "Needs ${photoModel().sizeBytes / 1_000_000u} MB on this phone", on) {
            if (it) turnOn() else {
                finder.turnOffAndTidy()
                on = false
            }
        }
        HorizontalDivider()
        Toggle("Also use mobile data", "Otherwise only on Wi-Fi", anyNetwork) {
            anyNetwork = it
            if (on) turnOn()
        }
    }
    if (on) {
        Explain(status.ifEmpty { "Starts when this phone is charging." })
        OutlinedButton({
            finder.lookNow()
            model.say("It works for some minutes now, and goes on when this phone is charging")
        }) { Text("Start now, without the charger") }
    }
    TextButton({ sure = true }, enabled = !doing.busy) {
        Text("Erase what was found, on all devices", color = MaterialTheme.colorScheme.error)
    }
    if (sure) AlertDialog(
        { sure = false },
        confirmButton = {
            TextButton({
                sure = false
                doing.start({ finder.erase(it) }) {
                    on = false
                    model.say("Erased. Your photos stay as they are")
                }
            }) { Text("Erase", color = MaterialTheme.colorScheme.error) }
        },
        dismissButton = { TextButton({ sure = false }) { Text("Cancel") } },
        title = { Text("Erase photo search?") },
        text = {
            Text(
                "What was found out about your photos is erased from your server and all your devices. Your photos stay " +
                    "as they are. If you turn photo search on again, it starts over."
            )
        },
    )
}

@Composable
private fun BackupPage(model: DriveModel) {
    val context = LocalContext.current
    val backup = model.backup
    var on by remember { mutableStateOf(backup.on) }
    var wifiOnly by remember { mutableStateOf(backup.wifiOnly) }
    var everything by remember { mutableStateOf(backup.everything) }
    var status by remember { mutableStateOf(backup.state) }
    var onlySome by remember { mutableStateOf(PhotoBackup.mayReadOnlySome(context)) }
    var places by remember { mutableStateOf(PhotoBackup.mayReadPlaces(context)) }
    var allowed by remember { mutableStateOf(PhotoBackup.mayRead(context)) }
    LaunchedEffect(on) {
        while (true) {
            status = withContext(Dispatchers.IO) { backup.state }
            allowed = PhotoBackup.mayRead(context)
            onlySome = PhotoBackup.mayReadOnlySome(context)
            places = PhotoBackup.mayReadPlaces(context)
            delay(2000)
        }
    }
    val turnOn = {
        model.session?.let {
            backup.turnOn(it, wifiOnly, everything)
            on = true
            // To hear when it stops, and while it works in the background.
            if (Build.VERSION.SDK_INT >= 33) model.askFor(Manifest.permission.POST_NOTIFICATIONS)
            model.backUpNow()
        }
    }
    val ask = rememberLauncherForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) {
        if (PhotoBackup.mayRead(context)) turnOn()
        else model.say("Choose \"Allow all\". With some photos only, the others would not be safe.")
    }
    Explain(
        "New photos and videos are encrypted on this phone and go into the folder \"Camera\" in your drive. " +
            "What was here before stays out unless you include it."
    )
    Card(Modifier.fillMaxWidth()) {
        Toggle("Back up new photos and videos", null, on) {
            if (!it) {
                backup.turnOff()
                on = false
            } else if (PhotoBackup.mayRead(context)) {
                turnOn()
            } else {
                model.willPick()
                ask.launch(PhotoBackup.permissions)
            }
        }
        HorizontalDivider()
        Toggle("Include older photos and videos", "Everything that is on this phone already", everything) {
            everything = it
            if (on) turnOn()
        }
        HorizontalDivider()
        Toggle("Also use mobile data", "Otherwise only on Wi-Fi", !wifiOnly) {
            wifiOnly = !it
            if (on) turnOn()
        }
    }
    if (allowed) {
        Card(Modifier.fillMaxWidth()) {
            Line("Folders on this phone", "Choose what is backed up", Modifier.clickable { model.page = Page.PhoneFolders })
            if (Build.VERSION.SDK_INT >= 30) {
                HorizontalDivider()
                Line(
                    "Free up space", "Remove photos from this phone that are safe in your drive",
                    Modifier.clickable { model.page = Page.FreeSpace },
                )
            }
        }
    }
    if (on && !allowed) {
        Text(
            if (onlySome) "The app may see only some of your photos, so the others are not backed up. Allow all of them."
            else "Android no longer lets the app see your photos."
        )
        OutlinedButton({
            model.willPick()
            context.startActivity(
                Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", context.packageName, null))
            )
        }) { Text("Open Android's settings") }
    } else if (on) {
        if (status.working) LinearProgressIndicator({ (status.at - 1f) / status.all }, Modifier.fillMaxWidth())
        Text(
            status.text.ifEmpty { "Waiting for new photos." },
            color = if (status.trouble) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurfaceVariant,
        )
        if (!places) {
            Explain("Android leaves out where your photos were taken, so your drive does not have it either.")
            OutlinedButton({
                model.willPick()
                ask.launch(PhotoBackup.permissions)
            }) { Text("Allow places") }
        }
    }
}

@Composable
private fun PhoneFoldersPage(model: DriveModel) {
    val backup = model.backup
    val folders by produceState<List<PhoneFolder>?>(null) {
        value = withContext(Dispatchers.IO) { runCatching { backup.folders() }.getOrDefault(emptyList()) }
    }
    var leftOut by remember { mutableStateOf(backup.leftOut) }
    Explain("New folders are backed up too, until you turn them off here. What is in your drive already stays there.")
    val all = folders ?: return CircularProgressIndicator()
    Rows(all, "There are no photos on this phone.") { folder ->
        Toggle(folder.name.ifEmpty { "Other" }, if (folder.count == 1) "1 item" else "${folder.count} items", folder.id !in leftOut) {
            leftOut = if (it) leftOut - folder.id else leftOut + folder.id
            backup.leftOut = leftOut
        }
    }
}

@Composable
private fun FreeSpacePage(model: DriveModel) {
    val context = LocalContext.current
    DisposableEffect(Unit) { onDispose { if (!turning(context)) model.forgetFreeing() } }
    var places by remember { mutableStateOf(PhotoBackup.mayReadPlaces(context)) }
    val ask = rememberLauncherForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) {
        places = PhotoBackup.mayReadPlaces(context)
    }
    val check = model.freeing
    val remove = rememberLauncherForActivityResult(ActivityResultContracts.StartIntentSenderForResult()) {
        if (it.resultCode == Activity.RESULT_OK) {
            // Android takes no more than this at once.
            val left = check.found?.items.orEmpty().drop(MOST_TO_REMOVE)
            model.say("Moved to this phone's trash. Android deletes them there after 30 days.")
            check.found = if (left.isEmpty()) null else Freeable(left)
        }
    }
    LaunchedEffect(check.sure) {
        val some = check.sure ?: return@LaunchedEffect
        check.sure = null
        if (Build.VERSION.SDK_INT >= 30) {
            model.willPick()
            val request = MediaStore.createTrashRequest(context.contentResolver, some.map { it.uri }, true)
            remove.launch(IntentSenderRequest.Builder(request.intentSender).build())
        }
    }
    Explain(
        "Every photo and video is read again and compared with your drive. Only what is there, byte for byte, " +
            "is offered. Nothing in your drive changes."
    )
    if (!places) {
        Explain("For this, the app has to see where your photos were taken. Otherwise it could not tell that this is missing in your drive.")
        Button({
            model.willPick()
            ask.launch(PhotoBackup.permissions)
        }) { Text("Allow places") }
        return
    }
    val now = check.progress
    val safe = check.found
    if (now == null) Choices(
        listOf(30 to "Keep the last 30 days on this phone", 7 to "Keep the last 7 days", 0 to "Keep nothing"), model.keepDays,
        model::keepDays,
    )
    if (now != null) {
        Explain(if (now.second == 0) "Checking…" else "Checking ${now.first} of ${now.second}")
        LinearProgressIndicator({ if (now.second == 0) 0f else now.first.toFloat() / now.second }, Modifier.fillMaxWidth())
        OutlinedButton(model::stopFreeing) { Text("Stop") }
    } else if (safe == null || safe.items.isEmpty()) {
        if (safe != null) Explain("There is nothing to remove. Photos that are not backed up yet are never offered.")
        check.problem?.let { Text(it, color = MaterialTheme.colorScheme.error) }
        Button({ model.findFreeable() }) { Text("Check") }
    } else {
        Title("${safe.items.size} photos and videos, ${size(safe.bytes.toULong())}")
        Explain(
            "They are safe in your drive. Android asks once more, and keeps them in its own trash for 30 days. " +
                "To have the space at once, empty the trash in your phone's gallery app."
        )
        Button({ model.removeFreeable(MOST_TO_REMOVE) }) { Text("Remove from this phone") }
    }
}

private const val MOST_TO_REMOVE = 1500

@Composable
private fun LockPage(model: DriveModel, activity: Activity) {
    val lock = model.lock
    var on by remember { mutableStateOf(lock.on) }
    var timeout by remember { mutableStateOf(lock.timeout) }
    LaunchedEffect(Unit) {
        while (true) {
            on = lock.on
            delay(300)
        }
    }
    Explain("Asks for your fingerprint, face or screen lock before showing your files.")
    Card(Modifier.fillMaxWidth()) {
        Toggle(
            "Lock the app", if (lock.available || on) null else "First set up a screen lock in Android's settings",
            on, lock.available || on,
        ) { if (it) model.turnLockOn(activity) else model.turnLockOff(activity) }
    }
    if (on) {
        Title("Lock after leaving the app")
        Choices(
            listOf(0L to "At once", 60L to "1 minute", 300L to "5 minutes", 900L to "15 minutes", 1800L to "30 minutes"),
            timeout,
        ) {
            timeout = it
            lock.timeout = it
        }
        Explain("While the app is locked, other apps can't open files from your drive. Photo backup goes on.")
    }
}

@Composable
private fun TwoStepPage(model: DriveModel) {
    val session = model.session ?: return
    val status = asked(model) { getTwoStepStatus(session.server, session.token) }
    val doing = doing(model)
    var setup by remember { mutableStateOf<TwoStepSetup?>(null) }
    var backupCodes by remember { mutableStateOf<List<String>>(emptyList()) }
    var password by remember { mutableStateOf("") }
    var code by remember { mutableStateOf("") }
    val clear = {
        password = ""
        code = ""
        status.again()
    }
    if (backupCodes.isNotEmpty()) {
        Title("Save your backup codes")
        Explain("Each code works once if you lose your authenticator app. They are shown only now.")
        Secret(backupCodes.joinToString("\n"))
        Button({ backupCodes = emptyList() }, Modifier.fillMaxWidth()) { Text("I saved them") }
        return
    }
    Explain("When this is on, signing in also asks for a code from an authenticator app.")
    status.Show { now ->
        val step = setup
        when {
            now.enabled -> {
                Text("Two-step sign-in is on. You have ${now.backupCodesRemaining} backup codes left.")
                Input("Password", password) { password = it }
                Input("Code from the app, or a backup code", code, KeyboardType.Ascii) { code = it }
                OutlinedButton(
                    {
                        doing.start({ disableTwoStep(session.server, session.token, model.email, password, code.trim()) }) {
                            model.say("Two-step sign-in is off")
                            clear()
                        }
                    },
                    enabled = !doing.busy && password.isNotEmpty() && code.isNotBlank(),
                ) { Text("Turn off") }
            }
            step == null -> {
                Input("Password", password) { password = it }
                Button(
                    {
                        doing.start({ startTwoStepSetup(session.server, session.token, model.email, password) }) {
                            setup = it
                            password = ""
                        }
                    },
                    Modifier.fillMaxWidth(), enabled = !doing.busy && password.isNotEmpty(),
                ) { Text("Set up") }
            }
            else -> {
                Title("Add this key to your authenticator app")
                Secret(step.secretBase32)
                OutlinedButton({ model.browse(step.otpauthUri) }) { Text("Open my authenticator app") }
                Explain("If the authenticator app is on another phone, scan this with it:")
                QrCodeView(step.otpauthUri, "QR code for your authenticator app")
                Input("Code the app shows", code, KeyboardType.Number) { code = it }
                Button(
                    {
                        doing.start({ confirmTwoStepSetup(session.server, session.token, code.trim()) }) {
                            backupCodes = it
                            setup = null
                            clear()
                        }
                    },
                    Modifier.fillMaxWidth(), enabled = !doing.busy && code.isNotBlank(),
                ) { Text("Turn on") }
            }
        }
    }
}

@Composable
private fun PasswordPage(model: DriveModel, activity: Activity) {
    val session = model.session ?: return
    val doing = doing(model)
    var old by remember { mutableStateOf("") }
    var new by remember { mutableStateOf("") }
    var again by remember { mutableStateOf("") }
    Explain("Your other devices are signed out and need the new password. Your files and recovery key stay as they are.")
    Input("Current password", old) { old = it }
    Input("New password", new) { new = it }
    Input("New password again", again) { again = it }
    if (again.isNotEmpty() && again != new) Text("The new passwords are not the same.", color = MaterialTheme.colorScheme.error)
    Button(
        {
            doing.start({ changePassword(session.server, session.token, model.email, old, new) }) {
                model.renew(it, activity)
                model.page = null
            }
        },
        Modifier.fillMaxWidth(), enabled = !doing.busy && old.isNotEmpty() && new.isNotEmpty() && new == again,
    ) { Text(if (doing.busy) "Changing…" else "Change password") }
}

@Composable
private fun LostDevicePage(model: DriveModel, activity: Activity) {
    val session = model.session ?: return
    val doing = doing(model)
    var old by remember { mutableStateOf("") }
    var new by remember { mutableStateOf("") }
    var again by remember { mutableStateOf("") }
    Explain(
        "This signs out every other device and gives your drive new keys and a new password. " +
            "The lost device can't open anything you add from now on."
    )
    Explain(
        "Files that are already here keep their old keys until they change. Your recovery key and the links of " +
            "file requests stop working, so make new ones afterwards."
    )
    Input("Current password", old) { old = it }
    Input("New password", new) { new = it }
    Input("New password again", again) { again = it }
    if (again.isNotEmpty() && again != new) Text("The new passwords are not the same.", color = MaterialTheme.colorScheme.error)
    Button(
        {
            doing.start({ replaceVaultKeys(session.server, session.token, model.email, old, new) }) {
                model.renew(it, activity)
                model.page = Page.RecoveryKey
            }
        },
        Modifier.fillMaxWidth(), enabled = !doing.busy && old.isNotEmpty() && new.isNotEmpty() && new == again,
    ) { Text(if (doing.busy) "Making new keys…" else "Lock the lost device out") }
}

@Composable
private fun DeleteAccountPage(model: DriveModel) {
    val session = model.session ?: return
    val doing = doing(model)
    var password by remember { mutableStateOf("") }
    var sure by remember { mutableStateOf(false) }
    Title("This can't be undone")
    Explain(
        "Your account and everything in it are deleted from the server: files, photos, earlier versions, Trash and " +
            "shared links. Shared folders that are yours go too, for everybody in them. Nobody can bring them back."
    )
    if (model.usage?.backupsOn == true) {
        Explain("Encrypted copies in the server's own backups are deleted as those get too old, usually after 30 days.")
    }
    Explain("Save anything you want to keep first. Photos in this phone's own gallery stay.")
    Input("Password", password) { password = it }
    Button(
        { sure = true },
        Modifier.fillMaxWidth(), enabled = !doing.busy && password.isNotEmpty(),
        colors = ButtonDefaults.buttonColors(MaterialTheme.colorScheme.error, MaterialTheme.colorScheme.onError),
    ) { Text(if (doing.busy) "Deleting…" else "Delete my account") }
    if (sure) AlertDialog(
        { sure = false },
        confirmButton = {
            TextButton({
                sure = false
                doing.start({ deleteAccount(session.server, session.token, model.email, password) }) {
                    model.signOut()
                    model.say("Your account was deleted")
                }
            }) { Text("Delete everything", color = MaterialTheme.colorScheme.error) }
        },
        dismissButton = { TextButton({ sure = false }) { Text("Cancel") } },
        title = { Text("Delete everything?") },
        text = { Text("Your account, files and photos are deleted from the server for good.") },
    )
}

@Composable
private fun RecoveryKeyPage(model: DriveModel) {
    val session = model.session ?: return
    val doing = doing(model)
    var password by remember { mutableStateOf("") }
    var key by remember { mutableStateOf("") }
    if (key.isEmpty()) {
        Explain(
            "A recovery key is the only way back into your files if you forget your password. " +
                "A new one replaces the one you had."
        )
        Input("Password", password) { password = it }
        Button(
            {
                doing.start({ createRecoveryKey(session.server, session.token, model.email, password) }) {
                    key = it
                    password = ""
                }
            },
            Modifier.fillMaxWidth(), enabled = !doing.busy && password.isNotEmpty(),
        ) { Text("Make a new recovery key") }
    } else {
        Title("Write this down and keep it safe")
        Explain("It is shown only now. Neither this phone nor the server keeps it.")
        Secret(key)
        Button({ model.page = null }, Modifier.fillMaxWidth()) { Text("I wrote it down") }
    }
}

@Composable
private fun DevicesPage(model: DriveModel) {
    val context = LocalContext.current
    val devices = asked(model) { it.listDevices() }
    val doing = doing(model)
    Button(model::addDevice, Modifier.fillMaxWidth()) { Text("Add a phone") }
    if (hasCamera()) OutlinedButton({ model.page = Page.ScanDevice }, Modifier.fillMaxWidth()) { Text("Add a computer") }
    Explain("Signing a device out makes it ask for your password again. Files already on it stay there.")
    devices.Show { all ->
        Rows(all.sortedByDescending { it.isCurrent }, "No devices were found.") { device ->
            val used = device.lastUsedAt ?: device.createdAt
            Line(
                device.name ?: device.platform ?: if (device.isCurrent) "This phone" else "Another device",
                if (device.isCurrent) "In use now" else "Last used ${moment(context, used)}",
            ) {
                if (!device.isCurrent) {
                    TextButton({
                        doing.start({ it.signOutDevice(device.deviceId) }) {
                            model.say("Device signed out")
                            devices.again()
                        }
                    }) { Text("Sign out") }
                }
            }
        }
    }
}

/** This phone shows a code, which a new phone scans. */
@Composable
private fun AddDevicePage(page: Page.AddDevice) {
    Explain(
        "Install OpsDesk Drive on the new phone and open it. There, choose Scan a code instead, and hold it up to " +
            "this."
    )
    Box(Modifier.fillMaxWidth(), Alignment.Center) {
        page.offer?.let { QrCodeView(it.text, "QR code for signing in a device") } ?: CircularProgressIndicator()
    }
    Explain("The code works once, for five minutes.")
}

/** Whoever is let in here sees everything, so this always asks, says what for, and makes sure who says yes. */
@Composable
private fun LetInPage(model: DriveModel, page: Page.LetIn) {
    page.problem?.let {
        Text(it)
        Button({ model.page = Page.Devices }, Modifier.fillMaxWidth()) { Text("Start again") }
        return
    }
    val shown = page.digits ?: return Box(Modifier.fillMaxWidth(), Alignment.Center) { CircularProgressIndicator() }
    var password by remember { mutableStateOf("") }
    Title("Does the other device show the same digits?")
    Digits(shown)
    Explain(
        "Only say yes if this code is in the OpsDesk Drive app, on a device in front of you. It then sees all of " +
            "your files. Never scan a code from a web page: whoever made that page could then read everything."
    )
    Input("Your password", password, fill = ContentType.Password) { password = it }
    Button(
        { model.letIn(page, password) }, Modifier.fillMaxWidth(), enabled = !page.busy && password.isNotEmpty(),
    ) { Text("Yes, let it in") }
    OutlinedButton({ model.keepOut(page) }, Modifier.fillMaxWidth(), enabled = !page.busy) { Text("No") }
}

/** The admin lets people in from here and sees who is there. The rest is in the Windows app. */
@Composable
private fun PeoplePage(model: DriveModel) {
    val context = LocalContext.current
    val people = asked(model) { it.listPeople() }
    val doing = doing(model)
    var name by remember { mutableStateOf("") }
    var made by remember { mutableStateOf<Pair<String, Invitation>?>(null) }

    made?.let { (who, invitation) ->
        Title("The invitation for $who")
        Explain(
            "Send this link to $who. It explains how to get the app and join. It works once, until " +
                "${day(context, invitation.expiresAt / 1000)}, so send it privately."
        )
        Secret(invitation.link)
        Button({ model.shareText(invitationText(invitation)) }, Modifier.fillMaxWidth()) { Text("Send it") }
        // The same link, for somebody who is in the room. Drawn only while this is shown, and like the rest of
        // the app it stays out of screenshots and the list of recent apps.
        Explain("Or let them scan this with their phone's camera.")
        QrCodeView(invitation.link, "QR code of the invitation link")
        OutlinedButton({ made = null }, Modifier.fillMaxWidth()) { Text("Done") }
        return
    }

    Explain("Each person has a drive of their own. You see how much they store, never what.")
    Title("Invite someone")
    Input("Their name", name, KeyboardType.Text) { name = it }
    Button(
        {
            doing.start({ it.invitePerson(name.trim(), null, null) }) {
                made = name.trim() to it
                name = ""
                people.again()
            }
        },
        Modifier.fillMaxWidth(), enabled = !doing.busy && name.isNotBlank(),
    ) { Text("Make an invitation") }

    Title("People")
    people.Show { all ->
        Rows(all, "Nobody else is here yet.") { person ->
            val who = person.name ?: "Unnamed"
            Line(who, about(context, person)) {
                if (person.joinedAt == null) {
                    TextButton(
                        { doing.start({ it.inviteAgain(person.personId) }) { made = who to it } }, enabled = !doing.busy,
                    ) { Text("Invite again") }
                } else {
                    TextButton({
                        doing.start({
                            it.changePerson(person.personId, who, person.email, person.limitBytes, !person.paused)
                        }) {
                            model.say(if (person.paused) "$who can use their drive again" else "$who is paused. Nothing was deleted.")
                            people.again()
                        }
                    }, enabled = !doing.busy) { Text(if (person.paused) "Let in again" else "Pause") }
                }
            }
        }
    }
    Explain("Space limits, email, statistics and removing people are in the Windows app.")
}

@Composable
private fun about(context: Context, person: PersonSummary): String {
    val expires = person.inviteExpiresAt
    if (person.joinedAt == null) {
        return if (expires != null && expires > System.currentTimeMillis()) "Invited, until ${day(context, expires / 1000)}"
        else "The invitation ran out"
    }
    val used = person.limitBytes?.let { "${size(person.usedBytes)} of ${size(it)}" } ?: size(person.usedBytes)
    return when {
        person.paused -> "Paused, $used"
        else -> person.lastActiveAt?.let { "$used, active ${moment(context, it / 1000)}" } ?: used
    }
}

private fun invitationText(invitation: Invitation) =
    "You are invited to my private cloud drive. Open this link on your phone or PC, it explains everything:\n\n" +
        invitation.link

@Composable
private fun ActivityPage(model: DriveModel) {
    val context = LocalContext.current
    val entries = remember { mutableStateListOf<ActivityEntry>() }
    var next by remember { mutableStateOf<Long?>(null) }
    val doing = doing(model)
    val first = asked(model) { it.listActivity(50u, null) }
    LaunchedEffect(first.value) {
        first.value?.let {
            entries.clear()
            entries += it.entries
            next = it.nextBeforeSeq.takeIf { _ -> it.hasMore }
        }
    }
    first.Show {
        Rows(entries, "Nothing has happened yet.") {
            val what = when (it.kind) {
                "added" -> "Added"
                "changed" -> "Changed"
                "moved" -> "Moved"
                "restored" -> "Restored"
                "deleted" -> "Moved to Trash"
                else -> it.kind.replaceFirstChar(Char::uppercase)
            }
            Line(it.name, "$what, ${moment(context, it.timestamp)}")
        }
        next?.let { before ->
            OutlinedButton(
                {
                    doing.start({ it.listActivity(50u, before) }) {
                        entries += it.entries
                        next = it.nextBeforeSeq.takeIf { _ -> it.hasMore }
                    }
                },
                enabled = !doing.busy,
            ) { Text("Show more") }
        }
    }
}

@Composable
private fun KeepingPage(model: DriveModel) {
    val settings = asked(model) { it.getRetention() }
    val doing = doing(model)
    val days = { list: List<Int> -> list.map { it.toUInt() to if (it == 365) "1 year" else "$it days" } + (null to "Always") }
    val save = { new: RetentionSettings ->
        doing.start({ it.setRetention(new.versionsDays, new.trashDays) }) {
            settings.value = it
            model.say("Saved")
        }
    }
    settings.Show { now ->
        Title("Keep earlier versions of files for")
        Choices(days(listOf(30, 90, 365)), now.versionsDays) { save(RetentionSettings(it, now.trashDays)) }
        Title("Keep files in Trash for")
        Choices(days(listOf(30, 90)), now.trashDays) { save(RetentionSettings(now.versionsDays, it)) }
    }
}

@Composable
private fun VersionsPage(model: DriveModel, node: NodeSummary, inShared: Boolean) {
    val context = LocalContext.current
    val versions = asked(model, inShared) { it.listVersions(node.nodeId) }
    val doing = doing(model, inShared)
    Title(node.name)
    Explain("Going back to an earlier version keeps the current one too.")
    versions.Show { all ->
        Rows(all, "There are no earlier versions.") { version ->
            Line(moment(context, version.createdAt), size(version.sizeBytes)) {
                TextButton({
                    doing.start({ it.restoreVersion(node.nodeId, version.version) }) {
                        model.say("Version restored")
                        versions.again()
                        if (inShared) model.refreshShared() else model.refresh()
                    }
                }) { Text("Restore") }
            }
        }
    }
}

// --- Shared folders ---

private fun roleName(role: FolderRole) = when (role) {
    FolderRole.OWNER -> "Owner"
    FolderRole.EDITOR -> "Can change"
    FolderRole.VIEWER -> "Can look"
}

@Composable
private fun SharedFoldersPage(model: DriveModel) {
    val folders = asked(model) { it.listSharedFolders() }
    val doing = doing(model)
    var naming by remember { mutableStateOf(false) }
    var pasting by remember { mutableStateOf(false) }
    Explain(
        "For files that several people on this server use together. Everybody in a folder sees what is in it, and " +
            "nobody else does, not even the server."
    )
    folders.Show { all ->
        Rows(all.sortedBy { it.name?.lowercase() }, "No shared folders yet. Make one, then invite others to it with a link.") { folder ->
            val about = listOf(
                when (folder.role) {
                    FolderRole.OWNER -> "Yours"
                    FolderRole.EDITOR -> "You can add and change files"
                    FolderRole.VIEWER -> "You can look and download"
                },
                if (folder.members == 1uL) "only you" else "${folder.members} people", size(folder.usedBytes),
            ).joinToString(" · ")
            Line(
                folder.name ?: "A folder that cannot be opened", about,
                Modifier.clickable(folder.name != null) { model.openShared(folder.folderId) },
            )
        }
    }
    Button({ naming = true }, Modifier.fillMaxWidth(), enabled = !doing.busy) { Text("New shared folder") }
    OutlinedButton({ pasting = true }, Modifier.fillMaxWidth()) { Text("I have an invitation") }
    if (naming) NameDialog("New shared folder", "", "Create", { naming = false }) { name ->
        doing.start({ it.createSharedFolder(name, model.email.ifEmpty { "Somebody" }) }) { model.openShared(it) }
    }
    if (pasting) NameDialog("Paste your invitation link", "", "Next", { pasting = false }, "Link", model::openPasted)
}

@Composable
private fun JoinFolderPage(model: DriveModel, code: String) {
    val offered = asked(model) { it.lookAtFolderInvitation(code) }
    val doing = doing(model)
    offered.Show { folder ->
        Title("Join \"${folder.name}\"?")
        Explain(
            if (folder.role == FolderRole.VIEWER) "You can look at everything in it and download it."
            else "You can look at everything in it, and add and change files."
        )
        Explain("Others in the folder will see you as ${model.email}.")
        Button(
            { doing.start({ it.acceptFolderInvitation(code, model.email.ifEmpty { "Somebody" }) }) { model.openShared(it) } },
            Modifier.fillMaxWidth(), enabled = !doing.busy,
        ) { Text("Join") }
        OutlinedButton({ model.page = null }, Modifier.fillMaxWidth(), enabled = !doing.busy) { Text("Not now") }
    }
}

private class InFolder(val problem: String?, val members: List<FolderMember>, val invites: List<OpenFolderInvite>)

/** Its owner lets people in here and takes them out. The others see who is there. */
@Composable
private fun FolderPeoplePage(model: DriveModel) {
    val context = LocalContext.current
    val open = model.shared ?: return
    val id = open.folder.folderId
    val people = asked(model) {
        if (open.isMine) {
            // First, as this makes a new key if somebody left.
            val problem = it.listSharedFolders().find { one -> one.folderId == id }?.problem
            InFolder(problem, it.listFolderMembers(id), it.listFolderInvites(id))
        } else InFolder(null, it.listFolderMembers(id), emptyList())
    }
    val doing = doing(model)
    var role by remember { mutableStateOf(FolderRole.EDITOR) }
    var made by remember { mutableStateOf<FolderInvitation?>(null) }
    var removing by remember { mutableStateOf<FolderMember?>(null) }

    made?.let { invitation ->
        Title("An invitation to ${open.name}")
        Explain(
            "Send this link to somebody on this server. It lets one person in, once, until " +
                "${day(context, invitation.expiresAt / 1000)}. Whoever opens it first gets in, so send it privately."
        )
        Secret(invitation.link)
        Button({ model.shareText(invitation.link) }, Modifier.fillMaxWidth()) { Text("Send it") }
        Explain("Or let them scan this with their phone's camera.")
        QrCodeView(invitation.link, "QR code of the invitation link")
        OutlinedButton({ made = null }, Modifier.fillMaxWidth()) { Text("Done") }
        return
    }

    if (open.isMine) {
        Title("Invite somebody who is on this server")
        Choices(listOf(FolderRole.EDITOR to "Can add and change files", FolderRole.VIEWER to "Can look and download"), role) { role = it }
        Button(
            {
                doing.start({ it.inviteToFolder(id, role) }) {
                    made = it
                    people.again()
                }
            },
            Modifier.fillMaxWidth(), enabled = !doing.busy,
        ) { Text("Make a link") }
    }
    Title("In this folder")
    people.Show { now ->
        now.problem?.let { Explain(it) }
        Rows(now.members, "Nobody") { member ->
            Line((member.name ?: "Somebody") + if (member.isMe) " (you)" else "", member.problem ?: roleName(member.role)) {
                if (open.isMine && !member.isMe && member.memberId.isNotEmpty()) Row {
                    val other = if (member.role == FolderRole.EDITOR) FolderRole.VIEWER else FolderRole.EDITOR
                    TextButton(
                        { doing.start({ it.changeFolderMember(id, member.memberId, other) }) { people.again() } }, enabled = !doing.busy,
                    ) { Text(if (other == FolderRole.VIEWER) "Only look" else "Let change") }
                    TextButton({ removing = member }, enabled = !doing.busy) { Text("Remove") }
                }
            }
        }
        if (now.invites.isNotEmpty()) {
            Title("Links not used yet")
            Rows(now.invites, "") { invite ->
                Line(roleName(invite.role), "Works until ${day(context, invite.expiresAt / 1000)}") {
                    TextButton(
                        { doing.start({ it.takeBackFolderInvite(id, invite.inviteId) }) { people.again() } }, enabled = !doing.busy,
                    ) { Text("Take back") }
                }
            }
        }
    }
    removing?.let { member ->
        val who = member.name ?: "Somebody"
        val hasLinks = !people.value?.invites.isNullOrEmpty()
        var endLinks by remember(member) { mutableStateOf(true) }
        AlertDialog(
            { removing = null },
            confirmButton = {
                TextButton({
                    removing = null
                    doing.start({ it.removeFolderMember(id, member.memberId, hasLinks && endLinks) }) { people.again() }
                }) { Text("Remove") }
            },
            dismissButton = { TextButton({ removing = null }) { Text("Cancel") } },
            title = { Text("Remove $who?") },
            text = {
                Column {
                    Text("$who gets nothing from this folder any more. What they have downloaded before stays with them.")
                    if (hasLinks) Toggle("End the links not used yet", "One of them may be theirs.", endLinks) { endLinks = it }
                }
            },
        )
    }
}
