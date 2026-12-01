package io.github.davo.davusic

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.media.MediaMetadata
import android.media.session.MediaSession
import android.media.session.PlaybackState
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import java.net.HttpURLConnection
import java.net.URL
import java.util.concurrent.Executors
import org.json.JSONObject

/**
 * Estado de reproducción que la interfaz (WebView) comparte con Android.
 *
 * Davusic decide la cola y la reproducción en la interfaz; Android necesita saberlo
 * para la notificación multimedia, la pantalla de bloqueo, los botones de los
 * auriculares y Bluetooth, el foco de audio (otra app que empieza a sonar, una
 * llamada) y los auriculares desconectados. Las órdenes del sistema vuelven a la
 * interfaz con [actionListener].
 */
object DavusicMedia {
  private const val TAG = "DavusicMedia"

  data class NowPlaying(
    val title: String,
    val artist: String,
    val album: String,
    val durationMs: Long,
    val positionMs: Long,
    val playing: Boolean,
    val artwork: String,
  )

  private val main = Handler(Looper.getMainLooper())
  private val artworkLoader = Executors.newSingleThreadExecutor()

  @Volatile var current: NowPlaying? = null
    private set
  @Volatile var artworkBitmap: Bitmap? = null
    private set
  private var artworkKey = ""

  private var appContext: Context? = null
  private var session: MediaSession? = null

  /** Reenvía a la interfaz una orden (`play`, `pause`, `next`, `seek`…). */
  @Volatile var actionListener: ((String, Double?) -> Unit)? = null

  // ---------- foco de audio ----------

  private var focusRequest: AudioFocusRequest? = null
  private var hasFocus = false
  private var resumeOnFocusGain = false
  private var noisyRegistered = false

  private val focusListener = AudioManager.OnAudioFocusChangeListener { change ->
    main.post {
      when (change) {
        AudioManager.AUDIOFOCUS_LOSS -> {
          // Otra app de música o vídeo empezó a sonar: se pausa sin volver solo.
          hasFocus = false
          resumeOnFocusGain = false
          if (current?.playing == true) dispatch("pause")
        }
        AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> {
          // Llamada, asistente, alarma: pausa y se reanuda al terminar.
          if (current?.playing == true) {
            resumeOnFocusGain = true
            dispatch("pause")
          }
        }
        AudioManager.AUDIOFOCUS_GAIN -> {
          hasFocus = true
          if (resumeOnFocusGain) {
            resumeOnFocusGain = false
            dispatch("play")
          }
        }
        // AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK: Android baja el volumen solo.
      }
    }
  }

  private val noisyReceiver = object : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
      // Auriculares desconectados: pausar en vez de seguir por el altavoz.
      if (intent.action == AudioManager.ACTION_AUDIO_BECOMING_NOISY && current?.playing == true) {
        dispatch("pause")
      }
    }
  }

  private fun audioManager(context: Context): AudioManager =
    context.getSystemService(Context.AUDIO_SERVICE) as AudioManager

  private fun requestFocus(context: Context) {
    if (hasFocus) return
    val request = focusRequest ?: AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
      .setAudioAttributes(
        AudioAttributes.Builder()
          .setUsage(AudioAttributes.USAGE_MEDIA)
          .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
          .build()
      )
      .setWillPauseWhenDucked(false)
      .setOnAudioFocusChangeListener(focusListener, main)
      .build()
      .also { focusRequest = it }
    hasFocus = audioManager(context).requestAudioFocus(request) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED
  }

  private fun abandonFocus(context: Context) {
    focusRequest?.let { audioManager(context).abandonAudioFocusRequest(it) }
    hasFocus = false
    resumeOnFocusGain = false
  }

  private fun setNoisyReceiver(context: Context, enabled: Boolean) {
    if (enabled == noisyRegistered) return
    try {
      if (enabled) {
        val filter = IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
          context.registerReceiver(noisyReceiver, filter, Context.RECEIVER_NOT_EXPORTED)
        } else {
          context.registerReceiver(noisyReceiver, filter)
        }
      } else {
        context.unregisterReceiver(noisyReceiver)
      }
      noisyRegistered = enabled
    } catch (error: Exception) {
      Log.w(TAG, "No se pudo vigilar la salida de audio", error)
    }
  }

  // ---------- sesión multimedia ----------

  fun session(): MediaSession? = session

  private fun ensureSession(context: Context): MediaSession {
    session?.let { return it }
    val created = MediaSession(context, "Davusic")
    created.setCallback(
      object : MediaSession.Callback() {
        override fun onPlay() = dispatch("play")
        override fun onPause() = dispatch("pause")
        override fun onSkipToNext() = dispatch("next")
        override fun onSkipToPrevious() = dispatch("previous")
        override fun onStop() = dispatch("pause")
        override fun onSeekTo(pos: Long) = dispatch("seek", pos / 1000.0)
      },
      main,
    )
    session = created
    return created
  }

  /** Orden del sistema hacia la interfaz (siempre en el hilo principal). */
  fun dispatch(action: String, value: Double? = null) {
    main.post {
      val listener = actionListener
      if (listener != null) {
        listener(action, value)
      } else {
        // La interfaz no está abierta (Android cerró la ventana): se abre Davusic.
        appContext?.let { context ->
          val launch = context.packageManager.getLaunchIntentForPackage(context.packageName)
          launch?.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
          if (launch != null) context.startActivity(launch)
        }
      }
    }
  }

  /** Estado enviado por la interfaz en JSON (ver `syncAndroidMedia` en app.js). */
  fun update(context: Context, json: String) {
    val data = try {
      JSONObject(json)
    } catch (error: Exception) {
      Log.w(TAG, "Estado de reproducción no válido", error)
      return
    }
    val next = NowPlaying(
      title = data.optString("title").ifBlank { "Davusic" },
      artist = data.optString("artist"),
      album = data.optString("album"),
      durationMs = (data.optDouble("duration", 0.0).coerceAtLeast(0.0) * 1000).toLong(),
      positionMs = (data.optDouble("position", 0.0).coerceAtLeast(0.0) * 1000).toLong(),
      playing = data.optBoolean("playing"),
      artwork = data.optString("artwork"),
    )
    main.post { applyState(context.applicationContext, next) }
  }

  fun clear(context: Context) {
    main.post {
      val app = context.applicationContext
      current = null
      artworkKey = ""
      artworkBitmap = null
      setNoisyReceiver(app, false)
      abandonFocus(app)
      session?.let {
        it.isActive = false
        it.release()
      }
      session = null
      PlaybackService.stop(app)
    }
  }

  private fun applyState(context: Context, next: NowPlaying) {
    appContext = context
    val previous = current
    current = next
    val media = ensureSession(context)
    if (next.artwork != artworkKey) {
      artworkKey = next.artwork
      artworkBitmap = null
      loadArtwork(context, next.artwork)
    }
    if (previous == null || previous.title != next.title || previous.artist != next.artist ||
      previous.album != next.album || previous.durationMs != next.durationMs || previous.artwork != next.artwork
    ) {
      media.setMetadata(metadata(next))
    }
    media.setPlaybackState(playbackState(next))
    media.isActive = true
    if (next.playing) {
      requestFocus(context)
      setNoisyReceiver(context, true)
    } else {
      setNoisyReceiver(context, false)
    }
    PlaybackService.update(context, next.playing)
  }

  private fun metadata(now: NowPlaying): MediaMetadata {
    val builder = MediaMetadata.Builder()
      .putString(MediaMetadata.METADATA_KEY_TITLE, now.title)
      .putString(MediaMetadata.METADATA_KEY_ARTIST, now.artist)
      .putString(MediaMetadata.METADATA_KEY_ALBUM, now.album)
      .putLong(MediaMetadata.METADATA_KEY_DURATION, now.durationMs)
    artworkBitmap?.let { builder.putBitmap(MediaMetadata.METADATA_KEY_ALBUM_ART, it) }
    return builder.build()
  }

  private fun playbackState(now: NowPlaying): PlaybackState =
    PlaybackState.Builder()
      .setActions(
        PlaybackState.ACTION_PLAY or PlaybackState.ACTION_PAUSE or PlaybackState.ACTION_PLAY_PAUSE or
          PlaybackState.ACTION_SKIP_TO_NEXT or PlaybackState.ACTION_SKIP_TO_PREVIOUS or
          PlaybackState.ACTION_SEEK_TO or PlaybackState.ACTION_STOP
      )
      .setState(
        if (now.playing) PlaybackState.STATE_PLAYING else PlaybackState.STATE_PAUSED,
        now.positionMs,
        if (now.playing) 1f else 0f,
        SystemClock.elapsedRealtime(),
      )
      .build()

  /** Carátula remota (YouTube, Spotify) en segundo plano, reducida a ~512 px. */
  private fun loadArtwork(context: Context, url: String) {
    if (!(url.startsWith("https://") || url.startsWith("http://"))) return
    artworkLoader.execute {
      val bitmap = try {
        val connection = URL(url).openConnection() as HttpURLConnection
        connection.connectTimeout = 8000
        connection.readTimeout = 8000
        try {
          val bytes = connection.inputStream.use { it.readBytes() }
          val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
          BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
          var sample = 1
          while (bounds.outWidth / (sample * 2) >= 512 && bounds.outHeight / (sample * 2) >= 512) sample *= 2
          BitmapFactory.decodeByteArray(bytes, 0, bytes.size, BitmapFactory.Options().apply { inSampleSize = sample })
        } finally {
          connection.disconnect()
        }
      } catch (error: Exception) {
        Log.w(TAG, "No se pudo cargar la carátula", error)
        null
      }
      main.post {
        val now = current
        if (bitmap != null && now != null && now.artwork == url) {
          artworkBitmap = bitmap
          session?.setMetadata(metadata(now))
          PlaybackService.update(context, now.playing)
        }
      }
    }
  }
}
