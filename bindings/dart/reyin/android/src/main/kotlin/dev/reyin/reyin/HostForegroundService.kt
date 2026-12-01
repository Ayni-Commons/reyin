package dev.reyin.reyin

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.Service
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.IBinder

/**
 * Foreground service for long print jobs and the in-app IPP server.
 *
 * The app does not need another plugin: Reyin.foregroundService starts and stops it.
 * The notification text is provided by the app and never contains document content.
 */
class HostForegroundService : Service() {
    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            stopForeground(STOP_FOREGROUND_REMOVE)
            stopSelf()
            return START_NOT_STICKY
        }
        val text = intent?.getStringExtra(EXTRA_TEXT) ?: "Reyin is printing"
        startForeground(NOTIFICATION_ID, notification(text))
        return START_STICKY
    }

    private fun notification(text: String): Notification {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val manager = getSystemService(NotificationManager::class.java)
            val channel = NotificationChannel(
                CHANNEL_ID,
                "Reyin printing",
                NotificationManager.IMPORTANCE_LOW,
            )
            manager.createNotificationChannel(channel)
        }
        val builder = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            Notification.Builder(this, CHANNEL_ID)
        } else {
            @Suppress("DEPRECATION")
            Notification.Builder(this)
        }
        return builder
            .setContentTitle("Reyin")
            .setContentText(text)
            .setSmallIcon(android.R.drawable.stat_sys_upload)
            .setOngoing(true)
            .build()
    }

    companion object {
        private const val CHANNEL_ID = "dev.reyin.reyin.printing"
        private const val NOTIFICATION_ID = 0x5259
        private const val EXTRA_TEXT = "text"
        private const val ACTION_STOP = "dev.reyin.reyin.STOP"

        fun start(context: Context, text: String) {
            val intent = Intent(context, HostForegroundService::class.java)
                .putExtra(EXTRA_TEXT, text)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                context.startForegroundService(intent)
            } else {
                context.startService(intent)
            }
        }

        fun stop(context: Context) {
            val intent = Intent(context, HostForegroundService::class.java)
                .setAction(ACTION_STOP)
            runCatching { context.startService(intent) }
            context.stopService(Intent(context, HostForegroundService::class.java))
        }
    }
}
