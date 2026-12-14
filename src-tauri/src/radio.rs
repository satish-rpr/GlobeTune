use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::audio::AudioOutput;
use crate::models::*;
use crate::persistence;
use crate::rtl_tcp;
use crate::spyserver;

/// A live SDR-server session, whichever wire protocol the tuner profile uses.
pub enum AnySession {
    RtlTcp(rtl_tcp::SessionHandle),
    SpyServer(spyserver::SessionHandle),
}

impl AnySession {
    pub fn tuner_id(&self) -> &str {
        match self {
            Self::RtlTcp(session) => session.tuner_id(),
            Self::SpyServer(session) => session.tuner_id(),
        }
    }

    pub fn tuner_type(&self) -> u32 {
        match self {
            Self::RtlTcp(session) => session.tuner_type(),
            Self::SpyServer(session) => session.tuner_type(),
        }
    }

    pub fn tuner_gain_count(&self) -> u32 {
        match self {
            Self::RtlTcp(session) => session.tuner_gain_count(),
            Self::SpyServer(session) => session.tuner_gain_count(),
        }
    }

    pub fn iq_sample_rate_hz(&self) -> u32 {
        match self {
            Self::RtlTcp(_) => SAMPLE_RATE_HZ,
            Self::SpyServer(session) => session.iq_sample_rate_hz(),
        }
    }

    pub fn set_frequency(&self, frequency_hz: u32) -> Result<(), String> {
        match self {
            Self::RtlTcp(session) => session.set_frequency(frequency_hz),
            Self::SpyServer(session) => session.set_frequency(frequency_hz),
        }
    }

    pub fn set_rtl_agc(&self, enabled: bool) -> Result<(), String> {
        match self {
            Self::RtlTcp(session) => session.set_rtl_agc(enabled),
            Self::SpyServer(session) => session.set_rtl_agc(enabled),
        }
    }

    pub fn set_tuner_agc(&self, enabled: bool) -> Result<(), String> {
        match self {
            Self::RtlTcp(session) => session.set_tuner_agc(enabled),
            Self::SpyServer(session) => session.set_tuner_agc(enabled),
        }
    }

    pub fn disconnect(self) {
        match self {
            Self::RtlTcp(session) => session.disconnect(),
            Self::SpyServer(session) => session.disconnect(),
        }
    }
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Process-lifetime pointer to the managed RadioEngine, registered once
/// at app startup (lib.rs setup). Lets Android JNI media callbacks
/// (notification/lock-screen buttons, audio-focus changes from the
/// Kotlin foreground service) drive the same engine instance as the UI.
static ENGINE_PTR: OnceLock<usize> = OnceLock::new();

pub fn register_engine(engine: &RadioEngine) {
    let _ = ENGINE_PTR.set(engine as *const RadioEngine as usize);
}

#[allow(dead_code)] // used only by Android JNI callbacks
pub(crate) fn with_engine<R>(action: impl FnOnce(&RadioEngine) -> R) -> Option<R> {
    let &ptr = ENGINE_PTR.get()?;
    if ptr == 0 {
        return None;
    }
    // SAFETY: set exactly once during setup, before any callback can
    // fire; the engine lives in Tauri managed state until process exit.
    Some(action(unsafe { &*(ptr as *const RadioEngine) }))
}

pub struct RadioEngine {
    app_data_dir: PathBuf,
    state: Mutex<AppState>,
    session: Mutex<Option<AnySession>>,
    audio: Mutex<Option<AudioOutput>>,
    connection_status: Arc<Mutex<ConnectionStatus>>,
    signal_status: Arc<Mutex<RadioSignalStatus>>,
    seek_status: Arc<Mutex<SeekStatus>>,
    /// Bumped whenever user action (manual tune, disconnect, tuner switch,
    /// explicit cancel) invalidates a running seek scan.
    seek_generation: Arc<AtomicU64>,
}

impl RadioEngine {
    pub fn new(app_data_dir: PathBuf) -> Self {
        let state = persistence::load(&app_data_dir);
        Self {
            app_data_dir,
            state: Mutex::new(state),
            session: Mutex::new(None),
            audio: Mutex::new(None),
            connection_status: Arc::new(Mutex::new(ConnectionStatus::disconnected())),
            signal_status: Arc::new(Mutex::new(RadioSignalStatus::default())),
            seek_status: Arc::new(Mutex::new(SeekStatus::default())),
            seek_generation: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn app_state(&self) -> AppState {
        self.state.lock().expect("state lock poisoned").clone()
    }

    pub fn connection_status(&self) -> ConnectionStatus {
        self.connection_status
            .lock()
            .expect("status lock poisoned")
            .clone()
    }

    pub fn signal_status(&self) -> RadioSignalStatus {
        self.signal_status
            .lock()
            .expect("signal status lock poisoned")
            .clone()
    }

    fn clear_signal_status(&self) {
        *self
            .signal_status
            .lock()
            .expect("signal status lock poisoned") = RadioSignalStatus::default();
    }

    pub fn seek_status(&self) -> SeekStatus {
        self.seek_status
            .lock()
            .expect("seek status lock poisoned")
            .clone()
    }

    fn set_seek_status(&self, status: SeekStatus) {
        *self.seek_status.lock().expect("seek status lock poisoned") = status;
    }

    fn invalidate_seek(&self) {
        self.seek_generation.fetch_add(1, Ordering::SeqCst);
    }

    /// Returns whether a live session exists for `tuner_id`. If a session is
    /// held but the reader thread has already reported a stream error, the
    /// dead session and its (silent) audio output are torn down and the
    /// stored error is returned so callers fail instead of silently
    /// committing state against a dead stream.
    fn ensure_live_session(&self, tuner_id: &str) -> Result<bool, String> {
        let has_session = self
            .session
            .lock()
            .expect("session lock poisoned")
            .as_ref()
            .is_some_and(|session| session.tuner_id() == tuner_id);
        if !has_session {
            return Ok(false);
        }
        let status = self.connection_status();
        if status.state != ConnectionState::Error {
            return Ok(true);
        }
        let message = status.message.unwrap_or_else(|| {
            "SDR stream ended or read failed. Check the SDR server and tuner device."
                .to_string()
        });
        self.disconnect_internal();
        Err(message)
    }

    fn persist_snapshot(&self) -> Result<(), String> {
        let snapshot = self.app_state();
        persistence::save(&self.app_data_dir, &snapshot)
    }

    fn commit_state(&self, updated: AppState) -> Result<AppState, String> {
        *self.state.lock().expect("state lock poisoned") = updated.clone();
        self.persist_snapshot()?;
        Ok(updated)
    }

    fn find_tuner(&self, tuner_id: &str) -> Result<TunerProfile, String> {
        self.app_state()
            .tuners
            .into_iter()
            .find(|tuner| tuner.id == tuner_id)
            .ok_or_else(|| format!("Tuner '{tuner_id}' was not found"))
    }

    pub fn create_tuner(&self, name: &str) -> Result<AppState, String> {
        let name = validate_tuner_name(name)?;
        let id = generate_id("tuner");
        let profile = TunerProfile::new(id, name);
        let mut state = self.app_state();
        state.tuners.push(profile.clone());
        state.active_tuner_id = profile.id;
        self.commit_state(state)
    }

    pub fn save_tuner(&self, mut tuner: TunerProfile) -> Result<AppState, String> {
        tuner.name = validate_tuner_name(&tuner.name)?;
        tuner.host = validate_host(&tuner.host)?;
        tuner.port = validate_port(tuner.port)?;
        tuner.current_frequency_hz = snap_fm_frequency(tuner.current_frequency_hz);
        tuner.volume = if tuner.volume.is_finite() {
            tuner.volume.clamp(0.0, 1.0)
        } else {
            0.0
        };

        if tuner.id.trim().is_empty() {
            tuner.id = generate_id("tuner");
        }
        if tuner.stations.is_empty() {
            tuner.active_station_id = None;
        }

        let mut state = self.app_state();
        if let Some(existing) = state
            .tuners
            .iter_mut()
            .find(|existing| existing.id == tuner.id)
        {
            *existing = tuner.clone();
        } else {
            state.tuners.push(tuner.clone());
        }
        if state.active_tuner_id.is_empty() {
            state.active_tuner_id = tuner.id;
        }
        self.commit_state(state.normalize())
    }

    pub fn delete_tuner(&self, tuner_id: &str) -> Result<AppState, String> {
        let mut state = self.app_state();
        if state.tuners.len() == 1 && state.tuners[0].id == tuner_id {
            return Err("At least one tuner profile must remain".to_string());
        }
        let original_len = state.tuners.len();
        state.tuners.retain(|tuner| tuner.id != tuner_id);
        if state.tuners.len() == original_len {
            return Err(format!("Tuner '{tuner_id}' was not found"));
        }
        if state.active_tuner_id == tuner_id {
            state.active_tuner_id = state.tuners[0].id.clone();
        }
        self.commit_state(state.normalize())
    }

    pub fn select_tuner(&self, tuner_id: &str) -> Result<AppState, String> {
        self.invalidate_seek();
        let _ = self.find_tuner(tuner_id)?;
        let session_belongs_to_other_tuner = self
            .session
            .lock()
            .expect("session lock poisoned")
            .as_ref()
            .is_some_and(|session| session.tuner_id() != tuner_id);
        if session_belongs_to_other_tuner {
            self.disconnect_internal();
            *self.connection_status.lock().expect("status lock poisoned") =
                ConnectionStatus::disconnected();
        }

        let mut state = self.app_state();
        state.active_tuner_id = tuner_id.to_string();
        self.commit_state(state)
    }

    pub fn set_frequency(&self, tuner_id: &str, frequency_hz: u32) -> Result<AppState, String> {
        // Manual tuning cancels any running seek scan.
        self.invalidate_seek();
        let frequency_hz = snap_fm_frequency(frequency_hz);
        let mut state = self.app_state();
        let tuner = state
            .tuners
            .iter_mut()
            .find(|tuner| tuner.id == tuner_id)
            .ok_or_else(|| format!("Tuner '{tuner_id}' was not found"))?;
        tuner.current_frequency_hz = frequency_hz;
        tuner.active_station_id = tuner
            .stations
            .iter()
            .find(|station| station.frequency_hz == frequency_hz)
            .map(|station| station.id.clone());

        if self.ensure_live_session(tuner_id)? {
            let session = self.session.lock().expect("session lock poisoned");
            if let Some(session) = session.as_ref() {
                session.set_frequency(frequency_hz)?;
                self.clear_signal_status();
            }
        }
        let committed = self.commit_state(state);
        if committed.is_ok() {
            let (title, text) = self.media_metadata(tuner_id);
            crate::android_volume::media_update_metadata(&title, &text);
        }
        committed
    }

    /// Cancels a running seek scan (the blocking `seek` call then returns
    /// with the pre-seek frequency restored on the device).
    pub fn cancel_seek(&self) {
        self.invalidate_seek();
        let mut status = self.seek_status();
        status.scanning = false;
        self.set_seek_status(status);
    }

    /// Scans in `direction` from the tuner's current frequency and latches
    /// onto the first strong station peak found (wrapping at the band
    /// edges). Blocking: runs for the duration of the scan (typically a
    /// few seconds) unless cancelled via [`Self::cancel_seek`], manual
    /// tuning, tuner switch, or disconnect — all of which bump the seek
    /// generation this loop checks between steps.
    pub fn seek(
        &self,
        tuner_id: &str,
        direction: SeekDirection,
    ) -> Result<AppState, String> {
        let generation = self.seek_generation.fetch_add(1, Ordering::SeqCst) + 1;
        if !self.ensure_live_session(tuner_id)? {
            return Err("Connect to a tuner before seeking".to_string());
        }
        let start_frequency_hz =
            snap_fm_frequency(self.find_tuner(tuner_id)?.current_frequency_hz);
        // Like physical car radios: mute while scanning (no station
        // snippets or verification hops audible), unmute on latch/exit.
        self.set_audio_ducked(true);
        self.set_seek_status(SeekStatus {
            scanning: true,
            tuner_id: Some(tuner_id.to_string()),
            direction: Some(direction),
            frequency_hz: Some(start_frequency_hz),
            found_frequency_hz: None,
        });

        match self.run_seek_scan(tuner_id, direction, generation, start_frequency_hz) {
            SeekOutcome::Found(found_frequency_hz) => {
                let committed = (|| {
                    {
                        let session = self.session.lock().expect("session lock poisoned");
                        if let Some(session) = session.as_ref() {
                            session.set_frequency(found_frequency_hz)?;
                        }
                    }
                    self.clear_signal_status();
                    let mut state = self.app_state();
                    let tuner = state
                        .tuners
                        .iter_mut()
                        .find(|tuner| tuner.id == tuner_id)
                        .ok_or_else(|| format!("Tuner '{tuner_id}' was not found"))?;
                    tuner.current_frequency_hz = found_frequency_hz;
                    tuner.active_station_id = tuner
                        .stations
                        .iter()
                        .find(|station| station.frequency_hz == found_frequency_hz)
                        .map(|station| station.id.clone());
                    self.commit_state(state)
                })();
                self.set_seek_status(SeekStatus {
                    scanning: false,
                    tuner_id: Some(tuner_id.to_string()),
                    direction: Some(direction),
                    frequency_hz: Some(found_frequency_hz),
                    found_frequency_hz: Some(found_frequency_hz),
                });
                if committed.is_ok() {
                    let (title, text) = self.media_metadata(tuner_id);
                    crate::android_volume::media_update_metadata(&title, &text);
                }
                self.set_audio_ducked(false);
                committed
            }
            SeekOutcome::NotFound => {
                self.restore_seek_frequency(tuner_id, start_frequency_hz);
                self.set_audio_ducked(false);
                let (title, text) = self.media_metadata(tuner_id);
                crate::android_volume::media_update_metadata(&title, &text);
                self.set_seek_status(SeekStatus {
                    scanning: false,
                    tuner_id: Some(tuner_id.to_string()),
                    direction: Some(direction),
                    frequency_hz: Some(start_frequency_hz),
                    found_frequency_hz: None,
                });
                Err("No station found in that direction".to_string())
            }
            SeekOutcome::Cancelled => {
                self.restore_seek_frequency(tuner_id, start_frequency_hz);
                self.set_audio_ducked(false);
                let (title, text) = self.media_metadata(tuner_id);
                crate::android_volume::media_update_metadata(&title, &text);
                self.set_seek_status(SeekStatus::default());
                Ok(self.app_state())
            }
            SeekOutcome::Failed(message) => {
                self.set_audio_ducked(false);
                self.set_seek_status(SeekStatus::default());
                Err(message)
            }
        }
    }

    fn restore_seek_frequency(&self, tuner_id: &str, frequency_hz: u32) {
        {
            let session = self.session.lock().expect("session lock poisoned");
            if let Some(session) = session
                .as_ref()
                .filter(|session| session.tuner_id() == tuner_id)
            {
                let _ = session.set_frequency(frequency_hz);
            }
        }
        self.clear_signal_status();
    }

    /// Waits for readings that belong to the newly tuned frequency, then
    /// returns the per-cue median of three polls (`(iq_mag_rms, mpx_rms)`),
    /// immune to single transient readings. `None` means the scan was
    /// cancelled meanwhile. On timeout returns the latest readings rather
    /// than stalling forever.
    ///
    /// Freshness on latent links: after a retune, IQ already in flight
    /// for the previous frequency keeps arriving for hundreds of ms
    /// (measured ~0.61 s to first new-frequency IQ from a transatlantic
    /// server vs ~0.05 s on LAN), and sample counts alone cannot tell
    /// stale backlog from fresh IQ. So while waiting, readings are
    /// compared against the pre-retune reading: when they abruptly
    /// diverge for two consecutive polls, the new frequency has arrived —
    /// extend this step's wait 250 ms past that point (capped) and learn
    /// it as the dwell floor for subsequent steps.
    fn measure_seek_strength(
        &self,
        generation: u64,
        min_elapsed_ms: u64,
        pre_reading: Option<(f32, f32)>,
        dwell_floor_ms: &mut u64,
    ) -> Option<(f32, f32)> {
        fn median3(values: [f32; 3]) -> f32 {
            let mut sorted = values;
            sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            sorted[1]
        }
        let start = Instant::now();
        let mut effective_floor_ms = min_elapsed_ms;
        let mut diverged_at: Option<u64> = None;
        let mut prev_diverged = false;
        loop {
            if self.seek_generation.load(Ordering::SeqCst) != generation {
                return None;
            }
            let status = self.signal_status();
            let elapsed_ms = start.elapsed().as_millis() as u64;
            if let Some(pre) = pre_reading {
                let diverged =
                    readings_diverged(pre, (status.iq_mag_rms, status.mpx_rms));
                if diverged && prev_diverged && diverged_at.is_none() {
                    // New frequency has arrived: extend this step's wait
                    // 250 ms past the flush and learn it (capped) as the
                    // dwell floor for subsequent steps.
                    diverged_at = Some(elapsed_ms);
                    let needed_ms = (elapsed_ms + 250).min(1600);
                    effective_floor_ms = effective_floor_ms.max(needed_ms);
                    *dwell_floor_ms =
                        (*dwell_floor_ms).max(needed_ms.min(SEEK_MAX_FLOOR_MS));
                }
                prev_diverged = diverged;
            }
            if elapsed_ms >= effective_floor_ms
                && status.samples_since_tune >= SEEK_MIN_SAMPLES
            {
                let first = (status.iq_mag_rms, status.mpx_rms);
                let mut mags = vec![first.0];
                let mut mpxs = vec![first.1];
                for _ in 0..2 {
                    std::thread::sleep(Duration::from_millis(40));
                    if self.seek_generation.load(Ordering::SeqCst) != generation {
                        return None;
                    }
                    let polled = self.signal_status();
                    mags.push(polled.iq_mag_rms);
                    mpxs.push(polled.mpx_rms);
                }
                return Some((
                    median3([mags[0], mags[1], mags[2]]),
                    median3([mpxs[0], mpxs[1], mpxs[2]]),
                ));
            }
            if elapsed_ms >= SEEK_MEASURE_TIMEOUT_MS {
                return Some((status.iq_mag_rms, status.mpx_rms));
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    /// Retunes the session to `frequency_hz`, updates the public seek
    /// status, and measures fresh `(iq_mag_rms, mpx_rms)` readings there.
    #[allow(clippy::too_many_arguments)]
    fn measure_at_frequency(
        &self,
        tuner_id: &str,
        frequency_hz: u32,
        direction: SeekDirection,
        generation: u64,
        dwell_floor_ms: &mut u64,
        prev_reading: &mut Option<(f32, f32)>,
        min_elapsed_ms: u64,
        display_frequency_hz: Option<u32>,
    ) -> Result<(f32, f32), SeekOutcome> {
        {
            let session = self.session.lock().expect("session lock poisoned");
            match session.as_ref() {
                Some(session) if session.tuner_id() == tuner_id => {
                    session
                        .set_frequency(frequency_hz)
                        .map_err(SeekOutcome::Failed)?;
                }
                _ => return Err(SeekOutcome::Cancelled),
            }
        }
        let connection = self.connection_status();
        if connection.state == ConnectionState::Error {
            return Err(SeekOutcome::Failed(
                connection
                    .message
                    .unwrap_or_else(|| "SDR stream ended during seek".to_string()),
            ));
        }
        self.set_seek_status(SeekStatus {
            scanning: true,
            tuner_id: Some(tuner_id.to_string()),
            direction: Some(direction),
            // Verification probes retune around the candidate; keep the
            // public display on the candidate/best instead of jumping
            // to each probed neighbour.
            frequency_hz: Some(display_frequency_hz.unwrap_or(frequency_hz)),
            found_frequency_hz: None,
        });
        let reading = self
            .measure_seek_strength(
                generation,
                min_elapsed_ms.max(*dwell_floor_ms),
                *prev_reading,
                dwell_floor_ms,
            )
            .ok_or(SeekOutcome::Cancelled)?;
        *prev_reading = Some(reading);
        Ok(reading)
    }

    /// Measures (with per-verification cache) and scores one frequency.
    #[allow(clippy::too_many_arguments)]
    fn measure_scored(
        &self,
        tracker: &SeekTracker,
        cache: &mut HashMap<u32, (f32, f32)>,
        tuner_id: &str,
        frequency_hz: u32,
        direction: SeekDirection,
        generation: u64,
        dwell_floor_ms: &mut u64,
        prev_reading: &mut Option<(f32, f32)>,
        min_elapsed_ms: u64,
        display_frequency_hz: Option<u32>,
    ) -> Result<(f32, bool), SeekOutcome> {
        if let Some(&(mag_rms, mpx_rms)) = cache.get(&frequency_hz) {
            return Ok(tracker.score(mag_rms, mpx_rms));
        }
        let reading = self.measure_at_frequency(
            tuner_id,
            frequency_hz,
            direction,
            generation,
            dwell_floor_ms,
            prev_reading,
            min_elapsed_ms,
            display_frequency_hz,
        )?;
        cache.insert(frequency_hz, reading);
        Ok(tracker.score(reading.0, reading.1))
    }

    /// Verifies a peak-confirmed candidate before latching: re-measures
    /// it on a fresh long dwell (must still meet criteria), refines the
    /// exact centre over ±100 kHz, and requires both ±300 kHz neighbours
    /// to be clearly weaker (rejects broadband plateaus/interference).
    /// Probes keep the public display on the candidate/best frequency.
    /// `Ok(None)` means rejected — resume scanning. `Err` propagates
    /// cancellation/failure outcomes.
    #[allow(clippy::too_many_arguments)]
    fn verify_seek_candidate(
        &self,
        tuner_id: &str,
        candidate_hz: u32,
        direction: SeekDirection,
        generation: u64,
        dwell_floor_ms: &mut u64,
        prev_reading: &mut Option<(f32, f32)>,
        tracker: &SeekTracker,
    ) -> Result<Option<u32>, SeekOutcome> {
        let floor_ms = (*dwell_floor_ms).max(600);
        let mut cache: HashMap<u32, (f32, f32)> = HashMap::new();
        let (score, meets) = self.measure_scored(
            tracker,
            &mut cache,
            tuner_id,
            candidate_hz,
            direction,
            generation,
            dwell_floor_ms,
            prev_reading,
            floor_ms,
            Some(candidate_hz),
        )?;
        let Some(best_score) = tracker.best_score() else {
            return Ok(None);
        };
        if !meets || score < best_score * 0.5 {
            return Ok(None);
        }
        // Centre refinement over ±100 kHz (single pass).
        let mut best = (candidate_hz, score);
        for neighbor_hz in [
            candidate_hz.wrapping_sub(FM_STEP_HZ),
            candidate_hz + FM_STEP_HZ,
        ] {
            if !(FM_MIN_HZ..=FM_MAX_HZ).contains(&neighbor_hz) {
                continue;
            }
            let (neighbor_score, _) = self.measure_scored(
                tracker,
                &mut cache,
                tuner_id,
                neighbor_hz,
                direction,
                generation,
                dwell_floor_ms,
                prev_reading,
                floor_ms,
                Some(best.0),
            )?;
            if neighbor_score > best.1 {
                best = (neighbor_hz, neighbor_score);
            }
        }
        // Locality: ±300 kHz must be clearly weaker than the refined best
        // (rejects broadband plateaus/interference).
        for offset_hz in [-300_000i32, 300_000] {
            let neighbor_hz = best.0 as i32 + offset_hz;
            if !(FM_MIN_HZ as i32..=FM_MAX_HZ as i32).contains(&neighbor_hz) {
                continue;
            }
            let (score, _) = self.measure_scored(
                tracker,
                &mut cache,
                tuner_id,
                neighbor_hz as u32,
                direction,
                generation,
                dwell_floor_ms,
                prev_reading,
                floor_ms,
                Some(best.0),
            )?;
            if score >= best.1 * 0.7 {
                return Ok(None);
            }
        }
        Ok(Some(best.0))
    }

    fn run_seek_scan(
        &self,
        tuner_id: &str,
        direction: SeekDirection,
        generation: u64,
        start_frequency_hz: u32,
    ) -> SeekOutcome {
        let mut tracker = SeekTracker::new();
        let mut dwell_floor_ms = SEEK_FIRST_FLOOR_MS;
        let mut prev_reading: Option<(f32, f32)> = None;
        let media_text = self
            .find_tuner(tuner_id)
            .map(|tuner| tuner.name)
            .unwrap_or_default();
        // Seed baselines with the start frequency so a station one step
        // away is scored immediately instead of after enough scan
        // samples accumulate to form a baseline.
        for _ in 0..3 {
            let Some((mag_rms, mpx_rms)) =
                self.measure_seek_strength(generation, 0, None, &mut dwell_floor_ms)
            else {
                return SeekOutcome::Cancelled;
            };
            prev_reading = Some((mag_rms, mpx_rms));
            tracker.feed(start_frequency_hz, mag_rms, mpx_rms);
        }
        let mut frequency_hz = start_frequency_hz;
        let total_steps = ((FM_MAX_HZ - FM_MIN_HZ) / FM_STEP_HZ) as usize;
        for _ in 0..total_steps {
            if self.seek_generation.load(Ordering::SeqCst) != generation {
                return SeekOutcome::Cancelled;
            }
            frequency_hz = next_seek_frequency(frequency_hz, direction);
            let (mag_rms, mpx_rms) = match self.measure_at_frequency(
                tuner_id,
                frequency_hz,
                direction,
                generation,
                &mut dwell_floor_ms,
                &mut prev_reading,
                0,
                None,
            ) {
                Ok(reading) => reading,
                Err(outcome) => return outcome,
            };
            // Publish scan progress to shade/lock-screen/island metadata.
            crate::android_volume::media_update_metadata(
                &format!("Seeking {:.2} MHz", frequency_hz as f64 / 1_000_000.0),
                &media_text,
            );
            if let Some(candidate) = tracker.feed(frequency_hz, mag_rms, mpx_rms) {
                match self.verify_seek_candidate(
                    tuner_id,
                    candidate,
                    direction,
                    generation,
                    &mut dwell_floor_ms,
                    &mut prev_reading,
                    &tracker,
                ) {
                    Ok(Some(found)) => return SeekOutcome::Found(found),
                    // Rejected (transient/skirt/plateau): forget this peak
                    // and keep scanning from the current position.
                    Ok(None) => tracker.reset_best(),
                    Err(outcome) => return outcome,
                }
            }
            if frequency_hz == start_frequency_hz {
                break;
            }
        }
        SeekOutcome::NotFound
    }

    pub fn set_volume(&self, tuner_id: &str, volume: f32) -> Result<AppState, String> {
        let volume = if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let mut state = self.app_state();
        let tuner = state
            .tuners
            .iter_mut()
            .find(|tuner| tuner.id == tuner_id)
            .ok_or_else(|| format!("Tuner '{tuner_id}' was not found"))?;
        tuner.volume = volume;

        // A dead session is torn down here too, but the volume preference is
        // still persisted so it applies on the next successful connect.
        let _ = self.ensure_live_session(tuner_id);
        // On Android the slider drives the device media volume (the volume
        // the hardware rockers control), so the app-internal gain stays at
        // unity; elsewhere the internal gain is the volume.
        let system_applied = crate::android_volume::set_system_volume(volume);
        let effective_volume = if system_applied { 1.0 } else { volume };
        if let Some(audio) = self.audio.lock().expect("audio lock poisoned").as_ref() {
            let session = self.session.lock().expect("session lock poisoned");
            let session_is_tuner = session
                .as_ref()
                .is_some_and(|session| session.tuner_id() == tuner_id);
            if session_is_tuner {
                audio.set_volume(effective_volume);
            }
        }
        self.commit_state(state)
    }

    /// Duck/pause output on audio-focus loss (e.g. a phone call) or
    /// restore it on focus gain. Keeps the SDR session streaming; only
    /// the audio output pauses, and the ring buffer drops samples while
    /// paused so resume never replays a stale backlog.
    pub fn set_audio_ducked(&self, ducked: bool) {
        let audio = self.audio.lock().expect("audio lock poisoned");
        let Some(audio) = audio.as_ref() else {
            return;
        };
        if ducked {
            audio.set_volume(0.0);
            audio.pause();
        } else {
            let volume = self
                .find_tuner(&self.app_state().active_tuner_id)
                .map(|tuner| tuner.volume)
                .unwrap_or(0.65);
            let effective = if crate::android_volume::get_system_volume().is_some() {
                1.0
            } else {
                volume
            };
            audio.set_volume(effective);
            audio.resume();
        }
    }

    /// (title, subtitle) for the media notification/session.
    fn media_metadata(&self, tuner_id: &str) -> (String, String) {
        let state = self.app_state();
        let Some(tuner) = state.tuners.iter().find(|tuner| tuner.id == tuner_id) else {
            return ("GlobeTune".to_string(), String::new());
        };
        let freq_mhz = tuner.current_frequency_hz as f64 / 1_000_000.0;
        let title = tuner
            .stations
            .iter()
            .find(|station| tuner.active_station_id.as_deref() == Some(station.id.as_str()))
            .map(|station| format!("{} · {:.2} MHz", station.name, freq_mhz))
            .unwrap_or_else(|| format!("{freq_mhz:.2} MHz FM"));
        (title, tuner.name.clone())
    }

    pub fn set_rtl_agc(&self, tuner_id: &str, enabled: bool) -> Result<AppState, String> {
        let mut state = self.app_state();
        let tuner = state
            .tuners
            .iter_mut()
            .find(|tuner| tuner.id == tuner_id)
            .ok_or_else(|| format!("Tuner '{tuner_id}' was not found"))?;
        tuner.rtl_agc = enabled;
        if self.ensure_live_session(tuner_id)? {
            let session = self.session.lock().expect("session lock poisoned");
            if let Some(session) = session.as_ref() {
                session.set_rtl_agc(enabled)?;
            }
        }
        self.commit_state(state)
    }

    pub fn set_tuner_agc(&self, tuner_id: &str, enabled: bool) -> Result<AppState, String> {
        let mut state = self.app_state();
        let tuner = state
            .tuners
            .iter_mut()
            .find(|tuner| tuner.id == tuner_id)
            .ok_or_else(|| format!("Tuner '{tuner_id}' was not found"))?;
        tuner.tuner_agc = enabled;
        if self.ensure_live_session(tuner_id)? {
            let session = self.session.lock().expect("session lock poisoned");
            if let Some(session) = session.as_ref() {
                session.set_tuner_agc(enabled)?;
            }
        }
        self.commit_state(state)
    }

    pub fn save_station(&self, tuner_id: &str, mut station: Station) -> Result<AppState, String> {
        station.name = validate_station_name(&station.name)?;
        validate_fm_frequency(station.frequency_hz)?;
        station.frequency_hz = snap_fm_frequency(station.frequency_hz);
        station.notes = station.notes.trim().to_string();
        station.genre = station.genre.trim().to_string();
        station.call_sign = station.call_sign.trim().to_string();
        station.rds_name = station.rds_name.trim().to_string();
        station.location.city = station.location.city.trim().to_string();
        station.location.state = station.location.state.trim().to_string();
        station.location.country = station.location.country.trim().to_string();
        station.logo_url = station.logo_url.trim().to_string();
        station.website_url = station.website_url.trim().to_string();
        station.stream_url = station.stream_url.trim().to_string();
        validate_optional_http_url(&station.logo_url, "Logo URL")?;
        validate_optional_http_url(&station.website_url, "Website URL")?;
        validate_optional_http_url(&station.stream_url, "Streaming URL")?;
        if station.id.trim().is_empty() {
            station.id = generate_id("station");
        }

        let mut state = self.app_state();
        let tuner = state
            .tuners
            .iter_mut()
            .find(|tuner| tuner.id == tuner_id)
            .ok_or_else(|| format!("Tuner '{tuner_id}' was not found"))?;
        if let Some(existing) = tuner
            .stations
            .iter_mut()
            .find(|existing| existing.id == station.id)
        {
            *existing = station;
        } else {
            tuner.stations.push(station);
        }
        self.commit_state(state)
    }

    pub fn delete_station(&self, tuner_id: &str, station_id: &str) -> Result<AppState, String> {
        let mut state = self.app_state();
        let tuner = state
            .tuners
            .iter_mut()
            .find(|tuner| tuner.id == tuner_id)
            .ok_or_else(|| format!("Tuner '{tuner_id}' was not found"))?;
        let original_len = tuner.stations.len();
        tuner.stations.retain(|station| station.id != station_id);
        if tuner.stations.len() == original_len {
            return Err(format!("Station '{station_id}' was not found"));
        }
        if tuner.active_station_id.as_deref() == Some(station_id) {
            tuner.active_station_id = None;
        }
        self.commit_state(state)
    }

    pub fn select_station(&self, tuner_id: &str, station_id: &str) -> Result<AppState, String> {
        let station_frequency = {
            let state = self.app_state();
            let tuner = state
                .tuners
                .iter()
                .find(|tuner| tuner.id == tuner_id)
                .ok_or_else(|| format!("Tuner '{tuner_id}' was not found"))?;
            tuner
                .stations
                .iter()
                .find(|station| station.id == station_id)
                .ok_or_else(|| format!("Station '{station_id}' was not found"))?
                .frequency_hz
        };

        let _ = self.set_frequency(tuner_id, station_frequency)?;
        let mut state = self.app_state();
        let tuner = state
            .tuners
            .iter_mut()
            .find(|tuner| tuner.id == tuner_id)
            .ok_or_else(|| format!("Tuner '{tuner_id}' was not found"))?;
        tuner.active_station_id = Some(station_id.to_string());
        self.commit_state(state)
    }

    pub fn connect(&self, tuner_id: &str) -> Result<ConnectionStatus, String> {
        self.disconnect_internal();

        let profile = self.find_tuner(tuner_id)?;
        self.clear_signal_status();
        let server = format!("{}:{}", profile.host, profile.port);
        *self.connection_status.lock().expect("status lock poisoned") = ConnectionStatus {
            state: ConnectionState::Connecting,
            message: Some(format!("Connecting to {server}")),
            tuner_id: Some(tuner_id.to_string()),
            server: Some(server.clone()),
            tuner_type: None,
            tuner_gain_count: None,
            iq_sample_rate_hz: None,
        };

        let connection_result = (|| -> Result<AnySession, String> {
            let (audio_output, audio_producer) = AudioOutput::start()?;
            // On Android the phone's own media volume is the playback volume:
            // adopt the current system level instead of forcing the stored
            // one, and keep the internal gain at unity. Elsewhere the stored
            // profile volume drives the internal gain.
            let system_fraction = crate::android_volume::get_system_volume();
            audio_output.set_volume(if system_fraction.is_some() {
                1.0
            } else {
                profile.volume
            });
            let output_rate_hz = audio_output.info().output_rate_hz;

            let session = match profile.protocol {
                ServerProtocol::RtlTcp => AnySession::RtlTcp(rtl_tcp::SessionHandle::connect(
                    tuner_id.to_string(),
                    &profile.host,
                    profile.port,
                    profile.current_frequency_hz,
                    profile.rtl_agc,
                    profile.tuner_agc,
                    audio_producer,
                    output_rate_hz,
                    Arc::clone(&self.connection_status),
                    Arc::clone(&self.signal_status),
                )?),
                ServerProtocol::SpyServer => {
                    AnySession::SpyServer(spyserver::SessionHandle::connect(
                        tuner_id.to_string(),
                        &profile.host,
                        profile.port,
                        profile.current_frequency_hz,
                        profile.rtl_agc,
                        profile.tuner_agc,
                        audio_producer,
                        output_rate_hz,
                        Arc::clone(&self.connection_status),
                        Arc::clone(&self.signal_status),
                    )?)
                }
            };

            *self.audio.lock().expect("audio lock poisoned") = Some(audio_output);
            Ok(session)
        })();

        match connection_result {
            Ok(session) => {
                // Adopt the phone's current media level as this tuner's stored
                // volume so the profile reflects what the user actually hears.
                if let Some(fraction) = crate::android_volume::get_system_volume() {
                    let mut state = self.app_state();
                    if let Some(tuner) = state.tuners.iter_mut().find(|tuner| tuner.id == tuner_id)
                    {
                        tuner.volume = fraction;
                        let _ = self.commit_state(state);
                    }
                }
                let server_info = ConnectionStatus {
                    state: ConnectionState::Connected,
                    message: Some(format!("Connected to {server}")),
                    tuner_id: Some(tuner_id.to_string()),
                    server: Some(server),
                    tuner_type: Some(session.tuner_type()),
                    tuner_gain_count: Some(session.tuner_gain_count()),
                    iq_sample_rate_hz: Some(session.iq_sample_rate_hz()),
                };
                *self.session.lock().expect("session lock poisoned") = Some(session);
                *self.connection_status.lock().expect("status lock poisoned") = server_info.clone();
                let (media_title, media_text) = self.media_metadata(tuner_id);
                crate::android_volume::media_on_connected(&media_title, &media_text);
                Ok(server_info)
            }
            Err(error) => {
                if let Some(audio_output) = self.audio.lock().expect("audio lock poisoned").take() {
                    audio_output.stop();
                }
                let failed = ConnectionStatus {
                    state: ConnectionState::Error,
                    message: Some(error.clone()),
                    tuner_id: Some(tuner_id.to_string()),
                    server: Some(server),
                    tuner_type: None,
                    tuner_gain_count: None,
                    iq_sample_rate_hz: None,
                };
                *self.connection_status.lock().expect("status lock poisoned") = failed;
                Err(error)
            }
        }
    }

    pub fn disconnect(&self) -> ConnectionStatus {
        self.disconnect_internal();
        let disconnected = ConnectionStatus::disconnected();
        *self.connection_status.lock().expect("status lock poisoned") = disconnected.clone();
        disconnected
    }

    fn disconnect_internal(&self) {
        self.invalidate_seek();
        self.set_seek_status(SeekStatus::default());
        crate::android_volume::media_on_disconnected();
        let session = self.session.lock().expect("session lock poisoned").take();
        if let Some(session) = session {
            session.disconnect();
        }
        let audio = self.audio.lock().expect("audio lock poisoned").take();
        if let Some(audio) = audio {
            audio.stop();
        }
        self.clear_signal_status();
    }
}

fn validate_optional_http_url(value: &str, field_name: &str) -> Result<(), String> {
    if value.is_empty() {
        return Ok(());
    }
    let lowercase = value.to_ascii_lowercase();
    if !(lowercase.starts_with("http://") || lowercase.starts_with("https://"))
        || value.chars().any(char::is_whitespace)
    {
        return Err(format!(
            "{field_name} must be a valid http:// or https:// URL"
        ));
    }
    Ok(())
}

/// Post-retune IQ samples required before a seek strength reading is
/// trusted to belong to the newly tuned frequency. Waiting for fresh
/// samples (rather than a fixed dwell) keeps measurements correct over
/// latent forwarded links, where the retune round-trip alone can exceed
/// a LAN-style dwell; the timeout bounds each step regardless.
const SEEK_MIN_SAMPLES: u64 = 20_000;
const SEEK_MEASURE_TIMEOUT_MS: u64 = 2500;
/// Initial per-step dwell floor before any flush calibration.
const SEEK_FIRST_FLOOR_MS: u64 = 250;
/// Cap for the learned per-step dwell floor.
const SEEK_MAX_FLOOR_MS: u64 = 1100;

enum SeekOutcome {
    Found(u32),
    NotFound,
    Cancelled,
    Failed(String),
}

fn next_seek_frequency(frequency_hz: u32, direction: SeekDirection) -> u32 {
    match direction {
        SeekDirection::Next => {
            if frequency_hz >= FM_MAX_HZ {
                FM_MIN_HZ
            } else {
                frequency_hz + FM_STEP_HZ
            }
        }
        SeekDirection::Prev => {
            if frequency_hz <= FM_MIN_HZ {
                FM_MAX_HZ
            } else {
                frequency_hz - FM_STEP_HZ
            }
        }
    }
}

/// Decides when a scan has passed a station peak. Feeds one
/// `(iq_mag_rms, mpx_rms)` sample per candidate frequency (in scan order)
/// and returns the peak frequency once the score has fallen below 55% of
/// the best score for two consecutive steps — i.e. the scan has clearly
/// moved past the station — provided the peak met the station criteria
/// when it was measured.
///
/// Scores are *ratios to the scan's own noise baselines* (magnitude ratio
/// and FM-quieting ratio), not absolute levels: a carrier at fixed gain 29
/// raises magnitude 5–16×, while the same carrier behind a gain-5 server
/// (e.g. a public remote SpyServer whose backend ignores client gain)
/// barely moves magnitude but still quiets the discriminator. Ratio cues
/// with percentile baselines (noise-dominated, since stations occupy only
/// a few steps) detect both, at any gain/AGC setting.
struct SeekTracker {
    mag_samples: Vec<f32>,
    mpx_samples: Vec<f32>,
    /// (frequency, score, met_station_criteria) for the best sample so far.
    best: Option<(u32, f32, bool)>,
    steps_below_best: u32,
}

impl SeekTracker {
    fn new() -> Self {
        Self {
            mag_samples: Vec::new(),
            mpx_samples: Vec::new(),
            best: None,
            steps_below_best: 0,
        }
    }

    fn feed(&mut self, frequency_hz: u32, mag_rms: f32, mpx_rms: f32) -> Option<u32> {
        let (score, meets_criteria) = self.score(mag_rms, mpx_rms);
        self.mag_samples.push(mag_rms);
        self.mpx_samples.push(mpx_rms);

        let is_new_best = self
            .best
            .is_none_or(|(_, best_score, _)| score > best_score);
        if is_new_best {
            self.best = Some((frequency_hz, score, meets_criteria));
            self.steps_below_best = 0;
            return None;
        }
        if let Some((best_frequency_hz, best_score, best_meets)) = self.best
            && best_meets
            && score < best_score * 0.55
        {
            self.steps_below_best += 1;
            if self.steps_below_best >= 2 {
                return Some(best_frequency_hz);
            }
        } else {
            self.steps_below_best = 0;
        }
        None
    }

    fn best_score(&self) -> Option<f32> {
        self.best.map(|(_, score, _)| score)
    }

    /// Forget the current peak (after a failed verification) but keep the
    /// noise-baseline samples gathered so far.
    fn reset_best(&mut self) {
        self.best = None;
        self.steps_below_best = 0;
    }

    /// Score this sample against the noise medians of previous samples.
    /// Needs a few prior samples for meaningful baselines.
    fn score(&self, mag_rms: f32, mpx_rms: f32) -> (f32, bool) {
        if self.mag_samples.len() < 3 || mag_rms <= 0.0 || mpx_rms <= 0.0 {
            return (0.0, false);
        }
        // Noise baselines: low percentile for magnitude, high percentile
        // for MPX RMS. Stations occupy a minority of steps (plus their
        // shoulders), so these stay noise-dominated even when the scan
        // starts next to a strong station — unlike plain medians.
        let mag_noise = percentile(&self.mag_samples, 25);
        let mpx_noise = percentile(&self.mpx_samples, 75);
        if mag_noise <= 0.0 || mpx_noise <= 0.0 {
            return (0.0, false);
        }
        let mag_ratio = mag_rms / mag_noise;
        // Cap quieting: anomalously tiny MPX readings (retune gaps,
        // leakage captures) would otherwise produce unbounded ratios
        // (measured mpx_rms 0.085 on a real server) and spurious peaks.
        let quiet_ratio = (mpx_noise / mpx_rms).min(2.5);
        let score = ((mag_ratio - 1.0) + 2.0 * (quiet_ratio - 1.0)).max(0.0);
        // Magnitude-led detection, or quieting-led detection for carriers
        // too weak (low server gain) to raise magnitude much. The small
        // magnitude floor on the quieting path rejects station-skirt
        // captures 300 kHz away, where leaked carriers quiet the
        // discriminator while magnitude stays at the noise level.
        let meets_criteria = mag_ratio >= 1.8
            || (quiet_ratio >= 1.30 && mag_ratio >= 1.0)
            || (quiet_ratio >= 1.18 && mag_ratio >= 1.15);
        (score, meets_criteria)
    }
}

/// Has the measured content changed enough vs the pre-retune reading
/// that the new frequency's IQ must have arrived? Used to detect the
/// flush point on latent links (see `measure_seek_strength`).
fn readings_diverged(pre: (f32, f32), cur: (f32, f32)) -> bool {
    let (pre_mag, pre_mpx) = pre;
    let (mag, mpx) = cur;
    let mag_diverged = pre_mag > 0.0 && (mag > pre_mag * 1.55 || mag < pre_mag * 0.65);
    let mpx_diverged = pre_mpx > 0.0 && (mpx > pre_mpx * 1.28 || mpx < pre_mpx * 0.78);
    mag_diverged || mpx_diverged
}

fn percentile(samples: &[f32], pct: usize) -> f32 {
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let index = (sorted.len() - 1) * pct / 100;
    sorted[index]
}

fn generate_id(prefix: &str) -> String {
    let sequence = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    format!("{prefix}-{millis}-{sequence}")
}

/// JNI entry points called from `GlobeTuneService` (Kotlin) for media
/// notification/lock-screen buttons and audio-focus changes. Declared as
/// `@JvmStatic external fun` on `MainActivity`'s companion object, hence
/// the `Java_com_globetune_radio_MainActivity_*` symbols. All run on
/// Kotlin-spawned background threads (seek/connect block), never the
/// Android main thread.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_globetune_radio_MainActivity_nativeSeek(
    _env: jni::JNIEnv,
    _this: jni::objects::JObject,
    next: jni::sys::jboolean,
) {
    with_engine(|engine| {
        let tuner_id = engine.app_state().active_tuner_id;
        let direction = if next == jni::sys::JNI_TRUE {
            SeekDirection::Next
        } else {
            SeekDirection::Prev
        };
        let _ = engine.seek(&tuner_id, direction);
    });
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_globetune_radio_MainActivity_nativeToggle(
    _env: jni::JNIEnv,
    _this: jni::objects::JObject,
) {
    with_engine(|engine| {
        let tuner_id = engine.app_state().active_tuner_id;
        if engine.connection_status().state == ConnectionState::Connected {
            engine.disconnect();
        } else {
            let _ = engine.connect(&tuner_id);
        }
    });
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_globetune_radio_MainActivity_nativeDisconnect(
    _env: jni::JNIEnv,
    _this: jni::objects::JObject,
) {
    with_engine(|engine| {
        engine.disconnect();
    });
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_globetune_radio_MainActivity_nativeAudioFocusChanged(
    _env: jni::JNIEnv,
    _this: jni::objects::JObject,
    change: jni::sys::jint,
) {
    // AudioManager focus codes: GAIN=1, LOSS=-1,
    // LOSS_TRANSIENT=-2, LOSS_TRANSIENT_CAN_DUCK=-3.
    with_engine(|engine| match change {
        1 => engine.set_audio_ducked(false),
        -2 | -3 => engine.set_audio_ducked(true),
        -1 => {
            engine.disconnect();
        }
        _ => {}
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed_all(
        tracker: &mut SeekTracker,
        start_hz: u32,
        samples: &[(f32, f32)],
    ) -> Vec<Option<u32>> {
        samples
            .iter()
            .enumerate()
            .map(|(index, &(mag_rms, mpx_rms))| {
                tracker.feed(start_hz + index as u32 * FM_STEP_HZ, mag_rms, mpx_rms)
            })
            .collect()
    }

    #[test]
    fn tracker_latches_peak_after_signal_falls() {
        // Pi-like fixed gain 29: noise (0.08, 1.1), station peaking at
        // step 8 (90.7 MHz) with magnitude up and quieting down.
        let mut tracker = SeekTracker::new();
        let results = feed_all(
            &mut tracker,
            90_000_000,
            &[
                (0.08, 1.10),
                (0.08, 1.10),
                (0.08, 1.10),
                (0.08, 1.10),
                (0.08, 1.10),
                (0.20, 1.00),
                (0.70, 0.70),
                (0.85, 0.50),
                (0.50, 0.70),
                (0.20, 1.00),
                (0.09, 1.08),
            ],
        );
        // Latches at the second below-half step after the peak (index 9).
        assert!(results[..9].iter().all(|result| result.is_none()));
        assert_eq!(results[9], Some(90_700_000));
    }

    #[test]
    fn tracker_never_latches_on_noise_only() {
        let mut tracker = SeekTracker::new();
        let samples: Vec<(f32, f32)> = (0..30)
            .map(|index| {
                if index % 2 == 0 {
                    (0.07, 1.18)
                } else {
                    (0.09, 1.02)
                }
            })
            .collect();
        let results = feed_all(&mut tracker, 88_000_000, &samples);
        assert!(results.iter().all(|result| result.is_none()));
    }

    #[test]
    fn tracker_detects_low_gain_weak_station_by_quieting() {
        // Detroit-like server stuck at gain 5: magnitude barely rises
        // (0.008 -> 0.012), but quieting drops MPX RMS 0.95 -> 0.64.
        // Absolute-threshold detection would miss this; ratios catch it.
        let mut tracker = SeekTracker::new();
        let results = feed_all(
            &mut tracker,
            100_000_000,
            &[
                (0.008, 0.95),
                (0.008, 0.95),
                (0.008, 0.95),
                (0.008, 0.95),
                (0.008, 0.95),
                (0.008, 0.95),
                (0.011, 0.80),
                (0.012, 0.64),
                (0.010, 0.78),
                (0.008, 0.92),
            ],
        );
        assert!(results[..9].iter().all(|result| result.is_none()));
        assert_eq!(results[9], Some(100_700_000));
    }

    #[test]
    fn tracker_detects_quieting_only_station_with_flat_magnitude() {
        // Carrier barely above the noise magnitude (ratio ~1.19) but
        // strongly quieting: old magnitude gate (>=1.2) would miss it.
        let mut tracker = SeekTracker::new();
        let results = feed_all(
            &mut tracker,
            100_000_000,
            &[
                (0.008, 0.95),
                (0.008, 0.95),
                (0.008, 0.95),
                (0.008, 0.95),
                (0.008, 0.95),
                (0.008, 0.95),
                (0.010, 0.80),
                (0.0095, 0.64),
                (0.009, 0.82),
                (0.008, 0.93),
            ],
        );
        assert!(results[..9].iter().all(|result| result.is_none()));
        assert_eq!(results[9], Some(100_700_000));
    }

    #[test]
    fn tracker_quiet_cap_prevents_anomalous_mpx_spikes_winning() {
        // An anomalous near-zero MPX sample (retune gap / leakage
        // capture, measured mpx_rms 0.085 on a real server) must not
        // outscore the true station peak despite its huge raw
        // quieting ratio (capped at 2.5).
        let mut tracker = SeekTracker::new();
        let results = feed_all(
            &mut tracker,
            90_000_000,
            &[
                (0.08, 1.10),
                (0.08, 1.10),
                (0.08, 1.10),
                (0.08, 1.10),
                (0.08, 1.10),
                (0.85, 0.50),
                (0.085, 0.085),
                (0.20, 1.00),
                (0.09, 1.08),
            ],
        );
        assert!(results[..7].iter().all(|result| result.is_none()));
        assert_eq!(results[7], Some(90_500_000));
    }

    #[test]
    fn tracker_replaces_peak_when_stronger_station_appears_before_confirm() {
        // First peak falls for one step only, then a stronger peak takes
        // over and is the one latched.
        let mut tracker = SeekTracker::new();
        let results = feed_all(
            &mut tracker,
            91_000_000,
            &[
                (0.08, 1.10),
                (0.08, 1.10),
                (0.08, 1.10),
                (0.08, 1.10),
                (0.50, 0.60),
                (0.18, 0.95),
                (0.85, 0.50),
                (0.45, 0.70),
                (0.15, 1.00),
            ],
        );
        assert!(results[..8].iter().all(|result| result.is_none()));
        assert_eq!(results[8], Some(91_600_000));
    }

    #[test]
    fn readings_divergence_detects_new_frequency_arrival() {
        // Same content: no divergence.
        assert!(!readings_diverged((0.08, 1.10), (0.085, 1.05)));
        // Magnitude jump (noise -> station) and drop (station -> noise).
        assert!(readings_diverged((0.08, 1.10), (0.20, 1.05)));
        assert!(readings_diverged((0.50, 0.50), (0.08, 1.10)));
        // Quieting-only change (low-gain server weak station).
        assert!(readings_diverged((0.008, 0.95), (0.012, 0.62)));
        // No baseline: never diverged.
        assert!(!readings_diverged((0.0, 0.0), (0.5, 0.5)));
    }

    #[test]
    fn seek_frequency_steps_and_wraps_at_band_edges() {
        assert_eq!(
            next_seek_frequency(98_300_000, SeekDirection::Next),
            98_400_000
        );
        assert_eq!(
            next_seek_frequency(98_300_000, SeekDirection::Prev),
            98_200_000
        );
        assert_eq!(
            next_seek_frequency(FM_MAX_HZ, SeekDirection::Next),
            FM_MIN_HZ
        );
        assert_eq!(
            next_seek_frequency(FM_MIN_HZ, SeekDirection::Prev),
            FM_MAX_HZ
        );
    }
}
