package com.source_inc.gents

import android.os.Bundle
import android.system.Os
import android.webkit.WebView
import androidx.activity.OnBackPressedCallback
import androidx.activity.enableEdgeToEdge
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import java.io.File

class MainActivity : TauriActivity() {
  // The app keeps its own history, which the web view's can't answer for:
  // back asks the app first, and goes to the system only when the app has
  // nothing to close or undo (or its answer isn't a plain true).
  override val handleBackNavigation: Boolean = false

  override fun onWebViewCreate(webView: WebView) {
    onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
      override fun handleOnBackPressed() {
        webView.evaluateJavascript("window.__gentsBack ? window.__gentsBack() : false") { handled ->
          if (handled != "true") {
            isEnabled = false
            onBackPressedDispatcher.onBackPressed()
            isEnabled = true
          }
        }
      }
    })
  }

  override fun onCreate(savedInstanceState: Bundle?) {
    // Android gives an app no HOME. The app's own files folder stands in, set
    // before the native app starts, since it resolves its data paths from HOME
    // and XDG_DATA_HOME; the folder is right for every user and profile.
    val data = File(filesDir, ".local/share")
    if (data.isDirectory || data.mkdirs()) {
      Os.setenv("HOME", filesDir.absolutePath, true)
      Os.setenv("XDG_DATA_HOME", data.absolutePath, true)
    }
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)
    // Android draws edge to edge: keep the app clear of the status bar, the
    // gesture bar and the keyboard by padding its content by their insets.
    val content = findViewById<android.view.View>(android.R.id.content)
    ViewCompat.setOnApplyWindowInsetsListener(content) { view, insets ->
      val bars = insets.getInsets(
        WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout() or WindowInsetsCompat.Type.ime()
      )
      view.setPadding(bars.left, bars.top, bars.right, bars.bottom)
      WindowInsetsCompat.CONSUMED
    }
  }
}
