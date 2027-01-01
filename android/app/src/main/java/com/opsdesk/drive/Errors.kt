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
        409 -> if (' ' in error.`detail`) sentence(error.`detail`)
        else "That clashes with something already there. Refresh and try again."
        413 -> "The server refused it because it is too large."
        429 -> "Too many attempts. Wait a little and try again."
        507 -> if (' ' in error.`detail`) sentence(error.`detail`) else "The server is out of space."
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

/** The same for signing in. */
fun plainSignIn(error: Throwable): String = when (error) {
    // The server does not say which of the two, so that strangers cannot find out who has an account.
    is DriveException.Unauthorized -> "The username or password is not right."
    else -> plain(error)
}

/** The same for signing in a device with a code. */
fun plainLink(error: Throwable): String = when (error) {
    is DriveException.NotFound, is DriveException.Integrity, is DriveException.Crypto ->
        "This code does not work any more. Start again with a new one."
    else -> plain(error)
}

/** Whether nothing more comes of a code after this. The last one means that somebody else has answered it. */
fun endsLink(error: Throwable) = error is DriveException.NotFound || error is DriveException.Integrity ||
    error is DriveException.Crypto || error is DriveException.Server && error.`status`.toInt() == 409

/** Whether asking again may help: the connection is gone for a moment, or the server starts again. */
fun mayPass(error: Throwable) = error is DriveException.Network ||
    error is DriveException.Server && error.`status`.toInt().let { it == 429 || it >= 500 }

private fun sentence(message: String): String {
    val text = message.trim().replaceFirstChar(Char::uppercase)
    return if (text.isEmpty()) "Something went wrong." else if (text.endsWith('.')) text else "$text."
}
