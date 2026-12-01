package io.github.davo.davusic

import android.graphics.Color
import android.os.Bundle
import android.webkit.WebView
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge

class MainActivity : TauriActivity() {
  private var mediaBridge: MediaBridge? = null

  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge(
      statusBarStyle = SystemBarStyle.dark(Color.TRANSPARENT),
      navigationBarStyle = SystemBarStyle.dark(Color.TRANSPARENT),
    )
    super.onCreate(savedInstanceState)
  }

  // Se llama antes de cargar la interfaz, así `window.DavusicAndroid` ya existe
  // cuando arranca app.js (notificación multimedia y botón «atrás»).
  override fun onWebViewCreate(webView: WebView) {
    super.onWebViewCreate(webView)
    mediaBridge?.detach()
    val bridge = MediaBridge(this, webView)
    webView.addJavascriptInterface(bridge, "DavusicAndroid")
    bridge.attach()
    mediaBridge = bridge
  }

  override fun onDestroy() {
    mediaBridge?.detach()
    mediaBridge = null
    super.onDestroy()
  }
}
