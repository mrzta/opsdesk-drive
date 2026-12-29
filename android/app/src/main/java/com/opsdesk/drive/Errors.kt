package com.opsdesk.drive

import com.opsdesk.drive.ffi.DriveException

/** Errors in words the person holding the phone can act on. */
fun plain(error: Throwable): String = when (error) {
    is DriveException.Network -> "Can't reach the server. Check your connection and the server address."
    is DriveException.Cancelled -> "Cancelled."
    is DriveException.Unauthorized -> "The username, password or key is not right."
    is DriveException.NotFound -> "That is no longer there. Refresh to see what changed."
    is DriveException.InvalidArgument -> sentence(error.`detail`)
    is DriveException.Server -> when (error.`status`.toInt()) {
        409 -> "That clashes with something already there. Refresh and try again."
        413 -> "The server refused it because it is too large."
        429 -> "Too many attempts. Wait a little and try again."
        507 -> "The server is out of space."
        else -> sentence(error.`detail`)
    }
    is DriveException.Integrity -> "This failed a security check, so it was not used."
    is DriveException.Crypto -> "Couldn't decrypt this. The password may be wrong or the data damaged."
    is DriveException.OlderCopy -> "The server is showing an older copy of your drive than this phone has seen."
    is DriveException.KeystoreAlreadyExists -> "This account is already set up."
    is DriveException.Io, is java.io.IOException, is SecurityException ->
        "Couldn't read or save a file on this device. Check the free space."
    else -> "Something went wrong. Try again."
}

/** The same for signing in, where "not found" is about the account. */
fun plainSignIn(error: Throwable): String = when (error) {
    is DriveException.Server -> if (error.`status`.toInt() == 409) {
        "This server already has its account. Sign in instead, or use another server."
    } else plain(error)
    // The server does not say which of the two, so that strangers cannot find out who has an account.
    is DriveException.Unauthorized -> "The username or password is not right."
    else -> plain(error)
}

private fun sentence(message: String): String {
    val text = message.trim().replaceFirstChar(Char::uppercase)
    return if (text.isEmpty()) "Something went wrong." else if (text.endsWith('.')) text else "$text."
}
