package com.octo.app

import android.Manifest
import android.app.Activity
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.provider.Settings
import androidx.activity.result.ActivityResult
import androidx.core.content.ContextCompat
import app.tauri.annotation.ActivityCallback
import app.tauri.annotation.Command
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin

// Settings > Files on Android (android.yml copies this file next to MainActivity.kt). Called
// from Rust only (crates/octo-desktop/src/folders.rs), never from the web UI. The picked tree
// URI is turned into a real path in Rust; using that path needs "all files access".
@TauriPlugin
class FolderPlugin(private val activity: Activity) : Plugin(activity) {
  @Command
  fun storageAccess(invoke: Invoke) {
    val granted = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
      Environment.isExternalStorageManager()
    } else {
      ContextCompat.checkSelfPermission(activity, Manifest.permission.WRITE_EXTERNAL_STORAGE) ==
        PackageManager.PERMISSION_GRANTED
    }
    val ret = JSObject()
    ret.put("granted", granted)
    invoke.resolve(ret)
  }

  @Command
  fun openAccessSettings(invoke: Invoke) {
    try {
      val pkg = Uri.parse("package:" + activity.packageName)
      val intent = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
        Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION, pkg)
      } else {
        Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, pkg)
      }
      activity.startActivity(intent)
      invoke.resolve()
    } catch (ex: Exception) {
      invoke.reject(ex.message ?: "cannot open the system settings")
    }
  }

  @Command
  fun pickFolder(invoke: Invoke) {
    try {
      startActivityForResult(invoke, Intent(Intent.ACTION_OPEN_DOCUMENT_TREE), "folderPicked")
    } catch (ex: Exception) {
      invoke.reject(ex.message ?: "cannot show the folder picker")
    }
  }

  @ActivityCallback
  fun folderPicked(invoke: Invoke, result: ActivityResult) {
    val ret = JSObject()
    // a cancelled picker resolves without a uri
    if (result.resultCode == Activity.RESULT_OK) {
      ret.put("uri", result.data?.data?.toString())
    }
    invoke.resolve(ret)
  }
}
