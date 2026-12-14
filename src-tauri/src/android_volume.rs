//! Bridge to Android's media volume (`AudioManager.STREAM_MUSIC`), the same
//! volume the hardware rockers control.
//!
//! `MainActivity` hands the application `Context` and the JVM to Rust once at
//! startup (see `initNativeContext` in `MainActivity.kt`). All calls go
//! through framework classes only, so no app-class loading is needed from
//! attached threads. On non-Android targets these functions are no-ops and
//! callers fall back to the app-internal audio gain.

#[allow(dead_code)]
const STREAM_MUSIC: i32 = 3;

#[cfg(target_os = "android")]
mod android {
    use std::sync::OnceLock;

    use jni::{
        JNIEnv, JavaVM,
        objects::{GlobalRef, JClass, JObject, JValue},
        sys::jint,
    };

    struct Bridge {
        vm: JavaVM,
        context: GlobalRef,
    }

    static BRIDGE: OnceLock<Bridge> = OnceLock::new();

    /// Called from `MainActivity.onCreate` with the application context.
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_globetune_radio_MainActivity_initNativeContext(
        env: JNIEnv,
        _this: JObject,
        context: JObject,
    ) {
        let Ok(vm) = env.get_java_vm() else {
            return;
        };
        let Ok(global) = env.new_global_ref(&context) else {
            return;
        };
        let _ = BRIDGE.set(Bridge {
            vm,
            context: global,
        });
    }

    fn with_context<R>(
        action: impl FnOnce(&mut JNIEnv, &JObject) -> Result<R, String>,
    ) -> Result<R, String> {
        let bridge = BRIDGE
            .get()
            .ok_or_else(|| "Android context bridge not initialised".to_string())?;
        let mut guard = bridge
            .vm
            .attach_current_thread()
            .map_err(|error| error.to_string())?;
        let env: &mut JNIEnv = &mut guard;
        let result = action(env, bridge.context.as_obj());
        if let Err(error) = &result {
            // CRITICAL ORDER: clear any pending Java exception BEFORE
            // making further JNI calls (including logging via FindClass).
            // ART aborts the process ("No pending exception expected")
            // on any JNI call made with an exception pending — this
            // crashed the app at seek latch when a lookup failed.
            let message = error.clone();
            let _ = env.exception_clear();
            log_error(env, &message);
        }
        result
    }

    fn log_error(env: &mut JNIEnv, message: &str) {
        let Ok(log_class) = env.find_class("android/util/Log") else {
            return;
        };
        let Ok(tag) = env.new_string("GlobeTuneMedia") else {
            return;
        };
        let Ok(text) = env.new_string(message) else {
            return;
        };
        let _ = env.call_static_method(
            &log_class,
            "e",
            "(Ljava/lang/String;Ljava/lang/String;)I",
            &[JValue::Object(&tag), JValue::Object(&text)],
        );
    }

    fn with_audio_manager<R>(
        action: impl FnOnce(&mut JNIEnv, &JObject) -> Result<R, String>,
    ) -> Result<R, String> {
        with_context(|env, context| {
            let service_name = env.new_string("audio").map_err(|error| error.to_string())?;
            let manager = env
                .call_method(
                    context,
                    "getSystemService",
                    "(Ljava/lang/String;)Ljava/lang/Object;",
                    &[JValue::Object(&service_name)],
                )
                .map_err(|error| error.to_string())?
                .l()
                .map_err(|error| error.to_string())?;
            action(env, &manager)
        })
    }

    fn stream_max(env: &mut JNIEnv, manager: &JObject) -> Result<jint, String> {
        env.call_method(
            manager,
            "getStreamMaxVolume",
            "(I)I",
            &[JValue::Int(super::STREAM_MUSIC)],
        )
        .map_err(|error| error.to_string())?
        .i()
        .map_err(|error| error.to_string())
    }

    pub(super) fn set(fraction: f32) -> bool {
        let fraction = if fraction.is_finite() {
            fraction.clamp(0.0, 1.0)
        } else {
            0.0
        };
        with_audio_manager(|env, manager| {
            let max = stream_max(env, manager)?;
            if max <= 0 {
                return Err("stream has no volume steps".to_string());
            }
            let index = (fraction * max as f32).round().clamp(0.0, max as f32) as jint;
            env.call_method(
                manager,
                "setStreamVolume",
                "(III)V",
                &[
                    JValue::Int(super::STREAM_MUSIC),
                    JValue::Int(index),
                    JValue::Int(0),
                ],
            )
            .map_err(|error| error.to_string())?;
            Ok(())
        })
        .is_ok()
    }

    pub(super) fn get() -> Option<f32> {
        with_audio_manager(|env, manager| {
            let max = stream_max(env, manager)?;
            if max <= 0 {
                return Err("stream has no volume steps".to_string());
            }
            let current = env
                .call_method(
                    manager,
                    "getStreamVolume",
                    "(I)I",
                    &[JValue::Int(super::STREAM_MUSIC)],
                )
                .map_err(|error| error.to_string())?
                .i()
                .map_err(|error| error.to_string())?;
            Ok((current as f32 / max as f32).clamp(0.0, 1.0))
        })
        .ok()
    }

    fn load_app_class<'local, 'ctx>(
        env: &mut JNIEnv<'local>,
        context: &JObject<'ctx>,
        name: &str,
    ) -> Result<JObject<'local>, String> {
        // SAFETY: `context` is backed by the process-lifetime BRIDGE
        // GlobalRef; extending the reference to the env frame lifetime
        // for this call cannot outlive the underlying object.
        let context: &JObject<'local> = unsafe { std::mem::transmute(context) };
        let loader = env
            .call_method(
                context,
                "getClassLoader",
                "()Ljava/lang/ClassLoader;",
                &[],
            )
            .map_err(|error| error.to_string())?
            .l()
            .map_err(|error| error.to_string())?;
        let name_string = env.new_string(name).map_err(|error| error.to_string())?;
        env.call_method(
            &loader,
            "loadClass",
            "(Ljava/lang/String;)Ljava/lang/Class;",
            &[JValue::Object(&name_string)],
        )
        .map_err(|error| error.to_string())?
        .l()
        .map_err(|error| error.to_string())
    }

    fn service_intent<'local, 'ctx>(
        env: &mut JNIEnv<'local>,
        context: &JObject<'ctx>,
        action: Option<&str>,
    ) -> Result<JObject<'local>, String> {
        // SAFETY: as in load_app_class — context is GlobalRef-backed.
        let context: &JObject<'local> = unsafe { std::mem::transmute(context) };
        let intent_class = env.find_class("android/content/Intent").map_err(|error| error.to_string())?;
        let service_class =
            load_app_class(env, context, "com.globetune.radio.GlobeTuneService")?;
        match action {
            Some(action) => {
                // No Intent(String, Context, Class) constructor exists;
                // build Intent(context, service) then setAction(...).
                let intent = env
                    .new_object(
                        &intent_class,
                        "(Landroid/content/Context;Ljava/lang/Class;)V",
                        &[JValue::Object(context), JValue::Object(&service_class)],
                    )
                    .map_err(|error| error.to_string())?;
                let action_string = env.new_string(action).map_err(|error| error.to_string())?;
                env.call_method(
                    &intent,
                    "setAction",
                    "(Ljava/lang/String;)Landroid/content/Intent;",
                    &[JValue::Object(&action_string)],
                )
                .map_err(|error| error.to_string())?;
                Ok(intent)
            }
            None => env
                .new_object(
                    &intent_class,
                    "(Landroid/content/Context;Ljava/lang/Class;)V",
                    &[JValue::Object(context), JValue::Object(&service_class)],
                )
                .map_err(|error| error.to_string()),
        }
    }

    fn put_extra(env: &mut JNIEnv, intent: &JObject, key: &str, value: &str) -> Result<(), String> {
        let key_string = env.new_string(key).map_err(|error| error.to_string())?;
        let value_string = env.new_string(value).map_err(|error| error.to_string())?;
        env.call_method(
            intent,
            "putExtra",
            "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;",
            &[JValue::Object(&key_string), JValue::Object(&value_string)],
        )
        .map_err(|error| error.to_string())?;
        Ok(())
    }

    static SERVICE_RUNNING: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    pub(super) fn start_radio_service(title: &str, text: &str) {
        let result = with_context(|env, context| {
            let intent = service_intent(env, context, Some("com.globetune.radio.action.START"))?;
            put_extra(env, &intent, "title", title)?;
            put_extra(env, &intent, "text", text)?;
            env.call_method(
                context,
                "startForegroundService",
                "(Landroid/content/Intent;)Landroid/content/ComponentName;",
                &[JValue::Object(&intent)],
            )
            .map_err(|error| error.to_string())?;
            Ok(())
        });
        SERVICE_RUNNING.store(result.is_ok(), std::sync::atomic::Ordering::Relaxed);
    }

    pub(super) fn stop_radio_service() {
        let _ = with_context(|env, context| {
            let intent = service_intent(env, context, None)?;
            env.call_method(
                context,
                "stopService",
                "(Landroid/content/Intent;)Z",
                &[JValue::Object(&intent)],
            )
            .map_err(|error| error.to_string())?;
            Ok(())
        });
        SERVICE_RUNNING.store(false, std::sync::atomic::Ordering::Relaxed);
    }

    pub(super) fn update_radio_metadata(title: &str, text: &str) {
        // Intent-based update (no static-field/method-name lookup, so R8
        // obfuscation cannot break it). Only sent while the service is
        // believed running; updates happen on user-initiated frequency
        // changes, i.e. while the app/QS interaction holds a temp
        // allowlist for background service starts.
        if !SERVICE_RUNNING.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let _ = with_context(|env, context| {
            let intent = service_intent(env, context, Some("com.globetune.radio.action.UPDATE"))?;
            put_extra(env, &intent, "title", title)?;
            put_extra(env, &intent, "text", text)?;
            env.call_method(
                context,
                "startService",
                "(Landroid/content/Intent;)Landroid/content/ComponentName;",
                &[JValue::Object(&intent)],
            )
            .map_err(|error| error.to_string())?;
            Ok(())
        });
    }

    pub(super) fn open_battery_settings() {
        let _ = with_context(|env, context| {
            let activity_class =
                JClass::from(load_app_class(env, context, "com.globetune.radio.MainActivity")?);
            env.call_static_method(
                &activity_class,
                "openBatterySettings",
                "(Landroid/content/Context;)V",
                &[JValue::Object(context)],
            )
            .map_err(|error| error.to_string())?;
            Ok(())
        });
    }
}

/// Sets the device media volume to `fraction` (0..1). Returns true when the
/// system volume was applied (Android with the bridge initialised).
pub fn set_system_volume(fraction: f32) -> bool {
    #[cfg(target_os = "android")]
    {
        android::set(fraction)
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = fraction;
        false
    }
}

/// Reads the device media volume as a fraction (0..1), or None when
/// unavailable on this platform.
pub fn get_system_volume() -> Option<f32> {
    #[cfg(target_os = "android")]
    {
        android::get()
    }
    #[cfg(not(target_os = "android"))]
    {
        None
    }
}

/// Starts the media foreground service (Android only; no-op elsewhere).
/// Called when a tuner connection succeeds, while the app is still in
/// the foreground (background foreground-service starts are restricted).
pub fn media_on_connected(title: &str, text: &str) {
    #[cfg(target_os = "android")]
    android::start_radio_service(title, text);
    #[cfg(not(target_os = "android"))]
    {
        let _ = (title, text);
    }
}

/// Stops the media foreground service (Android only; no-op elsewhere).
pub fn media_on_disconnected() {
    #[cfg(target_os = "android")]
    android::stop_radio_service();
}

/// Updates the foreground-service/media-session metadata (station text).
pub fn media_update_metadata(title: &str, text: &str) {
    #[cfg(target_os = "android")]
    android::update_radio_metadata(title, text);
    #[cfg(not(target_os = "android"))]
    {
        let _ = (title, text);
    }
}

/// Opens this app's system battery/background settings page (Android).
pub fn open_battery_settings() {
    #[cfg(target_os = "android")]
    android::open_battery_settings();
}
