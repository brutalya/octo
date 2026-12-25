package com.octo.app

import android.Manifest
import android.app.Activity
import android.app.KeyguardManager
import android.app.Notification
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.os.Build
import android.util.Log
import android.webkit.WebView
import androidx.appcompat.app.AppCompatActivity
import androidx.core.app.ActivityCompat
import androidx.core.app.NotificationChannelCompat
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Channel
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSArray
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin

@InvokeArg
class ListenArgs {
  lateinit var buttons: Channel
}

@InvokeArg
class RunningArgs {
  lateinit var title: String
  lateinit var text: String
  var percent: Int? = null
  var several: Boolean = false
  var lockedTitle: String? = null
  var lockedText: String? = null
}

@InvokeArg
class EndedArgs {
  lateinit var title: String
  lateinit var text: String
  var retry: List<String> = listOf()
}

@InvokeArg
class IdleArgs {
  var ended: List<EndedArgs> = listOf()
}

// Notifications of file transfers (android.yml copies this file next to MainActivity.kt). Called
// from Rust only (crates/octo-desktop/src/transfers.rs), which decides what they say.
@TauriPlugin
class TransferPlugin(private val activity: Activity) : Plugin(activity) {
  private val context: Context = activity.applicationContext
  private val manager = NotificationManagerCompat.from(context)
  private var buttons: Channel? = null
  private var visible = true
  private var busy = false
  private var swiped = false

  private val pressed = object : BroadcastReceiver() {
    override fun onReceive(c: Context, intent: Intent) {
      when (intent.action) {
        CANCEL -> buttons?.send(JSObject().put("action", "cancel"))
        SWIPED -> swiped = true
      }
    }
  }

  override fun load(webView: WebView) {
    val low = NotificationChannelCompat.Builder(PROGRESS, NotificationManagerCompat.IMPORTANCE_LOW)
      .setName("File transfers").setShowBadge(false).build()
    val done = NotificationChannelCompat.Builder(RESULT, NotificationManagerCompat.IMPORTANCE_DEFAULT)
      .setName("Finished file transfers").build()
    manager.createNotificationChannelsCompat(listOf(low, done))
    // Left by an app that has ended since: its transfers are not known any more.
    manager.cancel(FAILED_ID)
    val filter = IntentFilter(CANCEL).apply { addAction(SWIPED) }
    ContextCompat.registerReceiver(context, pressed, filter, ContextCompat.RECEIVER_NOT_EXPORTED)
  }

  override fun onResume(activity: AppCompatActivity) {
    visible = true
    TransferService.appOpened()
  }

  override fun onStop(activity: AppCompatActivity) {
    visible = false
  }

  override fun onDestroy(activity: AppCompatActivity) {
    // Only drawn anew (another font size): the app and this plugin go on.
    if (activity.isChangingConfigurations) return
    try {
      context.unregisterReceiver(pressed)
    } catch (ex: IllegalArgumentException) {
      Log.w("octo", "transfer buttons: ${ex.message}")
    }
    TransferService.stop()
  }

  @Command
  fun listen(invoke: Invoke) {
    buttons = invoke.parseArgs(ListenArgs::class.java).buttons
    invoke.resolve()
  }

  @Command
  fun running(invoke: Invoke) {
    val a = invoke.parseArgs(RunningArgs::class.java)
    activity.runOnUiThread {
      if (!busy) {
        busy = true
        swiped = false
        askOnce()
      }
      TransferService.show(context, progress(a), swiped)
    }
    invoke.resolve()
  }

  @Command
  fun idle(invoke: Invoke) {
    val a = invoke.parseArgs(IdleArgs::class.java)
    activity.runOnUiThread {
      busy = false
      TransferService.stop()
      // In the app its own screen tells how it went.
      if (!visible) for (e in a.ended) result(e)
    }
    invoke.resolve()
  }

  override fun onNewIntent(intent: Intent) {
    if (intent.action != RETRY) return
    manager.cancel(FAILED_ID)
    val ids = JSArray()
    for (id in intent.getStringArrayExtra("ids").orEmpty()) ids.put(id)
    buttons?.send(JSObject().put("action", "retry").put("ids", ids))
  }

  private fun progress(a: RunningArgs): Notification {
    val lock = context.getSystemService(Context.KEYGUARD_SERVICE) as KeyguardManager
    // A phone may show everything on its locked screen: names of Private files are left out there.
    val hide = a.lockedTitle != null && lock.isKeyguardLocked
    val b = builder(PROGRESS, if (hide) a.lockedTitle else a.title, if (hide) a.lockedText else a.text)
      .setOngoing(true)
      .setOnlyAlertOnce(true)
      .setProgress(100, a.percent ?: 0, a.percent == null)
      .setCategory(NotificationCompat.CATEGORY_PROGRESS)
      .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
      .setDeleteIntent(broadcast(SWIPED))
      .addAction(0, if (a.several) "Cancel all" else "Cancel", broadcast(CANCEL))
    if (a.lockedTitle == null) {
      b.setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
    } else {
      val open = builder(PROGRESS, a.lockedTitle, a.lockedText)
        .setProgress(100, a.percent ?: 0, a.percent == null)
      b.setVisibility(NotificationCompat.VISIBILITY_PRIVATE).setPublicVersion(open.build())
    }
    return b.build()
  }

  private fun result(e: EndedArgs) {
    val failed = e.retry.isNotEmpty()
    val b = builder(RESULT, e.title, e.text)
      .setAutoCancel(true)
      .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
      .setStyle(NotificationCompat.BigTextStyle().bigText(e.text))
    if (failed) {
      val retry = Intent(context, MainActivity::class.java).setAction(RETRY)
        .putExtra("ids", e.retry.toTypedArray())
      val flags = PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
      b.addAction(0, "Retry", PendingIntent.getActivity(context, 1, retry, flags))
    }
    try {
      if (manager.areNotificationsEnabled()) manager.notify(if (failed) FAILED_ID else DONE_ID, b.build())
    } catch (ex: SecurityException) {
      Log.w("octo", "transfer notification: ${ex.message}")
    }
  }

  private fun builder(channel: String, title: String?, text: String?): NotificationCompat.Builder {
    val open = Intent(context, MainActivity::class.java).setAction(Intent.ACTION_MAIN)
      .addCategory(Intent.CATEGORY_LAUNCHER)
    return NotificationCompat.Builder(context, channel)
      .setSmallIcon(R.drawable.ic_notification)
      .setContentTitle(title)
      .setContentText(text)
      .setContentIntent(PendingIntent.getActivity(context, 0, open, PendingIntent.FLAG_IMMUTABLE))
  }

  private fun broadcast(action: String): PendingIntent =
    PendingIntent.getBroadcast(context, 0, Intent(action).setPackage(context.packageName), PendingIntent.FLAG_IMMUTABLE)

  // With the first transfer, once: without it files still arrive, only nothing is shown.
  private fun askOnce() {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU || !visible) return
    val asked = context.getSharedPreferences("octo", Context.MODE_PRIVATE)
    val permission = Manifest.permission.POST_NOTIFICATIONS
    if (asked.getBoolean(ASKED, false) ||
      ContextCompat.checkSelfPermission(context, permission) == PackageManager.PERMISSION_GRANTED
    ) return
    asked.edit().putBoolean(ASKED, true).apply()
    ActivityCompat.requestPermissions(activity, arrayOf(permission), 208)
  }

  companion object {
    private const val PROGRESS = "transfers"
    private const val RESULT = "transfer-results"
    private const val DONE_ID = 2
    private const val FAILED_ID = 3
    private const val CANCEL = "com.octo.app.TRANSFER_CANCEL"
    private const val SWIPED = "com.octo.app.TRANSFER_SWIPED"
    private const val RETRY = "com.octo.app.TRANSFER_RETRY"
    private const val ASKED = "asked-notifications"
  }
}
