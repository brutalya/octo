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
  // The user went to the other app since a file was opened.
  private var left = false

  @Command
  fun open(invoke: Invoke) {
    val a = invoke.parseArgs(OpenArgs::class.java)
    activity.runOnUiThread {
      try {
        val file = File(a.path)
        val uri = FileProvider.getUriForFile(activity, activity.packageName + ".open", file)
        val ext = file.extension.lowercase(Locale.ROOT)
        val type = MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext)
        val view = Intent(Intent.ACTION_VIEW)
          .setDataAndType(uri, type ?: "*/*")
          .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        left = false
        activity.startActivity(if (a.choose) Intent.createChooser(view, null) else view)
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
    left = true
  }

  // Back in Octo: the decrypted copy is not needed any more. An app that still has it open
  // reads on; it is only gone from the disk once that app closes it.
  override fun onResume(activity: AppCompatActivity) {
    if (!left) return
    left = false
    File(activity.cacheDir, "open").deleteRecursively()
  }
}
