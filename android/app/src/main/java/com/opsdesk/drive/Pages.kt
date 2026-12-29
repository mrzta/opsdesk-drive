package com.opsdesk.drive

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
    data object Activity : Page("Activity")
    data object People : Page("People on this server")
    data object Keeping : Page("Old versions and Trash")
    class Versions(val node: NodeSummary) : Page("Earlier versions")

    /** The page that this one was opened from, or none if that was a tab. */
    val back: Page? get() = if (this == PhoneFolders || this == FreeSpace) Backup else null
}
