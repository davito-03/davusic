package io.github.davo.davusic

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.graphics.drawable.Icon
import android.os.Build
import android.os.IBinder
import android.util.Log

/**
 * Servicio en primer plano mientras suena música: Android no cierra Davusic en
 * segundo plano y muestra la notificación multimedia (panel de notificaciones,
 * pantalla de bloqueo, relojes). En pausa deja de estar en primer plano y la
 * notificación se puede descartar.
 */
class PlaybackService : Service() {
  companion object {
    private const val TAG = "DavusicPlayback"
    private const val CHANNEL_ID = "playback"
    private const val NOTIFICATION_ID = 3420
    private const val ACTION_PLAY_PAUSE = "io.github.davo.davusic.action.PLAY_PAUSE"
    private const val ACTION_NEXT = "io.github.davo.davusic.action.NEXT"
    private const val ACTION_PREVIOUS = "io.github.davo.davusic.action.PREVIOUS"
    private const val ACTION_DISMISS = "io.github.davo.davusic.action.DISMISS"

    @Volatile private var instance: PlaybackService? = null

    /** Muestra o actualiza la notificación; se llama desde el hilo principal. */
    fun update(context: Context, playing: Boolean) {
      val service = instance
      if (service != null) {
        service.refresh(playing)
        return
      }
      // En pausa y sin notificación no hay nada que mostrar.
      if (!playing) return
      try {
        context.startForegroundService(Intent(context, PlaybackService::class.java))
      } catch (error: Exception) {
        // Android 12+ puede impedirlo desde segundo plano: la música sigue sonando
        // y la notificación aparece con la siguiente orden desde la app.
        Log.w(TAG, "No se pudo iniciar el servicio de reproducción", error)
      }
    }

    fun stop(context: Context) {
      instance?.let {
        it.removeNotification()
        it.stopSelf()
      } ?: context.stopService(Intent(context, PlaybackService::class.java))
    }
  }

  private var foreground = false

  private val notifications: NotificationManager
    get() = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager

  override fun onBind(intent: Intent?): IBinder? = null

  override fun onCreate() {
    super.onCreate()
    val channel = NotificationChannel(CHANNEL_ID, "Reproducción", NotificationManager.IMPORTANCE_LOW).apply {
      description = "Controles de la canción que está sonando"
      setShowBadge(false)
      lockscreenVisibility = Notification.VISIBILITY_PUBLIC
    }
    notifications.createNotificationChannel(channel)
  }

  override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
    instance = this
    when (intent?.action) {
      ACTION_PLAY_PAUSE -> DavusicMedia.dispatch(if (DavusicMedia.current?.playing == true) "pause" else "play")
      ACTION_NEXT -> DavusicMedia.dispatch("next")
      ACTION_PREVIOUS -> DavusicMedia.dispatch("previous")
      ACTION_DISMISS -> {
        removeNotification()
        stopSelf()
        return START_NOT_STICKY
      }
    }
    if (DavusicMedia.current == null) {
      // Tras `startForegroundService` Android exige pasar a primer plano aunque ya
      // no quede nada que mostrar (la interfaz vació la cola entretanto).
      startInForeground(placeholder())
      removeNotification()
      stopSelf()
      return START_NOT_STICKY
    }
    // Tras `startForegroundService` hay que pasar a primer plano enseguida.
    refresh(DavusicMedia.current?.playing ?: true)
    return START_NOT_STICKY
  }

  /**
   * Al quitar Davusic de recientes se cierra entero, como antes: la cola vive en la
   * interfaz y sin ella la música se quedaría sonando sin poder avanzar.
   */
  override fun onTaskRemoved(rootIntent: Intent?) {
    removeNotification()
    stopSelf()
    super.onTaskRemoved(rootIntent)
    android.os.Process.killProcess(android.os.Process.myPid())
  }

  override fun onDestroy() {
    if (instance === this) instance = null
    super.onDestroy()
  }

  private fun startInForeground(notification: Notification): Boolean =
    try {
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
        startForeground(NOTIFICATION_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK)
      } else {
        startForeground(NOTIFICATION_ID, notification)
      }
      foreground = true
      true
    } catch (error: Exception) {
      Log.w(TAG, "No se pudo pasar a primer plano", error)
      false
    }

  private fun placeholder(): Notification =
    Notification.Builder(this, CHANNEL_ID)
      .setSmallIcon(R.drawable.ic_stat_davusic)
      .setContentTitle("Davusic")
      .build()

  fun refresh(playing: Boolean) {
    val notification = build(playing) ?: return
    if (playing) {
      if (!startInForeground(notification)) {
        notifications.notify(NOTIFICATION_ID, notification)
      }
    } else {
      if (foreground) {
        stopForeground(Service.STOP_FOREGROUND_DETACH)
        foreground = false
      }
      notifications.notify(NOTIFICATION_ID, notification)
    }
  }

  fun removeNotification() {
    if (foreground) {
      stopForeground(Service.STOP_FOREGROUND_REMOVE)
      foreground = false
    }
    notifications.cancel(NOTIFICATION_ID)
  }

  private fun serviceIntent(action: String, code: Int): PendingIntent =
    PendingIntent.getService(
      this,
      code,
      Intent(this, PlaybackService::class.java).setAction(action),
      PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )

  private fun action(icon: Int, title: String, intent: PendingIntent): Notification.Action =
    Notification.Action.Builder(Icon.createWithResource(this, icon), title, intent).build()

  private fun build(playing: Boolean): Notification? {
    val now = DavusicMedia.current ?: return null
    val open = packageManager.getLaunchIntentForPackage(packageName)?.let {
      it.addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP)
      PendingIntent.getActivity(this, 0, it, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
    }
    val style = Notification.MediaStyle().setShowActionsInCompactView(0, 1, 2)
    DavusicMedia.session()?.let { style.setMediaSession(it.sessionToken) }
    val builder = Notification.Builder(this, CHANNEL_ID)
      .setSmallIcon(R.drawable.ic_stat_davusic)
      .setContentTitle(now.title)
      .setContentText(now.artist)
      .setSubText(now.album.ifBlank { null })
      .setLargeIcon(DavusicMedia.artworkBitmap)
      .setVisibility(Notification.VISIBILITY_PUBLIC)
      .setCategory(Notification.CATEGORY_TRANSPORT)
      .setShowWhen(false)
      .setOnlyAlertOnce(true)
      .setOngoing(playing)
      .setDeleteIntent(serviceIntent(ACTION_DISMISS, 4))
      .addAction(action(android.R.drawable.ic_media_previous, "Anterior", serviceIntent(ACTION_PREVIOUS, 1)))
      .addAction(
        if (playing) {
          action(android.R.drawable.ic_media_pause, "Pausar", serviceIntent(ACTION_PLAY_PAUSE, 2))
        } else {
          action(android.R.drawable.ic_media_play, "Reproducir", serviceIntent(ACTION_PLAY_PAUSE, 2))
        }
      )
      .addAction(action(android.R.drawable.ic_media_next, "Siguiente", serviceIntent(ACTION_NEXT, 3)))
      .setStyle(style)
    open?.let { builder.setContentIntent(it) }
    return builder.build()
  }
}
