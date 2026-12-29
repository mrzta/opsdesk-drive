package com.opsdesk.drive

import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Parcelable
import android.view.WindowManager
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.lifecycle.lifecycleScope
import com.opsdesk.drive.ui.DriveScreens
import com.opsdesk.drive.ui.DriveTheme
import kotlinx.coroutines.launch

class MainActivity : ComponentActivity() {
    private val model get() = (application as DriveApp).model

    private val permissions = registerForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) {
        model.permissionsAnswered()
    }

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        enableEdgeToEdge()
        // Keeps file names out of screenshots and the list of recent apps. Not on the emulator, where
        // it would only turn the pictures our tests take black.
        if (Build.HARDWARE != "ranchu") window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        lifecycleScope.launch { model.intents.collect(::show) }
        lifecycleScope.launch { model.permissionRequests.collect(permissions::launch) }
        if (state == null) receive(intent)
        setContent { DriveTheme { DriveScreens(model, this) } }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        receive(intent)
    }

    override fun onStart() {
        super.onStart()
        model.shown()
    }

    override fun onStop() {
        model.hidden()
        super.onStop()
    }

    private fun show(intent: Intent) {
        try {
            model.willPick()
            startActivity(intent)
        } catch (e: ActivityNotFoundException) {
            model.say("No app here can open this file.")
        }
    }

    /** Files that another app shares with this one. */
    private fun receive(intent: Intent) {
        // Android hands out the old files again when the app is opened from the list of recent apps.
        if (intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0) return
        if (intent.action == Intent.ACTION_VIEW) return model.openInvitation(intent.data ?: return)
        val files = when (intent.action) {
            Intent.ACTION_SEND -> listOfNotNull(one(intent))
            Intent.ACTION_SEND_MULTIPLE -> several(intent)
            else -> return
        }.ifEmpty { intent.clipData.uris() }
        if (files.isEmpty()) model.say("Only files can be shared to the drive.") else model.receive(files)
    }

    @Suppress("DEPRECATION")
    private fun one(intent: Intent): Uri? =
        if (Build.VERSION.SDK_INT >= 33) intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java)
        else intent.getParcelableExtra<Parcelable>(Intent.EXTRA_STREAM) as? Uri

    @Suppress("DEPRECATION")
    private fun several(intent: Intent): List<Uri> =
        if (Build.VERSION.SDK_INT >= 33) {
            intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri::class.java).orEmpty()
        } else {
            intent.getParcelableArrayListExtra<Parcelable>(Intent.EXTRA_STREAM).orEmpty().filterIsInstance<Uri>()
        }

    private fun ClipData?.uris(): List<Uri> =
        if (this == null) emptyList() else (0 until itemCount).mapNotNull { getItemAt(it).uri }
}
