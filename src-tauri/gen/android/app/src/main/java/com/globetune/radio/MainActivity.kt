package com.globetune.radio

import android.Manifest
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import androidx.activity.enableEdgeToEdge

class MainActivity : TauriActivity() {
  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)
    // Give Rust a Context so it can drive the device media volume via
    // AudioManager. Guarded: volume simply falls back to the app-internal
    // gain if the native bridge is unavailable.
    try {
      initNativeContext(applicationContext)
    } catch (_: Throwable) {
      // No-op: android_volume bridge stays uninitialised.
    }
    requestLocalNetworkPermissionIfNeeded()
    requestNotificationPermissionIfNeeded()
  }

  private fun requestNotificationPermissionIfNeeded() {
    // Android 13+ gates notifications behind a runtime permission. The
    // media foreground-service notification is exempt, but requesting
    // keeps behaviour consistent for updates.
    if (Build.VERSION.SDK_INT < 33) {
      return
    }
    if (checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) ==
      PackageManager.PERMISSION_GRANTED
    ) {
      return
    }
    requestPermissions(
      arrayOf(Manifest.permission.POST_NOTIFICATIONS),
      NOTIFICATION_REQUEST_CODE,
    )
  }

  private external fun initNativeContext(context: Context)

  private fun requestLocalNetworkPermissionIfNeeded() {
    // Android 17 (API 37) gates LAN sockets behind a runtime permission for
    // apps that target 37+. Older releases grant local access via INTERNET.
    if (Build.VERSION.SDK_INT < 37) {
      return
    }
    if (checkSelfPermission(Manifest.permission.ACCESS_LOCAL_NETWORK) ==
      PackageManager.PERMISSION_GRANTED
    ) {
      return
    }
    requestPermissions(
      arrayOf(Manifest.permission.ACCESS_LOCAL_NETWORK),
      LOCAL_NETWORK_REQUEST_CODE,
    )
  }

  companion object {
    private const val LOCAL_NETWORK_REQUEST_CODE = 0x4c4e
    private const val NOTIFICATION_REQUEST_CODE = 0x4d45

    // Media callbacks invoked by GlobeTuneService (notification actions,
    // lock-screen MediaSession buttons, audio-focus changes). Implemented
    // in Rust (radio.rs) against the live RadioEngine.
    @JvmStatic external fun nativeSeek(next: Boolean)
    @JvmStatic external fun nativeToggle()
    @JvmStatic external fun nativeDisconnect()
    @JvmStatic external fun nativeAudioFocusChanged(change: Int)

    /** Opens this app's details page (battery/background toggles). */
    @JvmStatic
    fun openBatterySettings(context: Context) {
      try {
        context.startActivity(
          Intent(
            Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
            Uri.parse("package:" + context.packageName)
          ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        )
      } catch (_: Throwable) {
        try {
          context.startActivity(
            Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS)
              .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
          )
        } catch (_: Throwable) {
          // Settings unavailable on this device flavour; ignore.
        }
      }
    }
  }
}
