mod android_volume;
mod audio;
mod fm;
mod models;
mod persistence;
mod radio;
mod rtl_tcp;
mod spyserver;

use models::{
    AppState, ConnectionStatus, RadioSignalStatus, SeekDirection, SeekStatus, Station,
    TunerProfile,
};
use radio::RadioEngine;
use tauri::Manager;

#[tauri::command]
fn get_app_state(engine: tauri::State<'_, RadioEngine>) -> AppState {
    engine.app_state()
}

#[tauri::command]
fn create_tuner(engine: tauri::State<'_, RadioEngine>, name: String) -> Result<AppState, String> {
    engine.create_tuner(&name)
}

#[tauri::command]
fn save_tuner(
    engine: tauri::State<'_, RadioEngine>,
    tuner: TunerProfile,
) -> Result<AppState, String> {
    engine.save_tuner(tuner)
}

#[tauri::command]
fn delete_tuner(
    engine: tauri::State<'_, RadioEngine>,
    tuner_id: String,
) -> Result<AppState, String> {
    engine.delete_tuner(&tuner_id)
}

#[tauri::command]
fn select_tuner(
    engine: tauri::State<'_, RadioEngine>,
    tuner_id: String,
) -> Result<AppState, String> {
    engine.select_tuner(&tuner_id)
}

#[tauri::command]
fn set_frequency(
    engine: tauri::State<'_, RadioEngine>,
    tuner_id: String,
    frequency_hz: u32,
) -> Result<AppState, String> {
    engine.set_frequency(&tuner_id, frequency_hz)
}

#[tauri::command]
fn set_volume(
    engine: tauri::State<'_, RadioEngine>,
    tuner_id: String,
    volume: f32,
) -> Result<AppState, String> {
    engine.set_volume(&tuner_id, volume)
}

#[tauri::command]
fn set_rtl_agc(
    engine: tauri::State<'_, RadioEngine>,
    tuner_id: String,
    enabled: bool,
) -> Result<AppState, String> {
    engine.set_rtl_agc(&tuner_id, enabled)
}

#[tauri::command]
fn set_tuner_agc(
    engine: tauri::State<'_, RadioEngine>,
    tuner_id: String,
    enabled: bool,
) -> Result<AppState, String> {
    engine.set_tuner_agc(&tuner_id, enabled)
}

#[tauri::command]
fn save_station(
    engine: tauri::State<'_, RadioEngine>,
    tuner_id: String,
    station: Station,
) -> Result<AppState, String> {
    engine.save_station(&tuner_id, station)
}

#[tauri::command]
fn delete_station(
    engine: tauri::State<'_, RadioEngine>,
    tuner_id: String,
    station_id: String,
) -> Result<AppState, String> {
    engine.delete_station(&tuner_id, &station_id)
}

#[tauri::command]
fn select_station(
    engine: tauri::State<'_, RadioEngine>,
    tuner_id: String,
    station_id: String,
) -> Result<AppState, String> {
    engine.select_station(&tuner_id, &station_id)
}

#[tauri::command(async)]
fn connect(
    engine: tauri::State<'_, RadioEngine>,
    tuner_id: String,
) -> Result<ConnectionStatus, String> {
    engine.connect(&tuner_id)
}

#[tauri::command]
fn disconnect(engine: tauri::State<'_, RadioEngine>) -> ConnectionStatus {
    engine.disconnect()
}

#[tauri::command]
fn connection_status(engine: tauri::State<'_, RadioEngine>) -> ConnectionStatus {
    engine.connection_status()
}

#[tauri::command]
fn get_system_volume() -> Option<f32> {
    android_volume::get_system_volume()
}

#[tauri::command]
fn radio_status(engine: tauri::State<'_, RadioEngine>) -> RadioSignalStatus {
    engine.signal_status()
}

/// Blocking scan: resolves with the updated state when a station is
/// latched (or the scan is cancelled), or an error if none is found.
#[tauri::command(async)]
fn seek(
    engine: tauri::State<'_, RadioEngine>,
    tuner_id: String,
    direction: SeekDirection,
) -> Result<AppState, String> {
    engine.seek(&tuner_id, direction)
}

#[tauri::command]
fn seek_status(engine: tauri::State<'_, RadioEngine>) -> SeekStatus {
    engine.seek_status()
}

#[tauri::command]
fn cancel_seek(engine: tauri::State<'_, RadioEngine>) {
    engine.cancel_seek();
}

/// Opens the system app-details page (battery/background-usage toggles)
/// so users on aggressive OEM battery savers (e.g. OnePlus) can exempt
/// GlobeTune. No-op off Android.
#[tauri::command]
fn open_battery_settings() {
    crate::android_volume::open_battery_settings();
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let app_data_dir = app
                .path()
                .app_data_dir()
                .map_err(|error| format!("Could not locate app data directory: {error}"))?;
            app.manage(RadioEngine::new(app_data_dir));
            // Expose the engine to Android media-service JNI callbacks
            // (notification/lock-screen buttons, audio focus).
            radio::register_engine(&app.state::<RadioEngine>());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_app_state,
            create_tuner,
            save_tuner,
            delete_tuner,
            select_tuner,
            set_frequency,
            set_volume,
            set_rtl_agc,
            set_tuner_agc,
            save_station,
            delete_station,
            select_station,
            connect,
            disconnect,
            connection_status,
            get_system_volume,
            radio_status,
            seek,
            seek_status,
            cancel_seek,
            open_battery_settings
        ])
        .run(tauri::generate_context!())
        .expect("error while running GlobeTune");
}
