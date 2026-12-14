package com.globetune.radio

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.graphics.drawable.Icon
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.media.MediaMetadata
import android.media.session.MediaSession
import android.media.session.PlaybackState
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper

/**
 * Media foreground service: keeps GlobeTune (and its Wi-Fi/audio) alive
 * while the screen is off or the app is backgrounded (Doze/OEM battery
 * savers otherwise suspend the network and the radio disconnects), and
 * publishes a MediaSession so system media controls — notification
 * shade, lock screen, and OEM surfaces such as OnePlus music island —
 * show Prev/Next seek and play/pause. All actions forward into Rust via
 * the native* JNI callbacks declared in MainActivity.
 */
class GlobeTuneService : Service() {
  companion object {
    const val ACTION_START = "com.globetune.radio.action.START"
    const val ACTION_UPDATE = "com.globetune.radio.action.UPDATE"
    const val ACTION_PREV = "com.globetune.radio.action.PREV"
    const val ACTION_NEXT = "com.globetune.radio.action.NEXT"
    const val ACTION_TOGGLE = "com.globetune.radio.action.TOGGLE"
    const val ACTION_STOP = "com.globetune.radio.action.STOP"
    private const val CHANNEL_ID = "radio_playback"
    private const val NOTIFICATION_ID = 1

    // @JvmField so Rust JNI can read it as a static field on this class.
    @JvmField @Volatile var instance: GlobeTuneService? = null
  }

  private var session: MediaSession? = null
  private var focusRequest: AudioFocusRequest? = null
  private var title: String = "GlobeTune"
  private var text: String = "SDR radio"
  @Volatile private var ducked: Boolean = false
  @Volatile private var isForeground: Boolean = false

  private val focusListener = AudioManager.OnAudioFocusChangeListener { change ->
    when (change) {
      AudioManager.AUDIOFOCUS_GAIN -> {
        ducked = false
        spawnNative { MainActivity.nativeAudioFocusChanged(change) }
        refreshPlaybackUi()
      }
      AudioManager.AUDIOFOCUS_LOSS_TRANSIENT,
      AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> {
        ducked = true
        spawnNative { MainActivity.nativeAudioFocusChanged(change) }
        refreshPlaybackUi()
      }
      AudioManager.AUDIOFOCUS_LOSS -> {
        spawnNative { MainActivity.nativeDisconnect() }
      }
    }
  }

  override fun onCreate() {
    super.onCreate()
    instance = this
    val nm = getSystemService(NotificationManager::class.java)
    nm.createNotificationChannel(
      NotificationChannel(CHANNEL_ID, "Radio playback", NotificationManager.IMPORTANCE_LOW).apply {
        setShowBadge(false)
      }
    )
    val ms = MediaSession(this, "GlobeTuneRadio")
    ms.setCallback(
      object : MediaSession.Callback() {
        override fun onPlay() {
          setDucked(false)
        }
        override fun onPause() {
          setDucked(true)
        }
        override fun onSkipToNext() {
          spawnNative { MainActivity.nativeSeek(true) }
        }
        override fun onSkipToPrevious() {
          spawnNative { MainActivity.nativeSeek(false) }
        }
        override fun onStop() {
          stopFromMediaButton()
        }
      },
      Handler(Looper.getMainLooper())
    )
    ms.isActive = true
    session = ms
  }

  override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
    when (intent?.action) {
      ACTION_STOP -> {
        spawnNative { MainActivity.nativeDisconnect() }
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
        return START_NOT_STICKY
      }
      ACTION_PREV -> spawnNative { MainActivity.nativeSeek(false) }
      ACTION_NEXT -> spawnNative { MainActivity.nativeSeek(true) }
      ACTION_TOGGLE -> setDucked(!ducked)
      ACTION_UPDATE -> {
        intent.getStringExtra("title")?.let { title = it }
        intent.getStringExtra("text")?.let { text = it }
        if (!isForeground) {
          // Started via startService (e.g. metadata update after the
          // system stopped a previous instance): go foreground properly.
          startForegroundCompat(buildNotification())
        }
        refreshPlaybackUi()
      }
      else -> {
        intent?.getStringExtra("title")?.let { title = it }
        intent?.getStringExtra("text")?.let { text = it }
        requestAudioFocusIfNeeded()
        startForegroundCompat(buildNotification())
        refreshPlaybackUi()
      }
    }
    return START_NOT_STICKY
  }

  override fun onDestroy() {
    instance = null
    focusRequest?.let { getSystemService(AudioManager::class.java).abandonAudioFocusRequest(it) }
    focusRequest = null
    session?.isActive = false
    session?.release()
    session = null
    super.onDestroy()
  }

  override fun onBind(intent: Intent?): IBinder? = null

  /** Called from Rust (via JNI) whenever station/frequency changes. */
  @Synchronized
  fun updateMetadata(newTitle: String, newText: String) {
    title = newTitle
    text = newText
    refreshPlaybackUi()
  }

  private fun setDucked(value: Boolean) {
    if (ducked == value && value) {
      // already ducked/paused: nothing to do
    }
    ducked = value
    val change =
      if (value) AudioManager.AUDIOFOCUS_LOSS_TRANSIENT else AudioManager.AUDIOFOCUS_GAIN
    spawnNative { MainActivity.nativeAudioFocusChanged(change) }
    refreshPlaybackUi()
  }

  private fun stopFromMediaButton() {
    spawnNative { MainActivity.nativeDisconnect() }
    stopForeground(STOP_FOREGROUND_REMOVE)
    stopSelf()
  }

  private fun spawnNative(block: () -> Unit) {
    Thread {
      try {
        block()
      } catch (_: Throwable) {
        // Native bridge unavailable (e.g. unit context); ignore.
      }
    }.start()
  }

  private fun requestAudioFocusIfNeeded() {
    if (focusRequest != null) return
    val am = getSystemService(AudioManager::class.java)
    val request =
      AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
        .setAudioAttributes(
          AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_MEDIA)
            .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
            .build()
        )
        .setOnAudioFocusChangeListener(focusListener)
        .setWillPauseWhenDucked(true)
        .build()
    focusRequest = request
    val result = am.requestAudioFocus(request)
    if (result != AudioManager.AUDIOFOCUS_REQUEST_GRANTED) {
      // Delayed/failed (e.g. a call is active): stay ducked/paused until
      // the listener reports AUDIOFOCUS_GAIN.
      ducked = true
      spawnNative {
        MainActivity.nativeAudioFocusChanged(AudioManager.AUDIOFOCUS_LOSS_TRANSIENT)
      }
    }
  }

  private fun refreshPlaybackUi() {
    val playing = !ducked
    session?.setMetadata(
      MediaMetadata.Builder()
        .putString(MediaMetadata.METADATA_KEY_TITLE, title)
        .putString(MediaMetadata.METADATA_KEY_DISPLAY_TITLE, title)
        .putString(MediaMetadata.METADATA_KEY_ARTIST, text)
        .build()
    )
    session?.setPlaybackState(
      PlaybackState.Builder()
        .setActions(
          PlaybackState.ACTION_PLAY or
            PlaybackState.ACTION_PAUSE or
            PlaybackState.ACTION_SKIP_TO_NEXT or
            PlaybackState.ACTION_SKIP_TO_PREVIOUS or
            PlaybackState.ACTION_STOP
        )
        .setState(
          if (playing) PlaybackState.STATE_PLAYING else PlaybackState.STATE_PAUSED,
          PlaybackState.PLAYBACK_POSITION_UNKNOWN,
          if (playing) 1.0f else 0.0f
        )
        .build()
    )
    getSystemService(NotificationManager::class.java).notify(NOTIFICATION_ID, buildNotification())
  }

  private fun startForegroundCompat(notification: Notification) {
    isForeground = true
    if (Build.VERSION.SDK_INT >= 29) {
      startForeground(
        NOTIFICATION_ID,
        notification,
        ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK
      )
    } else {
      startForeground(NOTIFICATION_ID, notification)
    }
  }

  private fun servicePendingIntent(action: String, requestCode: Int): PendingIntent {
    val intent = Intent(this, GlobeTuneService::class.java).setAction(action)
    return PendingIntent.getService(
      this,
      requestCode,
      intent,
      PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
    )
  }

  private fun buildNotification(): Notification {
    val openIntent =
      Intent(this, MainActivity::class.java).addFlags(
        Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP
      )
    val openPending = PendingIntent.getActivity(
      this,
      0,
      openIntent,
      PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
    )
    val smallIcon =
      try {
        Icon.createWithResource(this, R.mipmap.ic_launcher)
      } catch (_: Throwable) {
        Icon.createWithResource(this, android.R.drawable.ic_media_play)
      }
    val toggleIcon =
      if (ducked) android.R.drawable.ic_media_play else android.R.drawable.ic_media_pause
    val toggleLabel = if (ducked) "Play" else "Pause"
    return Notification.Builder(this, CHANNEL_ID)
      .setSmallIcon(smallIcon)
      .setContentTitle(title)
      .setContentText(text)
      .setContentIntent(openPending)
      .setOngoing(true)
      .setOnlyAlertOnce(true)
      .setVisibility(Notification.VISIBILITY_PUBLIC)
      .setStyle(
        Notification.MediaStyle()
          .setMediaSession(session?.sessionToken)
          .setShowActionsInCompactView(0, 1, 2)
      )
      .addAction(
        Notification.Action.Builder(
          android.R.drawable.ic_media_previous,
          "Prev",
          servicePendingIntent(ACTION_PREV, 1)
        ).build()
      )
      .addAction(
        Notification.Action.Builder(
          toggleIcon,
          toggleLabel,
          servicePendingIntent(ACTION_TOGGLE, 2)
        ).build()
      )
      .addAction(
        Notification.Action.Builder(
          android.R.drawable.ic_media_next,
          "Next",
          servicePendingIntent(ACTION_NEXT, 3)
        ).build()
      )
      .addAction(
        Notification.Action.Builder(
          android.R.drawable.ic_delete,
          "Stop",
          servicePendingIntent(ACTION_STOP, 4)
        ).build()
      )
      .build()
  }
}
