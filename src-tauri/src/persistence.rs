use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::models::AppState;

pub fn state_path(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join("globetune-radio.json")
}

pub fn load(app_data_dir: &Path) -> AppState {
    let path = state_path(app_data_dir);
    let Ok(contents) = fs::read_to_string(&path) else {
        return AppState::default();
    };

    match serde_json::from_str::<AppState>(&contents) {
        Ok(state) => state.normalize(),
        Err(error) => {
            eprintln!("Could not read GlobeTune settings: {error}; using defaults");
            let backup = path.with_extension("json.invalid");
            let _ = fs::copy(&path, backup);
            AppState::default()
        }
    }
}

pub fn save(app_data_dir: &Path, state: &AppState) -> Result<(), String> {
    let path = state_path(app_data_dir);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("Could not create settings directory: {error}"))?;
    }

    let contents = serde_json::to_string_pretty(state)
        .map_err(|error| format!("Could not encode settings: {error}"))?;
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, contents)
        .map_err(|error| format!("Could not write settings: {error}"))?;

    replace_file(&temporary, &path).map_err(|error| format!("Could not save settings: {error}"))?;
    Ok(())
}

fn replace_file(temporary: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        // MoveFileExW with MOVEFILE_REPLACE_EXISTING is not exposed by std.
        // A remove + rename fallback keeps updates working on Windows; the
        // temporary file always contains a complete JSON document.
        if destination.exists() {
            fs::remove_file(destination)?;
        }
    }
    fs::rename(temporary, destination)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_preserves_all_tuners_and_stations() {
        let dir = std::env::temp_dir().join(format!("globetune-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut state = AppState::default();
        let mut station = crate::models::Station::new("Local FM".into(), 98_500_000);
        station.id = "station-1".into();
        station.genre = "Public radio".into();
        station.location.city = "Springfield".into();
        station.favorite = true;
        state.tuners[0].stations.push(station);
        save(&dir, &state).unwrap();
        let loaded = load(&dir);
        assert_eq!(loaded, state.normalize());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_json_falls_back_to_defaults() {
        let dir = std::env::temp_dir().join(format!("globetune-invalid-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(state_path(&dir), "not json").unwrap();
        assert_eq!(load(&dir), AppState::default());
        let _ = fs::remove_dir_all(&dir);
    }
}
