package io.github.davo.davusic

import android.app.Activity
import android.webkit.JavascriptInterface
import android.webkit.WebView
import org.json.JSONObject

/**
 * Puente entre la interfaz de Davusic y Android (`window.DavusicAndroid`).
 *
 * La interfaz informa de la canción y del estado (`update`) y Android le devuelve
 * las órdenes de la notificación, la pantalla de bloqueo, los auriculares o el foco
 * de audio llamando a `window.__davusicNativeMedia({ action, position })`.
 */
class MediaBridge(private val activity: Activity, private val webView: WebView) {
  private val listener: (String, Double?) -> Unit = { action, value -> deliver(action, value) }

  fun attach() {
    DavusicMedia.actionListener = listener
  }

  fun detach() {
    if (DavusicMedia.actionListener === listener) DavusicMedia.actionListener = null
  }

  @JavascriptInterface
  fun update(json: String) {
    DavusicMedia.update(activity.applicationContext, json)
  }

  @JavascriptInterface
  fun clear() {
    DavusicMedia.clear(activity.applicationContext)
  }

  /** Botón «atrás» en la pantalla principal: Davusic pasa a segundo plano sin cerrarse. */
  @JavascriptInterface
  fun moveTaskToBack() {
    activity.runOnUiThread { activity.moveTaskToBack(true) }
  }

  private fun deliver(action: String, value: Double?) {
    val payload = JSONObject().put("action", action)
    if (value != null && !value.isNaN() && !value.isInfinite()) payload.put("position", value)
    val script = "window.__davusicNativeMedia && window.__davusicNativeMedia($payload)"
    webView.post { webView.evaluateJavascript(script, null) }
  }
}
