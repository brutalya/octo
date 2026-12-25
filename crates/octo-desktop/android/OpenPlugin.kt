package com.octo.app

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.util.Log
import android.webkit.MimeTypeMap
import androidx.appcompat.app.AppCompatActivity
import androidx.core.content.FileProvider
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.Plugin
import java.io.File
import java.util.Locale

// Not exported: an app reads only the one file it was opened with (res/xml/octo_open_paths.xml).
class OpenProvider : FileProvider()

@InvokeArg
class OpenArgs {
  lateinit var path: String
  var choose: Boolean = false
}

// "Open with" (android.yml copies this file next to MainActivity.kt). Called from Rust only
// (crates/octo-desktop/src/open_with.rs), which decides which files may be opened.
@TauriPlugin
class OpenPlugin(private val activity: Activity) : Plugin(activity) {
  private var visible = true
  // Another app was given a decrypted copy, and the user has not been back here since.
  private var handed = false

  @Command
  fun open(invoke: Invoke) {
    val a = invoke.parseArgs(OpenArgs::class.java)
    activity.runOnUiThread {
      // Android does not start other apps from the background, and says nothing. Rust removes
      // the copy when this fails.
      if (!visible) {
        invoke.reject("The file was not opened: Octo was not on the screen")
        return@runOnUiThread
      }
      try {
        val file = File(a.path)
        val uri = FileProvider.getUriForFile(activity, activity.packageName + ".open", file)
        val ext = file.extension.lowercase(Locale.ROOT)
        val type = MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext)
        val view = Intent(Intent.ACTION_VIEW)
          .setDataAndType(uri, type ?: "*/*")
          .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        activity.startActivity(if (a.choose) Intent.createChooser(view, null) else view)
        handed = file.startsWith(copies())
        invoke.resolve()
      } catch (ex: ActivityNotFoundException) {
        invoke.reject("No app on this phone opens this file")
      } catch (ex: Exception) {
        Log.w("octo", "open with: ${ex.message}")
        invoke.reject("Cannot open this file in another app")
      }
    }
  }

  override fun onStop(activity: AppCompatActivity) {
    visible = false
  }

  // Back in Octo, from the other app or a cancelled choice: the decrypted copy is not needed any
  // more. An app that still has it open reads on; it is off the disk once that app closes it.
  // A copy still being made is not touched: it was not handed over yet.
  override fun onResume(activity: AppCompatActivity) {
    visible = true
    if (!handed) return
    handed = false
    copies().deleteRecursively()
  }

  private fun copies() = File(activity.cacheDir, "open")
}
