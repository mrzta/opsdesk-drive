package com.opsdesk.drive

import android.Manifest
import android.app.Activity
import android.app.Application
import android.content.ClipData
import android.content.ContentResolver
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.media.MediaDataSource
import android.net.ConnectivityManager
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.os.SystemClock
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.text.format.DateUtils
import androidx.annotation.RequiresApi
import androidx.compose.foundation.lazy.grid.LazyGridState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.content.FileProvider
import com.opsdesk.drive.ffi.AuthSessionInfo
import com.opsdesk.drive.ffi.DriveClient
import com.opsdesk.drive.ffi.DriveException
import com.opsdesk.drive.ffi.NodeSummary
import com.opsdesk.drive.ffi.PhotoDetails
import com.opsdesk.drive.ffi.PhotoHit
import com.opsdesk.drive.ffi.PhotoSearch
import com.opsdesk.drive.ffi.TransferProgress
import com.opsdesk.drive.ffi.TrashItem
import com.opsdesk.drive.ffi.UnknownCertificate
import com.opsdesk.drive.ffi.UploadResult
import com.opsdesk.drive.ffi.UsageSummary
import com.opsdesk.drive.ffi.NewDeviceLink
import com.opsdesk.drive.ffi.beginTwoStepSignIn
import com.opsdesk.drive.ffi.checkServerAuthStatus
import com.opsdesk.drive.ffi.checkStartingPassword
import com.opsdesk.drive.ffi.completeTwoStepSignIn
import com.opsdesk.drive.ffi.createRecoveryKey
import com.opsdesk.drive.ffi.findUnknownCertificate
import com.opsdesk.drive.ffi.looksLikeStartingPassword
import com.opsdesk.drive.ffi.photoModel
import com.opsdesk.drive.ffi.recoverAccountWithNotice
import com.opsdesk.drive.ffi.isFolderInvitation
import com.opsdesk.drive.ffi.readDeviceLink
import com.opsdesk.drive.ffi.shownAddress
import com.opsdesk.drive.ffi.setUpAccount
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.net.InetAddress
import java.text.SimpleDateFormat
import java.time.LocalDate
import java.time.LocalDateTime
import java.time.ZoneOffset
import java.util.Date
import java.util.Locale
import java.util.UUID
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.sync.withPermit
import kotlinx.coroutines.withContext

enum class Tab(val title: String) { Files("Files"), Photos("Photos"), Starred("Starred"), Trash("Trash"), Account("Account") }

enum class Sort(val title: String, by: Comparator<NodeSummary>) {
    Name("Name", compareBy(String.CASE_INSENSITIVE_ORDER) { it.name }),
    Newest("Last changed", compareByDescending { it.updatedAt }),
    Largest("Size", compareByDescending { it.sizeBytes });

    /** Folders first. */
    val order: Comparator<NodeSummary> = compareByDescending<NodeSummary> { it.isDir }.then(by)
}

enum class SignInWay { SignIn, Recover }

/** Where the app is before the drive is on screen. */
sealed interface Gate {
    data object Opening : Gate
    data object SignIn : Gate
    data object Locked : Gate
    data class Code(val server: String, val email: String, val password: String, val challenge: String) : Gate {
        override fun toString() = "Code"
    }
    /**
     * The first sign-in, after the starting password of a new server or of an invitation. Whoever is [invited]
     * chooses the username here too, and [email] is only a suggestion.
     */
    data class OwnPassword(
        val server: String, val email: String, val startingPassword: String, val invited: Boolean = false,
    ) : Gate {
        override fun toString() = "OwnPassword"
    }
    /** This phone looks for the code of a device that is signed in. */
    data object Scanning : Gate
    /** That one has to say yes. Both show [digits]. */
    data class Linking(val digits: String) : Gate
    /** It did. Nothing is kept until the person here has seen whose drive it is. */
    data class LinkedTo(val username: String, val server: String) : Gate
    data class RecoveryKey(val key: String) : Gate {
        override fun toString() = "RecoveryKey"
    }
    data object Open : Gate
}

/** An upload, a download or a copy inside the drive. The progress is null until the size is known. */
class Transfer(val name: String, val doing: String) {
    var progress by mutableStateOf<Float?>(null)
    val percent: Int? get() = progress?.let { (it * 100).toInt() }
    @Volatile var cancelled = false
}

/** A file received from another app, already copied, as the permission to read it does not last. */
class Received(val name: String, val mime: String, val copy: File)

/** A text that is shown. The contents are only ever in memory. */
class TextPreview(val node: NodeSummary) {
    var bytes by mutableStateOf<ByteArray?>(null)
    var problem by mutableStateOf<String?>(null)
}

/** Something to tell. [undo] takes it back. */
class Said(val text: String, val undo: (() -> Unit)? = null)

/** Pictures and videos to swipe through. */
class Gallery(nodes: List<NodeSummary>, val start: Int, val inShared: Boolean = false) {
    private val all = nodes
    private val gone = HashSet<String>()

    /** Without those that are moved to the trash meanwhile. */
    var nodes by mutableStateOf(nodes)
        private set

    /** False if it has gone already, such as after a second tap. */
    fun take(id: String) = gone.add(id).also { show() }

    /** The place that it has again after it was brought back, or could not be deleted. */
    fun back(id: String): Int {
        gone -= id
        show()
        return nodes.indexOfFirst { it.nodeId == id }
    }

    private fun show() {
        nodes = all.filter { it.nodeId !in gone }
    }
}

/** What the Photos tab shows. */
enum class PhotoView(val title: String) { All("All"), Videos("Videos"), Starred("Starred"), Albums("Albums") }

/** Which album is open. An own one may have the same name as one that the app found by itself. */
data class OpenAlbum(val name: String, val own: Boolean)

/** The list of devices is on screen by then. */
private const val MAYBE_IN = "The device may be signed in already. If you do not want it, sign it out here."

private val PLACE = Regex("[A-Za-z0-9.-]{1,253}(:[0-9]{1,5})?")

/** Whether two addresses are the same, such as `drive.example.com` and `Drive.example.com:443`. */
internal fun samePlace(one: String, other: String) =
    one.removeSuffix(":443").equals(other.removeSuffix(":443"), ignoreCase = true)
private val NAME = Regex("[a-z0-9._-]{1,40}")
private val CODE = Regex("([A-Z2-9]{4}-){3}[A-Z2-9]{4}")

/** All of the app apart from what is drawn. There is one, and only the main thread touches it. */
class DriveModel(private val app: Application) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val store = SessionStore(app)
    private val settings = app.getSharedPreferences("look", Context.MODE_PRIVATE)
    private val offline = OfflineFiles(app)
    val lock = AppLock(app)
    val backup = PhotoBackup(app)
    val finder = PhotoFinder(app)
    val previews = Thumbnails(app)
    var session: Session? = null
        private set
    private var client: DriveClient? = null

    var gate by mutableStateOf<Gate>(Gate.Opening)
        private set
    var busy by mutableStateOf(false)
        private set
    var signInError by mutableStateOf<String?>(null)
    var certificate by mutableStateOf<UnknownCertificate?>(null)
    var server by mutableStateOf(store.server.ifEmpty { BuildConfig.DEFAULT_SERVER })
    var email by mutableStateOf(store.email)
    /** The starting password from the link of an invitation. */
    var invitation by mutableStateOf<String?>(null)
        private set

    var nodes by mutableStateOf<List<NodeSummary>>(emptyList())
        private set
    var starred by mutableStateOf<Set<String>>(emptySet())
        private set
    /** All photos and videos by day. */
    var days by mutableStateOf<List<Day>>(emptyList())
        private set
    /** Null until it was read, which is when the trash is first looked at. */
    var trash by mutableStateOf<List<TrashItem>?>(null)
        private set
    var usage by mutableStateOf<UsageSummary?>(null)
        private set
    /** What GitHub has. Stays empty in the app from Google Play. */
    private var newest by mutableStateOf<Updates.Newest?>(null)
    /** A newer version of this app. */
    val update get() = newest?.app
    /** Whether it is installed without anybody doing something. */
    val updatesItself get() = Updates.byItself(app)
    /** A newer version than the server runs. */
    val serverUpdate get() = newest?.version?.takeIf { new -> usage?.serverVersion?.let { Updates.isOlder(it, new) } == true }
    var updateStatus by mutableStateOf<String?>(null)
        private set
    private var updating = false
    private var lookedAt: Long? = null
    var loaded by mutableStateOf(false)
        private set
    var refreshing by mutableStateOf(false)
        private set
    var loadError by mutableStateOf<String?>(null)
        private set
    /** The server went back to something older. Nothing is shown or changed until the person decides. */
    var olderCopy by mutableStateOf(false)
        private set
    val transfers = mutableStateListOf<Transfer>()

    var kept by mutableStateOf<List<Kept>>(emptyList())
        private set
    /** Saved from other apps and not in the drive yet. */
    var waiting by mutableStateOf<List<WaitingDocument>>(emptyList())
        private set
    var received by mutableStateOf<List<Received>>(emptyList())
        private set
    var preview by mutableStateOf<TextPreview?>(null)
        private set
    var gallery by mutableStateOf<Gallery?>(null)
        private set
    /** The photo that was on screen when the gallery closed, for the timeline to go to. */
    var lastSeen: String? = null

    var photoView by mutableStateOf(PhotoView.All)
    var album by mutableStateOf<OpenAlbum?>(null)
    var albums by mutableStateOf<List<Album>>(emptyList())
        private set
    /** Without a connection, [days] are those that were listed last. */
    var offlineDays by mutableStateOf(false)
        private set
    /** In Photos, after "Select" and before the first photo is chosen: a tap chooses. */
    var selecting by mutableStateOf(false)
    /** What is typed to search. Only in memory, as Android would write what a screen saves to disk. */
    var searching by mutableStateOf(false)
    var query by mutableStateOf("")
    /** Where a video was, for when the phone is turned: its file, the place in it and whether it played. */
    var watched: Triple<String, Int, Boolean>? = null
    /** Whole pictures of the gallery that is open, so that going back does not fetch them again. */
    val whole = object : android.util.LruCache<String, android.graphics.Bitmap>(96 * 1024 * 1024) {
        override fun sizeOf(key: String, value: android.graphics.Bitmap) = value.allocationByteCount
    }
    private val keptPhotos = KeptPhotos(app)
    /** How large the photos are in the timeline, from 0 for the largest. */
    var tiles by mutableStateOf(settings.getInt("tiles", 1))
        private set
    var muteVideos by mutableStateOf(settings.getBoolean("mute", false))
        private set

    fun muteVideos(mute: Boolean) {
        muteVideos = mute
        settings.edit().putBoolean("mute", mute).apply()
    }

    var loopVideos by mutableStateOf(false)
    /** Where each of the photo lists is scrolled to. */
    val places = HashMap<String, LazyGridState>()

    private var shownTab by mutableStateOf(Tab.Files)
    var tab: Tab
        get() = shownTab
        set(value) {
            shownTab = value
            if (value == Tab.Trash) loadTrash()
        }
    var page by mutableStateOf<Page?>(null)
    var sort by mutableStateOf(Sort.entries.getOrElse(settings.getInt("sort", 0)) { Sort.Name })
        private set
    var grid by mutableStateOf(settings.getBoolean("grid", false))
        private set

    /** Folder IDs from the top down, never names, as this is written to disk. */
    var folders by mutableStateOf(settings.getString("folders", "").orEmpty().split(',').filter { it.isNotEmpty() })
        private set

    fun sortBy(to: Sort) {
        sort = to
        settings.edit().putInt("sort", to.ordinal).apply()
    }

    fun showGrid(on: Boolean) {
        grid = on
        settings.edit().putBoolean("grid", on).apply()
    }

    private val said = Channel<Said>(Channel.BUFFERED)
    val messages = said.receiveAsFlow()
    private val toOpen = Channel<Intent>(Channel.BUFFERED)
    val intents = toOpen.receiveAsFlow()

    init {
        scope.launch {
            io {
                backup.goOn()
                finder.goOn()
                Updates.goOn(app)
            }
        }
        scope.launch {
            val found = io {
                store.load()?.let {
                    backup.belongsTo(it, store.email)
                    it to it.connect(app)
                }
            }.getOrNull()
            when {
                lock.on -> gate = Gate.Locked
                found == null -> gate = Gate.SignIn
                else -> {
                    enter(found.first, found.second)
                    allowLocalNetwork(found.first.server)
                }
            }
        }
    }

    // --- The app lock ---

    var unlockProblem by mutableStateOf<String?>(null)
        private set
    private var unlocking = false
    private var left: Long? = null

    private var pickingSince = -5000L
    private var picking = false

    /** Call before showing another app to come back from, such as the file picker. */
    fun willPick() {
        pickingSince = SystemClock.elapsedRealtime()
    }

    fun hidden() {
        if (left != null) return
        val now = SystemClock.elapsedRealtime()
        left = now
        // Later than this, the person left for another reason.
        picking = now - pickingSince < 5000
        pickingSince = -5000
    }

    fun shown() {
        val away = left?.let { (SystemClock.elapsedRealtime() - it) / 1000 }
        left = null
        val allowed = if (picking) maxOf(lock.timeout, 120) else lock.timeout
        if (away != null && away >= allowed && lock.on && gate == Gate.Open && !unlocking) lockNow()
    }

    private fun lockNow() {
        forgetDrive()
        gate = Gate.Locked
        // Plain copies for other apps, but not one that is being written.
        if (transfers.isEmpty()) scope.launch { io { File(app.cacheDir, "open").deleteRecursively() } }
    }

    fun unlock(activity: Activity) = withPrompt {
        val opened = lock.open(activity)
        val drive = ask { opened.connect(app) }
        enter(opened, drive)
        allowLocalNetwork(opened.server)
    }

    fun turnLockOn(activity: Activity) = withPrompt {
        lock.turnOn(activity, session ?: return@withPrompt)
        store.forget()
        say("App lock is on")
    }

    fun turnLockOff(activity: Activity) = withPrompt {
        val opened = lock.open(activity)
        ask { store.save(opened) }
        lock.forget()
        say("App lock is off")
    }

    private fun withPrompt(work: suspend () -> Unit) {
        if (unlocking) return
        unlocking = true
        unlockProblem = null
        scope.launch {
            try {
                work()
                // A screen lock with a screen of its own has hidden the app. After a no, somebody may really have left.
                left = null
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                val why = if (e is AppLock.NotUnlocked) "Not unlocked. Try again."
                else "Couldn't use the lock. If the screen lock changed, sign out and sign in again."
                if (gate == Gate.Locked) unlockProblem = why else say(why)
            } finally {
                unlocking = false
            }
        }
    }

    // --- Signing in ---

    fun openLink(link: Uri) = when (link.host) {
        "shared" -> openFolderInvitation(link)
        else -> openInvitation(link)
    }

    private fun openFolderInvitation(link: Uri) {
        val place = link.getQueryParameter("server").orEmpty()
        val code = link.fragment.orEmpty()
        if (link.scheme != "opsdeskdrive" || !PLACE.matches(place) || !isFolderInvitation(code)) {
            return say("This invitation is not complete. Open the whole link again.")
        }
        scope.launch {
            // Behind the app lock, it waits until somebody has opened that.
            while (gate == Gate.Opening || gate == Gate.Locked) delay(100)
            when {
                gate != Gate.Open -> say("Sign in on this phone first. Then open the invitation again.")
                !isHere(place) -> say("This invitation is for another server than the one this phone uses.")
                else -> {
                    // What was open is not behind it, neither a photo nor another shared folder.
                    closePreview()
                    shared = null
                    page = Page.JoinFolder(code)
                }
            }
        }
    }

    /** An invitation to a shared folder that somebody pasted, in either form. */
    fun openPasted(text: String) {
        val link = Uri.parse(text.trim())
        val place = link.authority
        when {
            place == null || !isFolderInvitation(text) -> say("This is not a whole invitation link. Copy it again.")
            link.scheme == "opsdeskdrive" -> openLink(link)
            !isHere(place) -> say("This invitation is for another server than the one this phone uses.")
            else -> page = Page.JoinFolder(link.fragment.orEmpty())
        }
    }

    /** Whether this phone is signed in at that server. */
    private fun isHere(place: String) = samePlace(Uri.parse(session?.server.orEmpty()).authority.orEmpty(), place)

    /** The code of a device that is signed in, while this phone is not. */
    var linkCode by mutableStateOf<String?>(null)
        private set

    private var decision: CompletableDeferred<Boolean>? = null

    /**
     * What the scanner in this app read. Says what is wrong with it, or nothing. Codes come from nowhere else: a
     * link could be sent by anybody, and a page that opens one would get to know what is in the code.
     */
    fun scanned(text: String): String? {
        val found = runCatching { readDeviceLink(text) }.getOrNull()
            ?: return "This is another kind of code. Scan the one that OpsDesk Drive shows on the other device."
        when {
            gate == Gate.Scanning && found.isOffer -> {
                server = found.server
                linkCode = found.code
                gate = Gate.SignIn
                signInWithCode()
            }
            gate == Gate.Scanning ->
                return "That device is not signed in either. Use one that is: open Devices there and add this phone."
            gate != Gate.Open -> {}
            found.isOffer -> return "This code is for a new device, and this phone is signed in already."
            !isHere(found.server) -> return "This code is for another server than the one this phone uses."
            else -> lookAt(Page.LetIn(found.code))
        }
        return null
    }

    fun scan() {
        signInError = null
        gate = Gate.Scanning
    }

    /** Without a password: the device that showed the code says yes. */
    fun signInWithCode() {
        val code = linkCode ?: return
        val address = address()
        attempt(::plainLink) {
            if (!canAsk(address)) {
                // It only waits for the person to compare a certificate.
                if (certificate == null) linkCode = null
                return@attempt
            }
            linkCode = null
            val asked = ask { NewDeviceLink.ask(address, code) }
            var kept = false
            try {
                gate = Gate.Linking(asked.digits())
                val linked = answerTo(asked.goodForSeconds(), { gate is Gate.Linking }, asked::collect) ?: return@attempt
                val answer = CompletableDeferred<Boolean>()
                decision = answer
                gate = Gate.LinkedTo(linked.username, shownAddress(address).removePrefix("https://"))
                if (!answer.await()) return@attempt
                start(address, linked.username, linked.session)
                kept = true
            } catch (_: DriveException.NotFound) {
                // The last part is for when the yes came, and the connection was gone just then.
                signInError = "The other device said no, or it took too long. Start again with a new code. If you did " +
                    "say yes, look under Devices there and sign out the extra one."
                gate = Gate.SignIn
            } catch (e: Exception) {
                gate = Gate.SignIn
                throw e
            } finally {
                withContext(NonCancellable) { io { if (!kept) asked.turnDown() } }
                asked.close()
            }
        }
    }

    /**
     * Asks every two seconds, until there is an answer or nobody is [waiting] for it. Each code works only once, so
     * a connection that is gone for a moment does not end it.
     */
    private suspend fun <T : Any> answerTo(goodForSeconds: UInt, waiting: () -> Boolean, question: () -> T?): T? {
        val end = SystemClock.elapsedRealtime() + goodForSeconds.toLong() * 1000
        while (waiting()) {
            delay(2000)
            try {
                ask(question)?.let { found -> return found.takeIf { waiting() } }
            } catch (e: DriveException) {
                if (!mayPass(e) || SystemClock.elapsedRealtime() > end) throw e
            }
        }
        return null
    }

    /** Whether this phone signs in to the account that the other device let it into. The first answer counts. */
    fun decide(yes: Boolean) {
        if (decision?.complete(yes) == true && !yes) gate = Gate.SignIn
    }

    /** Shows a code for a new phone, and asks about that one once it has scanned the code. */
    fun addDevice() {
        val drive = client ?: return
        val adding = Page.AddDevice()
        page = adding
        scope.launch {
            try {
                val offer = ask { drive.offerDeviceLink() }
                adding.offer = offer
                answerTo(offer.goodForSeconds, { page === adding }) { drive.deviceLinkDigits(offer.code) }
                    ?.let { page = Page.LetIn(offer.code, it) }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                if (page === adding) backToDevices(adding, plainLink(e))
            }
        }
    }

    private fun lookAt(asking: Page.LetIn) {
        page = asking
        scope.launch {
            withDrive { it.deviceLinkDigits(asking.code) }
                .onSuccess { asking.digits = it }.onFailure { asking.problem = plainLink(it) }
        }
    }

    /** Not done by the page itself, as Android makes a new one when the phone is turned. */
    fun letIn(asking: Page.LetIn, password: String) {
        val digits = asking.digits ?: return
        if (asking.busy) return
        asking.busy = true
        scope.launch {
            withDrive { it.approveDeviceLink(asking.code, digits, email, password) }
                .onSuccess { backToDevices(asking, "The new device is signed in") }
                .onFailure {
                    when {
                        endsLink(it) && asking.maybeIn -> backToDevices(asking, MAYBE_IN)
                        endsLink(it) -> asking.problem = plainLink(it)
                        else -> {
                            if (mayPass(it)) asking.maybeIn = true
                            say(plain(it))
                        }
                    }
                }
            asking.busy = false
        }
    }

    fun keepOut(asking: Page.LetIn) {
        if (asking.busy) return
        asking.busy = true
        scope.launch {
            val problem = withDrive { it.refuseDeviceLink(asking.code) }.exceptionOrNull()
            // Without a yes, the code just runs out. But another phone of this account may have said it.
            val maybeIn = problem is DriveException.NotFound || problem != null && asking.maybeIn
            backToDevices(asking, MAYBE_IN.takeIf { maybeIn })
        }
    }

    /** Not to the tabs, as a message goes away together with the last page. */
    private fun backToDevices(from: Page, message: String?) {
        if (page === from) page = Page.Devices
        message?.let(::say)
    }

    /** From the link of an invitation straight to the choice of a password. */
    fun openInvitation(link: Uri) {
        val place = link.getQueryParameter("server").orEmpty()
        val name = link.getQueryParameter("name").orEmpty().takeIf(NAME::matches).orEmpty()
        val code = link.fragment.orEmpty()
        if (link.scheme != "opsdeskdrive" || link.host != "join" || !PLACE.matches(place) || !CODE.matches(code)) {
            return say("This invitation is not complete. Open the whole link again.")
        }
        scope.launch {
            // The app may just have started, and not know yet whether somebody is signed in.
            while (gate == Gate.Opening) delay(50)
            if (gate != Gate.SignIn && gate !is Gate.OwnPassword) {
                say("You are signed in already. Sign out first, then open the invitation again.")
                return@launch
            }
            signInError = null
            linkCode = null
            server = place
            email = name
            invitation = code
            gate = Gate.SignIn
            join()
        }
    }

    /** Before a password is chosen, the server only hears the starting password. */
    fun join() {
        val code = invitation ?: return
        val address = address()
        attempt {
            if (canAsk(address)) askForOwnPassword(address, email.trim(), code, invited = true)
        }
    }

    private suspend fun askForOwnPassword(address: String, email: String, code: String, invited: Boolean) {
        try {
            ask { checkStartingPassword(address, code) }
        } catch (_: DriveException.Unauthorized) {
            signInError = "This invitation was used already, or it ran out. Ask the person who invited you for a new one."
            return
        }
        gate = Gate.OwnPassword(address, email, code, invited)
    }

    private fun address() = server.trim().let { if (it.isEmpty() || "://" in it) it else "https://$it" }

    /** Whether the server may be asked anything. If not, the screen says why. */
    private suspend fun canAsk(address: String): Boolean {
        if (!allowLocalNetwork(address)) {
            signInError = "Android keeps this app away from your own network. In Android's settings, allow " +
                "\"Nearby devices\" for OpsDesk Drive. Then try again."
            return false
        }
        certificate = findUnknownCertificateOf(address)
        return certificate == null
    }

    fun signIn(way: SignInWay, password: String, recoveryKey: String) {
        linkCode = null
        val email = email.trim()
        val address = address()
        attempt {
            if (!canAsk(address)) return@attempt
            when (way) {
                SignInWay.SignIn -> {
                    val status = ask { checkServerAuthStatus(address) }
                    if (!status.hasUsers) {
                        if (!status.needsAdminLogin) {
                            signInError = "This server has no account yet and runs an older version. Run its " +
                                "setup line again, and sign in with the admin login that it shows."
                            return@attempt
                        }
                        ask { checkStartingPassword(address, password) }
                        gate = Gate.OwnPassword(address, email, password, invited = email.isEmpty())
                        return@attempt
                    }
                    // Somebody who was invited joins in the same way as the admin did. With a username it is somebody's
                    // own password, which the server must not learn.
                    if (email.isEmpty() && looksLikeStartingPassword(password)) {
                        askForOwnPassword(address, email, password, invited = true)
                        return@attempt
                    }
                    val step = try {
                        ask { beginTwoStepSignIn(address, email, password) }
                    } catch (e: DriveException.Unauthorized) {
                        if (!looksLikeStartingPassword(password)) throw e
                        signInError = "${plainSignIn(e)} If this is a starting password, leave the username empty."
                        return@attempt
                    }
                    val ready = step.session
                    if (ready != null) start(address, email, ready)
                    else gate = Gate.Code(address, email, password, step.challengeToken.orEmpty())
                }
                SignInWay.Recover -> {
                    val outcome = ask { recoverAccountWithNotice(address, email, recoveryKey.trim(), password) }
                    start(address, email, outcome.session)
                    say(outcome.notice)
                }
            }
        }
    }

    fun enterCode(code: String) {
        val step = gate as? Gate.Code ?: return
        attempt {
            val made = try {
                ask { completeTwoStepSignIn(step.server, step.email, step.password, step.challenge, code.trim()) }
            } catch (e: DriveException.Unauthorized) {
                signInError = "That code is not right, or it took too long. Try again, or go back and sign in again."
                return@attempt
            }
            start(step.server, step.email, made)
        }
    }

    /** From here on only this password opens the files, and the starting password is worth nothing. */
    fun chooseOwnPassword(username: String, password: String) {
        val step = gate as? Gate.OwnPassword ?: return
        attempt {
            val made = ask { setUpAccount(step.server, username, step.startingPassword, password) }
            invitation = null
            email = username
            val key = io { createRecoveryKey(step.server, made.sessionToken, username, password) }
            start(step.server, username, made)
            key.onSuccess { gate = Gate.RecoveryKey(it) }
                .onFailure { say("You are signed in, but have no recovery key yet. ${plain(it)}") }
        }
    }

    fun leaveCode() {
        signInError = null
        gate = Gate.SignIn
        // For a tap on the screen before, while that fades out.
        decision?.complete(false)
    }

    fun trustCertificate() {
        certificate?.let { server = it.trustedAddress }
        certificate = null
    }

    fun doNotTrust() {
        certificate = null
        linkCode = null
    }

    fun recoveryKeyKept() {
        gate = Gate.Open
    }

    private val permissions = Channel<Array<String>>(Channel.BUFFERED)
    val permissionRequests = permissions.receiveAsFlow()
    private var networkAnswer: CompletableDeferred<Unit>? = null

    fun askFor(vararg wanted: String) {
        permissions.trySend(arrayOf(*wanted))
    }

    fun permissionsAnswered() {
        networkAnswer?.complete(Unit)
    }

    /** From Android 17 on, reaching a server in the same network needs the person's permission. */
    private suspend fun allowLocalNetwork(address: String): Boolean {
        if (Build.VERSION.SDK_INT < 37 || mayUseLocalNetwork() || !isLocal(address)) return true
        val answer = CompletableDeferred<Unit>().also { networkAnswer = it }
        askFor(Manifest.permission.ACCESS_LOCAL_NETWORK)
        answer.await()
        if (mayUseLocalNetwork()) refresh()
        return mayUseLocalNetwork()
    }

    private fun mayUseLocalNetwork() = Build.VERSION.SDK_INT < 37 ||
        app.checkSelfPermission(Manifest.permission.ACCESS_LOCAL_NETWORK) == PackageManager.PERMISSION_GRANTED

    private suspend fun isLocal(address: String): Boolean {
        val host = Uri.parse(address).host?.removeSurrounding("[", "]") ?: return false
        // Even looking up such a name needs the permission.
        if (host.endsWith(".local")) return true
        return io { InetAddress.getAllByName(host).any(::isLocal) }.getOrDefault(false)
    }

    private fun isLocal(found: InetAddress): Boolean {
        val raw = found.address.map { it.toInt() and 0xff }
        val uniqueLocal = raw.size == 16 && raw[0] and 0xfe == 0xfc
        val carrierShared = raw.size == 4 && raw[0] == 100 && raw[1] and 0xc0 == 64
        return found.isSiteLocalAddress || found.isLinkLocalAddress || uniqueLocal || carrierShared
    }

    private suspend fun findUnknownCertificateOf(address: String) = io { findUnknownCertificate(address) }.getOrNull()

    private fun attempt(words: (Throwable) -> String = ::plainSignIn, work: suspend () -> Unit) {
        if (busy) return
        busy = true
        signInError = null
        scope.launch {
            try {
                work()
            } catch (e: CancellationException) {
                throw e
            } catch (e: Throwable) {
                signInError = words(e)
            } finally {
                busy = false
            }
        }
    }

    private suspend fun start(server: String, email: String, made: AuthSessionInfo) {
        val new = Session(server, made.sessionToken, made.kekB64)
        val drive = ask { new.connect(app) }
        io {
            store.save(new)
            store.remember(server, email)
            backup.resume(new, email)
            finder.resume(new, email)
        }.onFailure { say("Signed in, but this device couldn't remember it for next time.") }
        this.server = server
        // It may have come from another device.
        this.email = email
        scope.launch { io { drive.registerDevice(Build.MODEL, "Android") } }
        enter(new, drive)
    }

    private fun enter(new: Session, drive: DriveClient) {
        session = new
        client = drive
        gate = Gate.Open
        val account = account()
        scope.launch {
            // What was here last time, until the list is there.
            val before = io { arranged(keptPhotos.load(account)) }.getOrNull() ?: return@launch
            if (client === drive && !loaded && before.first.isNotEmpty()) {
                days = before.first
                albums = before.second
                offlineDays = true
            }
        }
        refresh()
        backUpNow()
    }

    private fun account() = "${session?.server}|${email.lowercase()}"

    private fun arranged(nodes: List<NodeSummary>) = daysOf(nodes.filter(::inPhotos)).let { it to albumsOf(it) }

    /** What the photo backup does right now, if the app itself does it. */
    private var backingUp: BackupState? = null
    private var backUpJob: Job? = null

    /**
     * While somebody has the app open, and on from there: Android ends the regular backup after some minutes,
     * which is too short for the first one.
     */
    fun backUpNow() {
        if (!backup.on) return
        if (backUpJob?.isActive == true) {
            // Such as one of before the app was locked, which ends after its photo.
            backUpAgain = true
            return
        }
        backUpAgain = false
        backUpJob = scope.launch {
            if (io { backup.left() }.getOrDefault(0) == 0) return@launch
            val drive = client
            io {
                backup.run({ client == null || client !== drive }, takesOver = true) { state ->
                    scope.launch {
                        backingUp = state
                        tellBackground()
                    }
                }
            }
            backingUp = null
            tellBackground()
            refresh()
            // Such as older photos, which somebody has asked for meanwhile.
            if (backUpAgain && client != null) scope.launch {
                backUpJob?.join()
                backUpNow()
            }
        }
    }

    private var backUpAgain = false

    /** Looking for photos that can leave the phone. It goes on when the phone is turned. */
    class Freeing {
        var progress by mutableStateOf<Pair<Int, Int>?>(null)
        var found by mutableStateOf<Freeable?>(null)
        /** Looked at just now, and to be removed. */
        var sure by mutableStateOf<List<FreeItem>?>(null)
        var problem by mutableStateOf<String?>(null)
        @Volatile var stopped = false
    }

    var freeing by mutableStateOf(Freeing())
        private set
    /** How many days stay on the phone. What was found belongs to this choice. */
    var keepDays by mutableStateOf(30)
        private set

    fun keepDays(days: Int) {
        keepDays = days
        forgetFreeing()
    }

    /** What was found is only true for a moment: photos can leave the drive, or change on the phone. */
    fun forgetFreeing() {
        stopFreeing()
        freeing = Freeing()
    }

    /** Looks once more. Then the page that is on screen by that time asks Android for what is [Freeing.sure]. */
    fun removeFreeable(most: Int) {
        val drive = client ?: return
        val check = freeing
        val found = check.found ?: return
        check.progress = 0 to 0
        scope.launch {
            io { backup.stillSafe(drive, found.items) }.onSuccess {
                check.found = Freeable(it)
                if (it.isNotEmpty() && !check.stopped) check.sure = it.take(most)
            }.onFailure { check.problem = plain(it) }
            check.progress = null
        }
    }

    fun findFreeable() {
        val drive = client ?: return
        val days = keepDays
        val check = Freeing().also { it.progress = 0 to 0 }
        freeing = check
        scope.launch {
            io {
                backup.freeable(drive, days) { at, all ->
                    check.progress = at to all
                    !check.stopped && client === drive
                }
            }.onSuccess { if (!check.stopped) check.found = it }.onFailure { check.problem = plain(it) }
            check.progress = null
        }
    }

    fun stopFreeing() {
        freeing.stopped = true
    }

    private var refreshedAt = 0L

    /** When somebody comes back to the app. */
    fun refreshIfOld() {
        if (client != null) {
            if (SystemClock.elapsedRealtime() - refreshedAt > 60_000) refresh()
            backUpNow()
        }
        scope.launch {
            io {
                // Plain copies for other apps, which have had their time.
                val old = System.currentTimeMillis() - 60 * 60_000
                // The date of a folder does not change while the file in it grows.
                if (transfers.isEmpty()) File(app.cacheDir, "open").listFiles()
                    ?.filter { folder -> folder.walk().maxOf { it.lastModified() } < old }?.forEach { it.deleteRecursively() }
            }
        }
    }

    fun signOut() = leave {
        email = ""
        backup.turnOff()
        finder.turnOffAndTidy()
        finder.forgetHere()
        DocumentsJob.forget(app)
        scope.launch {
            io {
                DriveDocuments.signedOut()
                // Last, for whatever the others do not know about.
                store.clearAll(alsoIn = app.noBackupFilesDir)
            }
        }
    }

    private fun leave(stopWork: () -> Unit) {
        val leaving = client
        transfers.forEach { it.cancelled = true }
        forgetDrive()
        go(emptyList())
        kept = emptyList()
        waiting = emptyList()
        received = emptyList()
        gate = Gate.SignIn
        lock.forget()
        stopWork()
        scope.launch {
            io {
                store.clear()
                offline.clear()
                previews.clear()
                keptPhotos.clear()
                File(app.cacheDir, "open").deleteRecursively()
                settings.edit().remove("dates-looked").apply()
            }
            io { leaving?.signOut() }
        }
    }

    /** Everything that came out of the vault leaves the memory. */
    private fun forgetDrive() {
        client = null
        session = null
        nodes = emptyList()
        starred = emptySet()
        days = emptyList()
        albums = emptyList()
        offlineDays = false
        searching = false
        query = ""
        whole.evictAll()
        watched = null
        forgetFreeing()
        album = null
        photoView = PhotoView.All
        places.clear()
        lastSeen = null
        trash = null
        usage = null
        loaded = false
        olderCopy = false
        preview = null
        gallery = null
        shared = null
        previews.forget()
        closeSearch()
        page = null
        tab = Tab.Files
    }

    /** After changing the password, which changes what opens the vault, and perhaps the session too. */
    suspend fun renew(made: AuthSessionInfo, activity: Activity?) {
        val new = Session(session?.server ?: server, made.sessionToken, made.kekB64)
        val drive = ask { new.connect(app) }
        val locked = lock.on
        val timeout = lock.timeout
        ask {
            store.save(new)
            if (backup.on) backup.turnOn(new, backup.wifiOnly, backup.everything)
            if (finder.on) finder.turnOn(new, finder.anyNetwork)
        }
        if (new.token != session?.token) scope.launch { io { drive.registerDevice(Build.MODEL, "Android") } }
        session = new
        client = drive
        // The lock holds the old session, and Android asks for a fingerprint to put the new one into it.
        val again = locked && activity != null && relock(activity, new, timeout)
        if (!again) lock.forget()
        say(if (locked && !again) "Password changed. The app lock is off now. Turn it on again." else "Password changed")
    }

    private suspend fun relock(activity: Activity, new: Session, timeout: Long): Boolean {
        unlocking = true
        return try {
            lock.turnOn(activity, new)
            lock.timeout = timeout
            store.forget()
            true
        } catch (e: CancellationException) {
            throw e
        } catch (_: Exception) {
            false
        } finally {
            unlocking = false
            left = null
        }
    }

    /** For the pages with settings, which ask the server for what they show. */
    suspend fun <T> withDrive(inShared: Boolean = false, work: (DriveClient) -> T): Result<T> {
        val drive = (if (inShared) shared?.drive else client) ?: return Result.failure(IOException("signed out"))
        return io { work(drive) }
    }

    // --- Finding photos ---

    /** What is open for searching, with the client that it belongs to. */
    private class Finding(val drive: DriveClient, val search: PhotoSearch, val model: PhotoModel) {
        var refreshed = 0L

        fun close() {
            search.close()
            model.close()
        }
    }

    private var finding: Finding? = null
    private val findOne = Mutex()
    private var closing: Job? = null

    /** Photos and videos that show what the words say, the best first. Empty while it is not ready. */
    suspend fun findPhotos(words: String): List<NodeSummary> {
        val drive = client ?: return emptyList()
        if (words.length < 2) return emptyList()
        closing?.cancel()
        val hits: List<PhotoHit> = locked {
            if (!finder.ready) emptyList() else {
                val open = finding?.takeIf { it.drive === drive }
                    ?: Finding(drive, finder.open(drive), finder.openModel()).also {
                        finding?.close()
                        finding = it
                    }
                if (SystemClock.elapsedRealtime() - open.refreshed > 60_000 || open.refreshed == 0L) {
                    // Without a connection, what was found before still helps.
                    runCatching { open.search.refresh() }
                    open.refreshed = SystemClock.elapsedRealtime()
                }
                open.search.search(open.model.understand(words), photoModel().lowestScore, PhotoFinder.MOST_HITS)
            }
        }.getOrElse {
            if (it is CancellationException) throw it
            emptyList()
        }
        // The words part of the model takes a lot of memory.
        closing = scope.launch {
            delay(5 * 60_000)
            closeSearch()
        }
        val byId = nodes.associateBy { it.nodeId }
        return hits.mapNotNull { byId[it.nodeId] }
    }

    private fun closeSearch() {
        scope.launch {
            locked {
                finding?.close()
                finding = null
            }
        }
    }

    /** One at a time, as the model and what was found are shared. */
    private suspend fun <T> locked(work: () -> T): Result<T> =
        withContext(Dispatchers.IO) { findOne.withLock { runCatching(work) } }

    // --- Looking around ---

    val folder: String? get() = folders.lastOrNull()

    fun open(node: NodeSummary) {
        when {
            node.isDir -> {
                tab = Tab.Files
                go(pathTo(node.nodeId))
            }
            showsInGallery(node) -> showGallery(node)
            showsHere(node) -> showPreview(node)
            else -> openFile(node)
        }
    }

    private fun showPreview(node: NodeSummary) {
        val shown = TextPreview(node)
        preview = shown
        scope.launch {
            contents(node).onSuccess { shown.bytes = it }.onFailure { shown.problem = plain(it) }
        }
    }

    /** With those around it in its folder, in the order on screen. */
    private fun showGallery(node: NodeSummary) {
        showPhotos(nodes.filter { it.parentId == node.parentId }.sortedWith(sort.order), node)
    }

    /** One photo, with the others of a list to swipe to. */
    fun showPhotos(all: List<NodeSummary>, first: NodeSummary) {
        if (!showsInGallery(first)) return openFile(first)
        val shown = all.filter(::showsInGallery)
        gallery = Gallery(shown, shown.indexOfFirst { it.nodeId == first.nodeId }.coerceAtLeast(0))
    }

    fun closePreview() {
        whole.evictAll()
        watched = null
        preview = null
        gallery = null
    }

    fun explain(error: Throwable) = plain(error)

    suspend fun previewOf(node: NodeSummary, fetch: Boolean, tiny: Boolean = false) =
        previews.of(node, if (fetch) driveOf(node) else null, tiny)

    /** From the whole picture, so that no device has to fetch it for a small one. */
    suspend fun keepPreview(node: NodeSummary, whole: Bitmap) = previews.make(node, whole, driveOf(node))

    /** To play. From the copy on this phone if there is one, else as it arrives. */
    suspend fun video(node: NodeSummary): Result<MediaDataSource> {
        val copy = offlineCopy(node)?.takeIf { it.version >= node.version.toLong() }
        if (copy != null) return io {
            // Without a name as soon as it is open, so that it is gone when the player is done.
            val plain = File.createTempFile("video", null, app.cacheDir)
            try {
                plain.outputStream().use { offline.read(copy, it) }
                LocalVideo(plain)
            } finally {
                plain.delete()
            }
        }
        val drive = driveOf(node) ?: return Result.failure(IOException("signed out"))
        return io { RemoteVideo(drive.openFile(node.nodeId)) }
    }

    /** Only of the own drive. A shared folder can have a file with the same id, and something else in it. */
    private fun offlineCopy(node: NodeSummary) = if (shared == null) kept.find { it.id == node.nodeId } else null

    suspend fun contents(node: NodeSummary): Result<ByteArray> {
        val copy = offlineCopy(node)
        val read = { it: Kept -> ByteArrayOutputStream().also { out -> offline.read(it, out) }.toByteArray() }
        if (copy != null && copy.version >= node.version.toLong()) return io { read(copy) }
        val drive = driveOf(node) ?: return Result.failure(IOException("signed out"))
        return io { drive.previewFile(node.nodeId).data }.recoverCatching {
            if (copy == null) throw it
            say("This is the copy on this phone. It may be out of date.")
            ask { read(copy) }
        }
    }

    fun up() = go(folders.dropLast(1))

    private fun go(to: List<String>) {
        folders = to
        settings.edit().putString("folders", to.joinToString(",")).apply()
    }

    private fun pathTo(id: String): List<String> {
        val byId = nodes.associateBy { it.nodeId }
        val path = ArrayDeque<String>()
        var next: String? = id
        while (next != null && next !in path) {
            path.addFirst(next)
            next = byId[next]?.parentId
        }
        return path
    }

    /** Whether somebody asked for the refresh that is under way, by pulling. */
    var pulled by mutableStateOf(false)
        private set

    fun refreshByHand() {
        pulled = true
        refresh()
        if (!refreshing) pulled = false
    }

    /** To write it down for each star would keep the phone busy, and is no use without a connection. */
    private var listStoredAt = 0L

    fun refresh() {
        val drive = client ?: return
        scope.launch { io { offline.all() }.onSuccess { kept = it } }
        if (refreshing) return
        refreshing = true
        scope.launch {
            val account = account()
            io {
                drive.listNodes().let { all -> all to arranged(all) }
            }.onSuccess { (found, photos) ->
                if (client !== drive) return@onSuccess
                refreshedAt = SystemClock.elapsedRealtime()
                nodes = found
                days = photos.first
                albums = photos.second
                offlineDays = false
                starred = found.filter { it.starred }.mapTo(HashSet()) { it.nodeId }
                loadError = null
                olderCopy = false
                loaded = true
                // Another device may have removed or moved the open folder.
                val known = found.filter { it.isDir }.mapTo(HashSet()) { it.nodeId }
                folder?.let { go(if (it in known) pathTo(it) else folders.takeWhile(known::contains)) }
            }.onFailure {
                if (client !== drive) return@onFailure
                if (it is DriveException.Unauthorized) {
                    val account = email
                    leave {
                        backup.interrupt(account)
                        finder.interrupt(account)
                    }
                    signInError = "You were signed out. Sign in again."
                } else {
                    olderCopy = it is DriveException.OlderCopy
                    loadError = plain(it)
                }
            }
            if (client === drive && !olderCopy) {
                if (tab == Tab.Trash) loadTrash()
                io { drive.getUsage() }.onSuccess { usage = it }
            }
            refreshing = false
            pulled = false
            if (client === drive && loaded && !olderCopy) {
                // A first backup changes the list all the time.
                val now = SystemClock.elapsedRealtime()
                if (listStoredAt == 0L || now - listStoredAt > if (backingUp == null) 30_000 else 10 * 60_000) {
                    listStoredAt = now
                    val photos = days.flatMap { it.photos }
                    io { keptPhotos.store(account, photos) { client === drive } }
                }
                followOffline()
                sendWaiting(drive)
                val all = nodes
                io { previews.tidy(all) }
            }
        }
    }

    private suspend fun sendWaiting(drive: DriveClient) {
        val now = session ?: return
        io { DriveDocuments.send(now, drive) }.onSuccess { (sent, left) ->
            if (client !== drive) return
            // One that was sent by itself meanwhile is not in the list on screen either.
            val fewer = left.size < waiting.size
            waiting = left
            if (sent || fewer) refresh()
        }
    }

    fun forgetBroken() {
        val drive = client ?: return
        val now = session ?: return
        waiting = waiting.filter { !it.broken }
        scope.launch { io { DriveDocuments.forgetBroken(now, drive) } }
    }

    fun acceptOlderCopy() {
        val drive = client ?: return
        scope.launch {
            io {
                drive.acceptOlderCopy()
                backup.startOver()
            }.onSuccess { refresh() }.onFailure { say(plain(it)) }
        }
    }

    // --- Changes ---

    fun createFolder(name: String) = change("Folder created") { it.createFolder(name, folder) }

    fun rename(node: NodeSummary, name: String) =
        change("Renamed") { it.renameNode(node.nodeId, name, node.parentId) }

    fun move(ids: Set<String>, to: String?) =
        change(if (ids.size == 1) "Moved" else "Moved ${ids.size} items") { drive -> ids.forEach { drive.moveNode(it, to) } }

    /** [stillThere] is called if it did not work, and when it is undone. */
    fun moveToTrash(ids: Set<String>, stillThere: () -> Unit = {}) {
        val folders = nodes.filter { it.isDir && it.nodeId in ids }.mapTo(HashSet()) { it.nodeId }
        val undo = { moved: Collection<String> ->
            stillThere()
            changeEach(moved, "Restored") { drive, id -> drive.restoreFromTrash(id, true) }
        }
        changeEach(ids, if (ids.size == 1) "Moved to Trash" else "Moved ${ids.size} items to Trash", undo, stillThere) { drive, id ->
            if (id in folders) drive.trashWithContents(id) else drive.deleteNode(id)
        }
    }

    /** Read when the trash is looked at, and not with every refresh: each time, every name in it is opened. */
    private fun loadTrash() {
        val drive = client ?: return
        scope.launch {
            val read = io { drive.listTrash() }.getOrNull()
            // Without a connection it shows what it had, and "empty" rather than waiting for ever.
            if (client === drive) trash = read ?: trash ?: emptyList()
        }
    }

    fun restore(item: TrashItem) = change("Restored") { it.restoreFromTrash(item.nodeId, true) }

    fun deleteForever(item: TrashItem) = change("Deleted for good") { it.deleteForever(item.nodeId) }

    fun emptyTrash() {
        val drive = client ?: return
        scope.launch {
            io {
                drive.emptyTrash()
                drive.listTrash().isEmpty()
            }.onSuccess {
                // A folder stays while something in it is not in the trash.
                say(if (it) "Trash emptied" else "What is left still holds files that are not in the trash")
            }.onFailure { say(plain(it)) }
            refresh()
        }
    }

    /** A second one next to the first, sealed anew on this phone. */
    fun makeCopy(node: NodeSummary) {
        val drive = client ?: return
        scope.launch {
            transfer(node.name, "Copying") { progress -> drive.copyFile(node.nodeId, progress) } ?: return@launch
            say("A copy of ${node.name} is in the same folder")
            refresh()
        }
    }

    fun star(node: NodeSummary) {
        val on = node.nodeId !in starred
        change(if (on) "Added to Starred" else "Removed from Starred") { it.setStarred(node.nodeId, on) }
    }

    private fun change(done: String, work: (DriveClient) -> Unit) {
        val drive = client ?: return
        scope.launch {
            io { work(drive) }.onSuccess { say(done) }.onFailure { say(plain(it)) }
            refresh()
        }
    }

    /** Several at once, as a server far away takes its time for each. */
    private fun changeEach(
        ids: Collection<String>, done: String, undo: ((Collection<String>) -> Unit)? = null, onProblem: () -> Unit = {},
        work: (DriveClient, String) -> Unit,
    ) {
        val drive = client ?: return
        scope.launch {
            val atOnce = Semaphore(6)
            val results = ids.map { id -> async { atOnce.withPermit { io { work(drive, id) } } } }.awaitAll()
            val problem = results.firstNotNullOfOrNull { it.exceptionOrNull() }
            val failed = results.count { it.isFailure }
            if (problem == null) said.trySend(Said(done, undo?.let { { it(ids) } }))
            else {
                onProblem()
                val worked = ids.filterIndexed { at, _ -> results[at].isSuccess }
                said.trySend(Said(
                    if (ids.size == 1) plain(problem) else "$failed of ${ids.size} did not work. ${plain(problem)}",
                    undo?.takeIf { worked.isNotEmpty() }?.let { { it(worked) } },
                ))
            }
            refresh()
        }
    }

    // --- Shared folders ---

    /** The one that is open. */
    var shared by mutableStateOf<OpenShared?>(null)
        private set

    /** Where the contents of a file are: in the open shared folder, or in the own drive. */
    private fun driveOf(node: NodeSummary) = shared?.takeIf { node.nodeId in it }?.drive ?: client

    /** Makes a shared folder of one in the own drive, and goes on to who may come into it. */
    fun shareWithPeople(folder: NodeSummary) {
        val drive = client ?: return
        scope.launch {
            val me = email.ifEmpty { "Somebody" }
            val id = transfer(folder.name, "Sharing") { progress -> drive.shareExistingFolder(folder.nodeId, me, progress) }
            refresh()
            if (id != null && client === drive) openShared(id, Page.FolderPeople)
        }
    }

    fun openShared(folderId: String, at: Page = Page.Shared) {
        val drive = client ?: return
        scope.launch {
            io {
                val folder = drive.listSharedFolders().find { it.folderId == folderId }
                    ?: throw IOException("This shared folder is not there any more.")
                OpenShared(folder, drive.openSharedFolder(folderId))
            }.onSuccess {
                if (client !== drive) return@onSuccess
                shared = it
                page = at
                refreshShared()
            }.onFailure { say(plain(it)) }
        }
    }

    fun closeShared() {
        shared = null
        page = Page.SharedFolders
    }

    fun refreshShared() {
        val open = shared ?: return
        if (open.refreshing) return
        open.refreshing = true
        scope.launch {
            io { open.drive.listNodes() }.onSuccess { open.show(it) }.onFailure { open.failed(it, plain(it)) }
            if (open.trash != null) io { open.drive.listTrash() }.onSuccess { if (open.trash != null) open.trash = it }
            open.refreshing = false
        }
    }

    /** Changes something in the open shared folder. */
    fun inShared(done: String, work: (DriveClient) -> Unit) {
        val open = shared ?: return
        scope.launch {
            io { work(open.drive) }.onSuccess { say(done) }.onFailure { say(plain(it)) }
            refreshShared()
        }
    }

    fun renameShared(name: String) = aboutShared("Renamed") { drive, open ->
        drive.renameSharedFolder(open.folder.folderId, name)
        open.folder.folderId
    }

    /** Deletes it for everybody if it is this person's. */
    fun leaveShared() = aboutShared(if (shared?.isMine == true) "The shared folder is deleted" else "You left the shared folder") { drive, open ->
        val id = open.folder.folderId
        if (open.isMine) drive.deleteSharedFolder(id)
        else drive.removeFolderMember(id, drive.listFolderMembers(id).first { it.isMe }.memberId, false)
        null
    }

    /** Afterwards the folder that [work] names is open, or none. */
    private fun aboutShared(done: String, work: (DriveClient, OpenShared) -> String?) {
        val drive = client ?: return
        val open = shared ?: return
        scope.launch {
            io { work(drive, open) }.onSuccess {
                say(done)
                if (it != null) openShared(it) else if (shared === open) closeShared()
            }.onFailure { say(plain(it)) }
        }
    }

    fun uploadShared(files: List<Uri>) {
        val open = shared ?: return
        upload(files, open.drive, open.place, open.here().mapTo(HashSet()) { nameKey(it.name) }, ::refreshShared)
    }

    fun openInShared(node: NodeSummary) {
        val open = shared ?: return
        when {
            node.isDir -> open.place = node.nodeId
            showsInGallery(node) -> {
                val shown = open.here().sortedWith(sort.order).filter(::showsInGallery)
                gallery = Gallery(shown, shown.indexOfFirst { it.nodeId == node.nodeId }.coerceAtLeast(0), inShared = true)
            }
            showsHere(node) -> showPreview(node)
            else -> openFile(node)
        }
    }

    // --- Photos ---

    fun showTiles(size: Int) {
        tiles = size
        settings.edit().putInt("tiles", size).apply()
    }

    private fun photos(count: Int) = if (count == 1) "1 photo" else "$count photos"

    fun addToAlbum(ids: Set<String>, album: String) =
        changeEach(ids, "Added ${photos(ids.size)} to $album") { drive, id -> drive.changeAlbums(id, listOf(album), emptyList()) }

    fun removeFromAlbum(ids: Set<String>, album: String) =
        changeEach(ids, "Took ${photos(ids.size)} out of $album") { drive, id -> drive.changeAlbums(id, emptyList(), listOf(album)) }

    private fun inAlbum(name: String) = days.flatMap { it.photos }.filter { name in it.albums }.map { it.nodeId }

    fun photos(ids: Set<String>) = days.flatMap { it.photos }.filter { it.nodeId in ids }

    fun renameAlbum(from: String, to: String) {
        // As it is stored.
        val name = to.trim().replace(Regex("\\s+"), " ").take(100).trim()
        if (name.isEmpty() || name == from) return
        // Nobody could tell them apart again.
        if (albums.any { it.own && it.name == name }) return say("There is an album with this name already.")
        album = null
        changeEach(inAlbum(from), "Renamed") { drive, id -> drive.changeAlbums(id, listOf(name), listOf(from)) }
    }

    /** The photos stay. */
    fun deleteAlbum(name: String) {
        album = null
        val undo = { taken: Collection<String> ->
            changeEach(taken, "The album is back") { drive, id -> drive.changeAlbums(id, listOf(name), emptyList()) }
        }
        changeEach(inAlbum(name), "Album deleted. Its photos are still here.", undo) { drive, id ->
            drive.changeAlbums(id, emptyList(), listOf(name))
        }
    }

    fun starAll(ids: Set<String>, on: Boolean) =
        changeEach(ids, if (on) "Added to Starred" else "Removed from Starred") { drive, id -> drive.setStarred(id, on) }

    fun changeDate(node: NodeSummary, to: LocalDateTime) =
        change("Date changed") { it.setTakenAt(node.nodeId, to.toEpochSecond(ZoneOffset.UTC)) }

    suspend fun photoDetails(node: NodeSummary): Result<PhotoDetails> {
        val drive = driveOf(node) ?: return Result.failure(IOException("signed out"))
        return io { drive.photoDetails(node.nodeId) }
    }

    fun showInFiles(node: NodeSummary) {
        closePreview()
        tab = Tab.Files
        go(node.parentId?.let(::pathTo) ?: emptyList())
    }

    /** Hands photos themselves to another app, not links. */
    fun sendFiles(photos: List<NodeSummary>) {
        // They may have been deleted on another device meanwhile.
        if (photos.isEmpty()) return
        scope.launch {
            val files = photos.map { fetch(it) ?: return@launch }
            val uris = files.map { FileProvider.getUriForFile(app, "com.opsdesk.drive.files", it) }
            val kinds = photos.map { it.mimeType }.distinct()
            val send = Intent(if (uris.size == 1) Intent.ACTION_SEND else Intent.ACTION_SEND_MULTIPLE)
                .setType(kinds.singleOrNull() ?: if (kinds.all { it.startsWith("image/") }) "image/*" else "*/*")
                .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            if (uris.size == 1) send.putExtra(Intent.EXTRA_STREAM, uris[0])
            else send.putParcelableArrayListExtra(Intent.EXTRA_STREAM, ArrayList(uris))
            send.clipData = ClipData.newRawUri(null, uris[0]).apply { uris.drop(1).forEach { addItem(ClipData.Item(it)) } }
            toOpen.trySend(Intent.createChooser(send, null))
        }
    }

    /** Into the phone's own photos. */
    fun saveToPhone(photos: List<NodeSummary>) {
        if (Build.VERSION.SDK_INT < 29) return say("This needs Android 10 or newer. Use \"Save a copy\" in Files.")
        scope.launch {
            val saved = photos.count { node ->
                val file = fetch(node) ?: return@count false
                io {
                    try {
                        savePhoto(node, file)
                    } finally {
                        file.delete()
                    }
                }.onFailure { say("${node.name}: ${plain(it)}") }.isSuccess
            }
            if (saved > 0) say(if (saved == 1) "Saved to this phone's photos" else "Saved $saved to this phone's photos")
        }
    }

    @RequiresApi(29)
    private fun savePhoto(node: NodeSummary, file: File) {
        val video = isVideo(node)
        val into = if (video) MediaStore.Video.Media.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
        else MediaStore.Images.Media.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
        val about = ContentValues().apply {
            put(MediaStore.MediaColumns.DISPLAY_NAME, safeName(node.name))
            put(MediaStore.MediaColumns.MIME_TYPE, node.mimeType)
            val folder = if (video) Environment.DIRECTORY_MOVIES else Environment.DIRECTORY_PICTURES
            put(MediaStore.MediaColumns.RELATIVE_PATH, "$folder/${PhotoBackup.SAVED}")
            put(MediaStore.MediaColumns.IS_PENDING, 1)
        }
        val made = app.contentResolver.insert(into, about) ?: throw IOException("no room on this phone")
        try {
            app.contentResolver.openOutputStream(made)!!.use { out -> file.inputStream().use { it.copyTo(out) } }
            app.contentResolver.update(made, ContentValues().apply { put(MediaStore.MediaColumns.IS_PENDING, 0) }, null, null)
        } catch (e: Throwable) {
            app.contentResolver.delete(made, null, null)
            throw e
        }
    }

    private var lookingForDates = false

    /**
     * Looks once into each photo and video that has no date, such as videos from a computer. That fetches
     * a small part of them, so only where it costs nothing.
     */
    fun findDates() {
        val drive = client ?: return
        val network = app.getSystemService(ConnectivityManager::class.java)
        if (lookingForDates || network.isActiveNetworkMetered) return
        val looked = settings.getStringSet("dates-looked", emptySet())!!.toMutableSet()
        val open = days.flatMap { it.photos }.filter { it.datedAt == null && it.contentId.isNotEmpty() && it.contentId !in looked }
        if (open.isEmpty()) return
        lookingForDates = true
        scope.launch {
            var found = 0
            for (node in open) {
                if (client !== drive) break
                val date = io { drive.findDate(node.nodeId) }
                // Any problem on the way says nothing about the photo.
                if (date.isFailure) {
                    if (date.exceptionOrNull() is DriveException.Network) break
                    continue
                }
                if (date.getOrNull() != null) found++
                looked += node.contentId
            }
            // Whoever has signed out leaves nothing here.
            if (client === drive) settings.edit().putStringSet("dates-looked", looked).apply()
            lookingForDates = false
            if (found > 0 && client === drive) refresh()
        }
    }

    /** Makes a link and hands it to Android's own share menu. */
    fun share(node: NodeSummary, days: Int?, password: String) {
        val drive = client ?: return
        val until = until(days)
        scope.launch {
            io {
                val locked = password.ifEmpty { null }
                if (node.isDir) drive.shareFolderWithPassword(node.nodeId, until, locked)
                else drive.shareFileWithPassword(node.nodeId, until, locked)
            }.onSuccess {
                shareText(it.url)
            }.onFailure { say(plain(it)) }
        }
    }

    fun requestFiles(folder: NodeSummary, largest: ULong, most: UInt, days: Int?) {
        val drive = client ?: return
        scope.launch {
            io { drive.createFileRequest(folder.nodeId, largest, most, until(days)) }
                .onSuccess { shareText(it.url) }.onFailure { say(plain(it)) }
        }
    }

    private fun until(days: Int?) = days?.let { System.currentTimeMillis() / 1000 + it * 86_400L }

    // --- Uploads and downloads ---

    private val oneAtATime = Mutex()

    /** Copies at once, as the permission to read these ends when the other app goes away. */
    fun receive(files: List<Uri>) {
        scope.launch {
            var failed = 0
            files.forEach { uri ->
                io {
                    if (uri.scheme != "content" || uri.authority.orEmpty().startsWith(app.packageName)) {
                        throw IOException("not a file to upload")
                    }
                    val copy = File(cache("picked"), UUID.randomUUID().toString())
                    val input = app.contentResolver.openInputStream(uri) ?: throw IOException("no such file")
                    input.use { from -> copy.outputStream().use { from.copyTo(it) } }
                    Received(nameOf(uri), app.contentResolver.getType(uri) ?: "application/octet-stream", copy)
                }.onSuccess { received = received + it }.onFailure { failed++ }
            }
            if (failed > 0) say("$failed of ${files.size} files could not be copied. Share them again.")
        }
    }

    fun forgetReceived() {
        val gone = received
        received = emptyList()
        scope.launch { io { gone.forEach { it.copy.delete() } } }
    }

    fun uploadReceived(into: String?) {
        val drive = client ?: return
        val files = received
        received = emptyList()
        distinctNames(files.map { it.name }, namesIn(into)).zip(files).forEach { (name, file) ->
            scope.launch {
                transfer(name, "Uploading") {
                    try {
                        drive.upload(file.copy, name, file.mime, into, it)
                    } finally {
                        file.copy.delete()
                    }
                }?.let { uploaded(name, it) }
                file.copy.delete()
            }
        }
    }

    private fun namesIn(folder: String?) =
        nodes.filter { it.parentId == folder }.mapTo(HashSet()) { nameKey(it.name) }

    private fun uploaded(name: String, result: UploadResult, show: () -> Unit = ::refresh) {
        if (result.replaced) say("$name replaced the file of that name, which is under \"Earlier versions\" now")
        else say("$name uploaded")
        show()
    }

    private fun nameOf(uri: Uri): String {
        val name = app.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use {
            if (it.moveToFirst()) it.getString(0) else null
        }
        return name?.replace(Regex("[/\\\\\\p{Cntrl}]"), "_")?.trim()?.takeIf { it.isNotEmpty() } ?: unnamed()
    }

    /** Not the same one each time, as the next file would replace this one. */
    private fun unnamed() = "File " + SimpleDateFormat("yyyy-MM-dd HH.mm.ss", Locale.ROOT).format(Date())

    fun upload(files: List<Uri>) = upload(files, client, folder, namesIn(folder), ::refresh)

    private fun upload(files: List<Uri>, to: DriveClient?, into: String?, there: Set<String>, show: () -> Unit) {
        val drive = to ?: return
        val resolver = app.contentResolver
        scope.launch {
            val names = io { files.map { uri -> runCatching { nameOf(uri) }.getOrElse { unnamed() } } }.getOrNull() ?: return@launch
            distinctNames(names, there).zip(files).forEach { (name, uri) ->
                launch { uploadOne(drive, uri, name, into, resolver, show) }
            }
        }
    }

    private suspend fun uploadOne(
        drive: DriveClient, uri: Uri, name: String, into: String?, resolver: ContentResolver, show: () -> Unit,
    ) {
        transfer(name, "Uploading") { progress ->
            val copy = File(cache("picked"), UUID.randomUUID().toString())
            try {
                val input = resolver.openInputStream(uri) ?: throw IOException("no such file")
                input.use { from -> copy.outputStream().use { from.copyTo(it) } }
                val type = resolver.getType(uri) ?: "application/octet-stream"
                drive.upload(copy, name, type, into, progress)
            } finally {
                copy.delete()
            }
        }?.let { uploaded(name, it, show) }
    }

    fun openElsewhere(node: NodeSummary) = openFile(node)

    fun openKept(copy: Kept) {
        scope.launch {
            io { plainCopy(copy) }.onSuccess { view(it, copy.mime) }.onFailure { say(plain(it)) }
        }
    }

    private fun plainCopy(copy: Kept) = File(cache("open/${copy.id}"), safeName(copy.name)).also { file ->
        file.outputStream().use { offline.read(copy, it) }
    }

    fun keepOffline(node: NodeSummary) {
        scope.launch { if (keep(node)) say("${node.name} is kept on this phone") }
    }

    fun dropOffline(id: String) {
        scope.launch {
            io {
                offline.remove(id)
                offline.all()
            }.onSuccess { kept = it }.onFailure { say(plain(it)) }
        }
    }

    private suspend fun keep(node: NodeSummary): Boolean {
        val file = fetch(node, client) ?: return false
        val stored = io {
            try {
                offline.keep(node, file)
            } finally {
                file.delete()
            }
            offline.all()
        }
        stored.onSuccess { if (client != null) kept = it else io { offline.clear() } }.onFailure { say(plain(it)) }
        return stored.isSuccess
    }

    private suspend fun followOffline() {
        val byId = nodes.associateBy { it.nodeId }
        val stale = io { offline.follow(byId) }.getOrElse { return }
        io { offline.all() }.onSuccess { kept = it }
        stale.forEach { keep(it) }
    }

    private fun openFile(node: NodeSummary) {
        scope.launch {
            val file = fetch(node) ?: return@launch
            view(file, node.mimeType)
        }
    }

    /** Every few hours while the app is in use, or now if the person [asked]. */
    fun lookForUpdate(asked: Boolean = false) {
        val now = SystemClock.elapsedRealtime()
        if (!Updates.HERE || updating || !asked && lookedAt?.let { now - it < 4 * DateUtils.HOUR_IN_MILLIS } == true) return
        lookedAt = now
        if (asked) updateStatus = "Looking for a new version…"
        scope.launch {
            io { Updates.find() }.onSuccess {
                newest = it
                updateStatus = if (asked && it.app == null) "This is the newest version" else null
            }.onFailure {
                // Without a connection it tries again the next time that the app is opened.
                lookedAt = null
                if (asked) updateStatus = "Couldn't look for a new version. Check your connection."
            }
        }
    }

    /** Android asks the person before it installs anything. */
    fun installUpdate() {
        val new = update ?: return
        if (updating) return
        updating = true
        updateStatus = "Downloading…"
        scope.launch {
            io { Updates.download(app, new) { updateStatus = "Downloading… $it%" } }.onSuccess {
                updateStatus = null
                view(it, "application/vnd.android.package-archive")
            }.onFailure { updateStatus = "Couldn't download it. Try again." }
            updating = false
        }
    }

    fun view(file: File, mime: String) {
        val uri = FileProvider.getUriForFile(app, "com.opsdesk.drive.files", file)
        toOpen.trySend(
            Intent(Intent.ACTION_VIEW).setDataAndType(uri, mime.ifEmpty { "*/*" })
                .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        )
    }

    fun shareText(text: String) {
        val send = Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, text)
        toOpen.trySend(Intent.createChooser(send, null))
    }

    /** A page of ours or of the person's server, in their browser. */
    fun browse(address: String) {
        toOpen.trySend(Intent(Intent.ACTION_VIEW, Uri.parse(address)))
    }

    fun saveTo(node: NodeSummary, to: Uri) {
        scope.launch {
            val file = fetch(node) ?: return@launch
            io {
                val out = app.contentResolver.openOutputStream(to, "wt")
                    ?: throw IOException("could not write")
                out.use { file.inputStream().use { from -> from.copyTo(it) } }
            }.onSuccess { say("${node.name} saved") }.onFailure { say(plain(it)) }
            io { file.delete() }
        }
    }

    private suspend fun fetch(node: NodeSummary, from: DriveClient? = driveOf(node)): File? {
        val drive = from ?: return null
        return transfer(node.name, "Downloading") { progress ->
            val file = File(cache("open/${node.nodeId}"), safeName(node.name))
            drive.downloadFileWithProgress(node.nodeId, file.path, progress)
            file
        }
    }

    private suspend fun <T> transfer(name: String, doing: String, work: (TransferProgress) -> T): T? {
        val shown = Transfer(name, doing)
        transfers += shown
        tellBackground()
        val progress = object : TransferProgress {
            override fun onProgress(doneBytes: ULong, totalBytes: ULong): Boolean {
                if (totalBytes > 0u) {
                    val before = shown.percent
                    shown.progress = (doneBytes.toDouble() / totalBytes.toDouble()).toFloat()
                    if (shown.percent != before) scope.launch { tellBackground() }
                }
                return !shown.cancelled
            }
        }
        return try {
            oneAtATime.withLock {
                if (shown.cancelled) null else ask { work(progress) }
            }
        } catch (e: CancellationException) {
            throw e
        } catch (e: Throwable) {
            if (e !is DriveException.Cancelled) say("$name: ${plain(e)}")
            null
        } finally {
            transfers -= shown
            tellBackground()
        }
    }

    private fun tellBackground() {
        val now = transfers.firstOrNull()
        val photos = backingUp
        if (now == null && photos != null) {
            return Background.show(app, "Backing up photos · ${photos.at} of ${photos.all}")
        }
        val more = if (transfers.size > 1) " and ${transfers.size - 1} more" else ""
        // Without names, as this also shows on the lock screen.
        Background.show(app, if (now == null) "" else "${now.doing} a ${if (now.doing == "Sharing") "folder" else "file"}$more" + (now.percent?.let { " · $it%" } ?: ""))
    }

    private fun safeName(name: String): String {
        val safe = name.replace(Regex("[/\\\\\\p{Cntrl}]"), "_").trimStart('.').ifEmpty { "file" }
        // Android allows 255 bytes, and a letter can take four.
        return if (safe.length <= 60) safe else safe.take(40) + safe.takeLast(20)
    }

    private fun cache(name: String) = File(app.cacheDir, name).apply { mkdirs() }

    fun say(message: String) {
        said.trySend(Said(message))
    }

    private suspend fun <T> ask(work: () -> T): T = withContext(Dispatchers.IO) { work() }

    private suspend fun <T> io(work: () -> T): Result<T> = withContext(Dispatchers.IO) { runCatching(work) }
}

/** Pictures, videos and small texts are shown in the app itself, so that no other app gets to see them. */
fun showsInGallery(node: NodeSummary) =
    !node.isDir && (isVideo(node) || isPhoto(node))

fun showsHere(node: NodeSummary) =
    node.mimeType.startsWith("text/") && node.sizeBytes <= 1024u * 1024u

/**
 * Goes on where an earlier try stopped. That is refused when the same contents are already somewhere
 * else in the drive, and then they are stored once more, as the person chose this place.
 */
internal fun DriveClient.upload(
    file: File, name: String, mime: String, into: String?, progress: TransferProgress? = null,
): UploadResult =
    try {
        uploadFileWithProgress(file.path, name, mime, into, true, progress)
    } catch (e: DriveException) {
        val again = e is DriveException.InvalidArgument || e is DriveException.Integrity ||
            e is DriveException.Server && e.status == 409.toUShort()
        if (!again) throw e
        uploadFileWithProgress(file.path, name, mime, into, false, progress)
    }
