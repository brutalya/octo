package com.octo.app

import android.app.Notification
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.IBinder
import android.os.PowerManager
import android.util.Log
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat

// Keeps the app at work in the background while files are on their way here, and only then.
// TransferPlugin starts, updates and stops it, always on the main thread.
class TransferService : Service() {
  private var awake: PowerManager.WakeLock? = null

  override fun onBind(intent: Intent?): IBinder? = null

  override fun onCreate() {
    super.onCreate()
    val power = getSystemService(Context.POWER_SERVICE) as PowerManager
    awake = power.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "octo:transfer").also { it.acquire(LIMIT_MS) }
  }

  override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
    running = this
    starting = false
    // Asked for with startForegroundService: it has to show itself even if it is over by now.
    val n = wanted ?: last
    try {
      if (n != null) {
        ServiceCompat.startForeground(this, ID, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC)
      }
      if (wanted == null) end()
    } catch (ex: IllegalStateException) {
      // Android 15+: no time left in the background.
      Log.w("octo", "transfer service: ${ex.message}")
      spent = true
      end()
    }
    return START_NOT_STICKY
  }

  // Android 15+: the time in the background is used up. The transfer goes on once the app is open.
  override fun onTimeout(startId: Int, fgsType: Int) {
    spent = true
    end()
  }

  override fun onDestroy() {
    awake?.let { if (it.isHeld) it.release() }
    if (running === this) running = null
    super.onDestroy()
  }

  private fun end() {
    running = null
    ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
    stopSelf()
  }

  companion object {
    const val ID = 1
    // What Android 15+ allows a day in the background.
    private const val LIMIT_MS = 6 * 60 * 60 * 1000L
    private var running: TransferService? = null
    private var starting = false
    // The time in the background is used up; opening the app gives new time.
    private var spent = false
    private var wanted: Notification? = null
    private var last: Notification? = null

    // `quiet`: the user swiped the notification away, so it is not shown again.
    fun show(context: Context, n: Notification, quiet: Boolean) {
      wanted = n
      last = n
      if (running != null) {
        if (!quiet && NotificationManagerCompat.from(context).areNotificationsEnabled()) {
          try {
            NotificationManagerCompat.from(context).notify(ID, n)
          } catch (ex: SecurityException) {
            Log.w("octo", "transfer notification: ${ex.message}")
          }
        }
        return
      }
      if (starting || spent) return
      try {
        ContextCompat.startForegroundService(context, Intent(context, TransferService::class.java))
        starting = true
      } catch (ex: IllegalStateException) {
        // Not allowed from the background; tried again with the next update.
        Log.w("octo", "transfer service: ${ex.message}")
      }
    }

    fun appOpened() {
      spent = false
    }

    fun stop() {
      wanted = null
      running?.end()
    }
  }
}
