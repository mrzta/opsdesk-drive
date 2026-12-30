package com.opsdesk.drive

import android.app.PendingIntent
import android.app.job.JobParameters
import android.app.job.JobService
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInstaller
import android.os.Build
import androidx.annotation.RequiresApi
import java.io.File
import java.time.Instant
import java.util.concurrent.CancellationException
import kotlin.concurrent.thread

/** Installs a new version while nobody uses the phone. If that does not work, the app still offers it. */
class UpdateJob : JobService() {
    @Volatile private var stopped = false

    override fun onStartJob(parameters: JobParameters): Boolean {
        thread(name = "update") {
            try {
                runCatching { if (Build.VERSION.SDK_INT >= 31) update() }
            } finally {
                jobFinished(parameters, false)
            }
        }
        return true
    }

    override fun onStopJob(parameters: JobParameters): Boolean {
        stopped = true
        return false
    }

    /** A download that breaks off because of it is tried again the next day. */
    override fun onNetworkChanged(parameters: JobParameters) {}

    @RequiresApi(31)
    private fun update() {
        if (!Updates.byItself(this)) return
        val new = Updates.find().app ?: return
        if (!Updates.isDue(new, Instant.now())) return
        val file = Updates.download(this, new) { goOnOrStop() }
        goOnOrStop()
        install(file)
    }

    /** Android ends the app to install its update, which must not happen to somebody who uses it. */
    private fun goOnOrStop() {
        if (stopped || Background.running) throw CancellationException()
    }

    @RequiresApi(31)
    private fun install(file: File) {
        val installer = packageManager.packageInstaller
        val how = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL)
        how.setAppPackageName(packageName)
        how.setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED)
        val id = installer.createSession(how)
        try {
            installer.openSession(id).use { session ->
                session.openWrite("app", 0, file.length()).use { to ->
                    file.inputStream().use { it.copyTo(to) }
                    session.fsync(to)
                }
                val answer = PendingIntent.getBroadcast(
                    this, id, Intent(this, UpdateAnswer::class.java),
                    PendingIntent.FLAG_MUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
                )
                session.commit(answer.intentSender)
            }
        } catch (e: Exception) {
            installer.abandonSession(id)
            throw e
        } finally {
            file.delete()
        }
    }
}

/** What Android says about it. Should it want to ask the person after all, that is for when they open the app. */
class UpdateAnswer : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)
        if (status != PackageInstaller.STATUS_PENDING_USER_ACTION) return
        val id = intent.getIntExtra(PackageInstaller.EXTRA_SESSION_ID, -1)
        runCatching { context.packageManager.packageInstaller.abandonSession(id) }
    }
}
