package com.opsdesk.drive

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import com.opsdesk.drive.ffi.DeviceLinkOffer
import com.opsdesk.drive.ffi.NodeSummary

/** What can be opened over the tabs. */
sealed class Page(val title: String) {
    data object Links : Page("Links and requests")
    data object Offline : Page("On this phone")
    data object Backup : Page("Photo backup")
    data object PhoneFolders : Page("Folders on this phone")
    data object FreeSpace : Page("Free up space")
    data object Finder : Page("Find photos by what they show")
    data object Lock : Page("App lock")
    data object TwoStep : Page("Two-step sign-in")
    data object Password : Page("Change password")
    data object LostDevice : Page("I lost a device")
    data object DeleteAccount : Page("Delete my account")
    data object RecoveryKey : Page("Recovery key")
    data object Devices : Page("Devices")
    /** Keeps its code when the phone is turned. */
    class AddDevice : Page("Add a device") {
        var offer by mutableStateOf<DeviceLinkOffer?>(null)
    }
    data object ScanDevice : Page("Scan a code")
    /** Another device showed or scanned a code, and wants to be let in. */
    class LetIn(val code: String, digits: String? = null) : Page("A device wants to sign in") {
        var digits by mutableStateOf(digits)
        var busy by mutableStateOf(false)
        /** Why nothing more comes of this code. */
        var problem by mutableStateOf<String?>(null)
        /** After a yes that got no answer, the device may be in. */
        var maybeIn = false
    }
    data object Activity : Page("Activity")
    data object SharedFolders : Page("Shared folders")
    /** The one that is open in the model. It has a screen of its own. */
    data object Shared : Page("Shared folder")
    data object FolderPeople : Page("Who is in this folder")
    /** From the link of an invitation. */
    data class JoinFolder(val code: String) : Page("You are invited") {
        override fun toString() = "JoinFolder"
    }
    data object People : Page("People on this server")
    data object Keeping : Page("Old versions and Trash")
    class Versions(val node: NodeSummary, val inShared: Boolean = false) : Page("Earlier versions")

    /** The page that this one was opened from, or none if that was a tab. */
    val back: Page? get() = when (this) {
        PhoneFolders, FreeSpace -> Backup
        is AddDevice, ScanDevice, is LetIn -> Devices
        FolderPeople -> Shared
        is Versions -> if (inShared) Shared else null
        Shared, is JoinFolder -> SharedFolders
        else -> null
    }
}
