package com.opsdesk.drive

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.app.job.JobInfo
import android.app.job.JobParameters
import android.app.job.JobScheduler
import android.app.job.JobService
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.os.Build
import android.os.IBinder
import android.os.PowerManager

/**
 * Keeps the app running while there are transfers: from Android 14 on as a job that the person asked
 * for, before that as a foreground service. The transfers themselves are not in here, so they also go
 * on when Android refuses this. Only for the main thread.
 */
object Background {
    const val NOTIFICATION = 1
    private const val CHANNEL = "transfers"
    /** No other job of the app may have this number: the second would take the place of the first. */
    private const val JOB = 7301
    private const val BACKUP_NOTIFICATION = 2
    private const val BACKUP_CHANNEL = "backup"

    /** What is going on now. Empty when there is nothing to do. */
    var text = ""
        private set
    private var asked = false
    @Volatile internal var job: TransferJob? = null
    @Volatile internal var service: TransferService? = null

    /** Whether Android lets the app go on without its window. */
    val running get() = job != null || service != null

    fun show(context: Context, now: String) {
        if (now == text) return
        text = now
        val running = job
        val serving = service
        when {
            running != null -> if (now.isEmpty()) running.finish() else running.tell()
            serving != null -> if (now.isEmpty()) serving.finish() else serving.tell()
            now.isEmpty() -> {
                if (asked && Build.VERSION.SDK_INT >= 34) scheduler(context).cancel(JOB)
                asked = false
            }
            !asked -> asked = runCatching { ask(context) }.getOrDefault(false)
        }
    }

    internal fun ended() {
        job = null
        service = null
        asked = false
    }

    private fun ask(context: Context): Boolean {
        if (Build.VERSION.SDK_INT < 34) {
            context.startForegroundService(Intent(context, TransferService::class.java))
            return true
        }
        // Any network will do: the server can be at home, where the internet is not needed.
        val network = NetworkRequest.Builder()
            .removeCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN).build()
        val job = JobInfo.Builder(JOB, ComponentName(context, TransferJob::class.java))
            .setUserInitiated(true).setRequiredNetwork(network).build()
        return scheduler(context).schedule(job) == JobScheduler.RESULT_SUCCESS
    }

    private fun scheduler(context: Context) = context.getSystemService(JobScheduler::class.java)

    /** Something is wrong with photo backup that only the person can change. Without this, nobody would notice. */
    fun tellOfBackup(context: Context, title: String, problem: String) {
        val notifications = context.getSystemService(NotificationManager::class.java)
        notifications.createNotificationChannel(
            NotificationChannel(BACKUP_CHANNEL, "Problems with photo backup", NotificationManager.IMPORTANCE_DEFAULT)
        )
        val open = PendingIntent.getActivity(
            context, 0, Intent(context, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE,
        )
        // Does nothing if the person does not want notifications.
        notifications.notify(
            BACKUP_NOTIFICATION,
            Notification.Builder(context, BACKUP_CHANNEL).setSmallIcon(R.drawable.ic_cloud_small)
                .setContentTitle(title).setContentText(problem)
                .setStyle(Notification.BigTextStyle().bigText(problem)).setContentIntent(open).setAutoCancel(true).build(),
        )
    }

    fun forgetBackup(context: Context) =
        context.getSystemService(NotificationManager::class.java).cancel(BACKUP_NOTIFICATION)

    fun notification(context: Context): Notification {
        context.getSystemService(NotificationManager::class.java).createNotificationChannel(
            NotificationChannel(CHANNEL, "Transfers", NotificationManager.IMPORTANCE_LOW)
        )
        val open = PendingIntent.getActivity(
            context, 0, Intent(context, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE,
        )
        return Notification.Builder(context, CHANNEL)
            .setSmallIcon(R.drawable.ic_cloud_small)
            .setContentTitle("OpsDesk Drive")
            .setContentText(text)
            .setContentIntent(open)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .build()
    }
}

class TransferJob : JobService() {
    private var parameters: JobParameters? = null

    override fun onStartJob(started: JobParameters): Boolean {
        // Nothing left to do, or started again by Android after the app was closed.
        if (Background.text.isEmpty()) {
            Background.ended()
            return false
        }
        parameters = started
        Background.job = this
        tell()
        return true
    }

    override fun onStopJob(stopped: JobParameters): Boolean {
        // The next step of the transfer asks again.
        Background.ended()
        return false
    }

    /** Each request finds its own way. */
    override fun onNetworkChanged(parameters: JobParameters) {}

    fun tell() {
        if (Build.VERSION.SDK_INT >= 34) {
            setNotification(
                parameters ?: return, Background.NOTIFICATION, Background.notification(this),
                JOB_END_NOTIFICATION_POLICY_REMOVE,
            )
        }
    }

    fun finish() {
        Background.ended()
        jobFinished(parameters, false)
    }
}

/** Does the work of [TransferJob] before Android 14. */
class TransferService : Service() {
    private var awake: PowerManager.WakeLock? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        // Android wants to see the notification even if the work is already done.
        tell()
        if (Background.text.isEmpty()) {
            finish()
        } else if (awake == null) {
            Background.service = this
            awake = getSystemService(PowerManager::class.java)
                .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "OpsDeskDrive:transfers")
                .apply { acquire(6 * 60 * 60 * 1000L) }
        }
        return START_NOT_STICKY
    }

    fun tell() {
        val shown = Background.notification(this)
        if (Build.VERSION.SDK_INT >= 29) {
            startForeground(Background.NOTIFICATION, shown, ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC)
        } else {
            startForeground(Background.NOTIFICATION, shown)
        }
    }

    fun finish() {
        Background.ended()
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    override fun onDestroy() {
        awake?.takeIf { it.isHeld }?.release()
        Background.ended()
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null
}
