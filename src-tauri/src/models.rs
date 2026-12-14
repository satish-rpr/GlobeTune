use serde::{Deserialize, Serialize};

pub const FM_MIN_HZ: u32 = 87_500_000;
pub const FM_MAX_HZ: u32 = 108_000_000;
pub const FM_STEP_HZ: u32 = 100_000;
pub const FM_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_FREQUENCY_HZ: u32 = 98_500_000;
pub const DEFAULT_HOST: &str = "192.168.0.101";
pub const DEFAULT_PORT_RTL_TCP: u16 = 1234;
pub const DEFAULT_PORT_SPY_SERVER: u16 = 5555;
pub const SAMPLE_RATE_HZ: u32 = 250_000;

/// Wire protocol a tuner profile talks to its SDR server.
///
/// `RtlTcp` is the serde default so settings files saved before SpyServer
/// support existed (which have no `protocol` field and point at a canonical
/// `rtl_tcp` server) keep working unchanged. New profiles created in the app
/// default to `SpyServer` — see `TunerProfile::new`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ServerProtocol {
    // Explicit wire name: snake_case would produce "spy_server", but the
    // frontend (and persisted settings) use "spyserver". The alias keeps
    // any file written by a build with the snake_case name readable.
    #[serde(rename = "spyserver", alias = "spy_server")]
    SpyServer,
    #[default]
    RtlTcp,
}

impl ServerProtocol {
    pub fn default_port(self) -> u16 {
        match self {
            Self::SpyServer => DEFAULT_PORT_SPY_SERVER,
            Self::RtlTcp => DEFAULT_PORT_RTL_TCP,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct StationLocation {
    #[serde(default)]
    pub city: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub country: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Station {
    #[serde(default)]
    pub id: String,
    pub name: String,
    pub frequency_hz: u32,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub genre: String,
    #[serde(default)]
    pub call_sign: String,
    #[serde(default)]
    pub rds_name: String,
    #[serde(default)]
    pub location: StationLocation,
    #[serde(default)]
    pub logo_url: String,
    #[serde(default)]
    pub website_url: String,
    #[serde(default)]
    pub stream_url: String,
    #[serde(default)]
    pub favorite: bool,
}

#[cfg(test)]
impl Station {
    pub fn new(name: String, frequency_hz: u32) -> Self {
        Self {
            id: String::new(),
            name,
            frequency_hz,
            notes: String::new(),
            genre: String::new(),
            call_sign: String::new(),
            rds_name: String::new(),
            location: StationLocation::default(),
            logo_url: String::new(),
            website_url: String::new(),
            stream_url: String::new(),
            favorite: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TunerProfile {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub protocol: ServerProtocol,
    #[serde(default = "default_frequency")]
    pub current_frequency_hz: u32,
    #[serde(default = "default_volume")]
    pub volume: f32,
    #[serde(default = "default_true")]
    pub rtl_agc: bool,
    #[serde(default = "default_true")]
    pub tuner_agc: bool,
    #[serde(default)]
    pub active_station_id: Option<String>,
    #[serde(default)]
    pub stations: Vec<Station>,
}

fn default_frequency() -> u32 {
    DEFAULT_FREQUENCY_HZ
}

fn default_volume() -> f32 {
    0.65
}

fn default_true() -> bool {
    true
}

impl TunerProfile {
    pub fn new(id: String, name: String) -> Self {
        Self {
            id,
            name,
            host: DEFAULT_HOST.to_string(),
            port: DEFAULT_PORT_SPY_SERVER,
            protocol: ServerProtocol::SpyServer,
            current_frequency_hz: DEFAULT_FREQUENCY_HZ,
            volume: default_volume(),
            rtl_agc: true,
            tuner_agc: true,
            active_station_id: None,
            stations: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AppState {
    pub schema_version: u32,
    pub active_tuner_id: String,
    pub tuners: Vec<TunerProfile>,
}

impl Default for AppState {
    fn default() -> Self {
        let id = "tuner-1".to_string();
        Self {
            schema_version: FM_SCHEMA_VERSION,
            active_tuner_id: id.clone(),
            tuners: vec![TunerProfile::new(id, "Living room RTL-SDR".to_string())],
        }
    }
}

impl AppState {
    pub fn normalize(mut self) -> Self {
        self.schema_version = FM_SCHEMA_VERSION;
        if self.tuners.is_empty() {
            return Self::default();
        }

        for tuner in &mut self.tuners {
            if tuner.name.trim().is_empty() {
                tuner.name = "RTL-SDR Tuner".to_string();
            }
            tuner.host = tuner.host.trim().to_string();
            if tuner.host.is_empty() {
                tuner.host = DEFAULT_HOST.to_string();
            }
            if tuner.port == 0 {
                tuner.port = tuner.protocol.default_port();
            }
            tuner.current_frequency_hz = snap_fm_frequency(tuner.current_frequency_hz);
            tuner.volume = if tuner.volume.is_finite() {
                tuner.volume.clamp(0.0, 1.0)
            } else {
                default_volume()
            };
            if let Some(active_id) = &tuner.active_station_id
                && !tuner
                    .stations
                    .iter()
                    .any(|station| &station.id == active_id)
            {
                tuner.active_station_id = None;
            }
        }

        if !self
            .tuners
            .iter()
            .any(|tuner| tuner.id == self.active_tuner_id)
        {
            self.active_tuner_id = self.tuners[0].id.clone();
        }
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionState {
    Disconnected,
    Connecting,
    Connected,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionStatus {
    pub state: ConnectionState,
    pub message: Option<String>,
    pub tuner_id: Option<String>,
    pub server: Option<String>,
    /// rtl_tcp tuner type, or SpyServer device type (1=Airspy One, 2=Airspy
    /// HF+, 3=RTL-SDR) depending on the tuner's protocol.
    pub tuner_type: Option<u32>,
    /// rtl_tcp gain-step count, or SpyServer `MaximumGainIndex`.
    pub tuner_gain_count: Option<u32>,
    /// IQ sample rate actually negotiated with the server (250 kHz for
    /// rtl_tcp; the decimated SpyServer rate otherwise, e.g. 300 kHz).
    pub iq_sample_rate_hz: Option<u32>,
}

impl ConnectionStatus {
    pub fn disconnected() -> Self {
        Self {
            state: ConnectionState::Disconnected,
            message: None,
            tuner_id: None,
            server: None,
            tuner_type: None,
            tuner_gain_count: None,
            iq_sample_rate_hz: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct RadioSignalStatus {
    pub stereo: bool,
    pub stereo_blend: f32,
    /// Combined station-strength estimate in 0.0..=1.0 (IQ magnitude +
    /// FM quieting; see `StereoFmPipeline::signal_strength`).
    pub signal_strength: f32,
    /// IQ samples processed since the last retune/reset. Seek uses this to
    /// know a strength reading really belongs to the newly tuned frequency
    /// (important over high-latency forwarded links).
    pub samples_since_tune: u64,
    /// RMS IQ magnitude since the last retune (seek cue: ~0.05–0.11 noise
    /// vs 0.48+ on-station at fixed gain 29; ratios matter, not absolutes).
    pub iq_mag_rms: f32,
    /// RMS discriminator (MPX) output since the last retune (seek cue:
    /// ~1.1 on noise, dropping on FM capture / quieting).
    pub mpx_rms: f32,
    pub rds_available: bool,
    pub rds_pi: String,
    pub rds_ps: String,
    pub rds_radio_text: String,
    pub rds_pty: Option<u8>,
    pub rds_pty_name: String,
}

/// Direction for seek operations (`"next"` scans up, `"prev"` scans down).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SeekDirection {
    Next,
    Prev,
}

/// Progress state of a running (or last completed) seek scan.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct SeekStatus {
    pub scanning: bool,
    pub tuner_id: Option<String>,
    pub direction: Option<SeekDirection>,
    /// Frequency currently being measured while scanning.
    pub frequency_hz: Option<u32>,
    /// Frequency latched by the most recent successful seek.
    pub found_frequency_hz: Option<u32>,
}

pub fn is_fm_frequency(frequency_hz: u32) -> bool {
    (FM_MIN_HZ..=FM_MAX_HZ).contains(&frequency_hz)
}

pub fn snap_fm_frequency(frequency_hz: u32) -> u32 {
    let clamped = frequency_hz.clamp(FM_MIN_HZ, FM_MAX_HZ);
    let snapped = ((clamped + FM_STEP_HZ / 2) / FM_STEP_HZ) * FM_STEP_HZ;
    snapped.clamp(FM_MIN_HZ, FM_MAX_HZ)
}

pub fn validate_fm_frequency(frequency_hz: u32) -> Result<(), String> {
    if !is_fm_frequency(frequency_hz) {
        return Err(format!(
            "FM frequency must be between {:.1} and {:.1} MHz",
            FM_MIN_HZ as f64 / 1_000_000.0,
            FM_MAX_HZ as f64 / 1_000_000.0
        ));
    }
    Ok(())
}

pub fn validate_station_name(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Station name is required".to_string());
    }
    if trimmed.chars().count() > 120 {
        return Err("Station name must be 120 characters or fewer".to_string());
    }
    Ok(trimmed.to_string())
}

pub fn validate_tuner_name(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Tuner name is required".to_string());
    }
    if trimmed.chars().count() > 120 {
        return Err("Tuner name must be 120 characters or fewer".to_string());
    }
    Ok(trimmed.to_string())
}

pub fn validate_host(host: &str) -> Result<String, String> {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return Err("Server IP address or hostname is required".to_string());
    }
    if trimmed.chars().count() > 255 || trimmed.chars().any(char::is_whitespace) {
        return Err("Server address is invalid".to_string());
    }
    Ok(trimmed.to_string())
}

pub fn validate_port(port: u16) -> Result<u16, String> {
    if port == 0 {
        return Err("Port must be between 1 and 65535".to_string());
    }
    Ok(port)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snaps_and_clamps_to_fm_band() {
        assert_eq!(snap_fm_frequency(0), FM_MIN_HZ);
        assert_eq!(snap_fm_frequency(FM_MAX_HZ + 1000), FM_MAX_HZ);
        assert_eq!(snap_fm_frequency(98_549_999), 98_500_000);
        assert_eq!(snap_fm_frequency(98_550_000), 98_600_000);
        assert_eq!(snap_fm_frequency(88_000_000), 88_000_000);
        assert_eq!(snap_fm_frequency(88_100_000), 88_100_000);
    }

    #[test]
    fn rejects_non_fm_and_snaps_valid_fm() {
        assert!(validate_fm_frequency(100_000).is_err());
        assert!(validate_fm_frequency(FM_MAX_HZ + 1).is_err());
        assert!(validate_fm_frequency(98_500_000).is_ok());
    }

    #[test]
    fn default_profile_has_required_and_rich_fields() {
        let state = AppState::default();
        let tuner = &state.tuners[0];
        assert!(!tuner.name.is_empty());
        assert_eq!(tuner.host, DEFAULT_HOST);
        assert_eq!(tuner.port, DEFAULT_PORT_SPY_SERVER);
        assert_eq!(tuner.protocol, ServerProtocol::SpyServer);
        assert!(tuner.rtl_agc);
        assert!(tuner.tuner_agc);
        let station = Station::new("Test".into(), DEFAULT_FREQUENCY_HZ);
        assert_eq!(station.frequency_hz, DEFAULT_FREQUENCY_HZ);
        assert!(station.logo_url.is_empty());
    }

    #[test]
    fn protocol_wire_names_match_frontend() {
        // The frontend sends "spyserver" / "rtl_tcp"; serde snake_case alone
        // would produce "spy_server" for SpyServer and break save_tuner.
        assert_eq!(
            serde_json::to_string(&ServerProtocol::SpyServer).unwrap(),
            "\"spyserver\""
        );
        assert_eq!(
            serde_json::to_string(&ServerProtocol::RtlTcp).unwrap(),
            "\"rtl_tcp\""
        );
        assert_eq!(
            serde_json::from_str::<ServerProtocol>("\"spyserver\"").unwrap(),
            ServerProtocol::SpyServer
        );
        // Alias: tolerate files written with the snake_case name.
        assert_eq!(
            serde_json::from_str::<ServerProtocol>("\"spy_server\"").unwrap(),
            ServerProtocol::SpyServer
        );
        assert_eq!(
            serde_json::from_str::<ServerProtocol>("\"rtl_tcp\"").unwrap(),
            ServerProtocol::RtlTcp
        );
    }

    #[test]
    fn legacy_profile_without_protocol_defaults_to_rtl_tcp() {
        // Settings saved before SpyServer support have no `protocol` field
        // and point at a canonical rtl_tcp server on port 1234.
        let legacy = r#"{"id":"tuner-1","name":"Living room RTL-SDR","host":"192.168.0.101","port":1234,"currentFrequencyHz":98500000,"volume":0.65,"rtlAgc":true,"tunerAgc":true,"activeStationId":null,"stations":[]}"#;
        let tuner: TunerProfile = serde_json::from_str(legacy).unwrap();
        assert_eq!(tuner.protocol, ServerProtocol::RtlTcp);
        assert_eq!(tuner.port, DEFAULT_PORT_RTL_TCP);
    }

    #[test]
    fn zero_port_normalizes_to_protocol_default() {
        let mut state = AppState::default();
        state.tuners[0].port = 0;
        assert_eq!(
            state.clone().normalize().tuners[0].port,
            DEFAULT_PORT_SPY_SERVER
        );
        state.tuners[0].protocol = ServerProtocol::RtlTcp;
        assert_eq!(
            state.normalize().tuners[0].port,
            DEFAULT_PORT_RTL_TCP
        );
    }
}
