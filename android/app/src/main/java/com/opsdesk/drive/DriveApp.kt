package com.opsdesk.drive

import android.app.Application

class DriveApp : Application() {
    /** For the screens. Outlives them, so transfers go on when Android closes a screen. */
    val model by lazy { DriveModel(this) }

    override fun onCreate() {
        super.onCreate()
        // Plaintext left by an earlier run is of no further use. Before anything else runs, as
        // files that are being shared, backed up or opened are put here too.
        cacheDir.listFiles()?.forEach { it.deleteRecursively() }
    }
}
