package com.opsdesk.drive

import android.content.Context
import java.io.File

/** Google Play updates the app, and does not let apps do so themselves. */
object Updates {
    const val HERE = false
    const val PAGE = ""

    class Release(val version: String, val address: String, val size: Long)

    class Newest(val version: String, val app: Release?)

    fun byItself(context: Context) = false

    fun goOn(context: Context) = Unit

    fun find(): Newest = error("not here")

    fun isOlder(version: String, than: String) = false

    fun download(context: Context, release: Release, progress: (Int) -> Unit): File = error("not here")
}
