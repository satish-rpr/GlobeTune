//! Airspy SpyServer protocol client (TCP, little-endian framed messages).
//!
//! Wire format (SPYSERVER_PROTOCOL_VERSION 2.0.1700):
//! - Client commands: `u32 commandType, u32 bodySize` followed by the body.
//!   `HELLO (0)` carries `u32 protocolVersion` + the application name;
//!   `SET_SETTING (2)` carries `u32 setting, u32 value`.
//! - Server messages: a 20-byte header
//!   `u32 protocolID, u32 messageType, u32 streamType, u32 sequenceNumber,
//!   u32 bodySize` followed by the body. `messageType` low 16 bits select the
//!   payload (`DEVICE_INFO`, `UINT8_IQ`, ...); the high 16 bits of IQ
//!   messages carry the server-side digital gain in dB (signed).
//! - `DEVICE_INFO` announces the device type (3 = RTL-SDR), maximum sample
//!   rate, decimation range and gain range. The IQ rate is chosen as
//!   `MaximumSampleRate / 2^decimation`, preferring an exact 250 kHz and
//!   otherwise the smallest rate >= 250 kHz (e.g. 300 kHz from a 2.4 MHz
//!   RTL-SDR), so the FM pipeline always gets enough bandwidth.
//!
//! The AGC checkboxes have no SpyServer equivalent (the protocol exposes
//! only a gain index): tuner AGC on maps to the maximum gain index, off to
//! the conservative midpoint, and RTL AGC is a no-op. IQ is requested as
//! unsigned 8-bit with **0 dB digital gain**: decimation compensation
//! (SDR++-style `decimation * 3.01 dB`) was measured to hard-clip strong
//! carriers when packed into uint8 (pilot SNR collapsed 36→14 dB and RDS
//! vanished on a strong Detroit station), while server decimation
//! preserves carrier amplitude, so compensation buys nothing but
//! clipping. Any non-zero gain a server nevertheless reports in the IQ
//! header is still divided back out in float during conversion. Int16 IQ
//! is converted the same way if a server forces that format.
//!
//! Note: the tested SpyServer RTL-SDR backend reports `GainStageCount` 0
//! and ignores client `GAIN` settings (its `CLIENT_SYNC` kept reporting the
//! server-side `initial_gain` config value), so for RTL-SDR devices the
//! effective tuner gain currently comes from the server config.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::audio::AudioProducer;
use crate::fm::{ComplexSample, StereoFmPipeline};
use crate::models::{ConnectionState, ConnectionStatus, RadioSignalStatus, SAMPLE_RATE_HZ};
use crate::rtl_tcp::connect_tcp;

/// SpyServer protocol version 2.0.1700: `(2 << 24) | 1700`.
pub const PROTOCOL_VERSION: u32 = (2 << 24) | 1700;
pub const MAX_MESSAGE_BODY_SIZE: u32 = 1 << 20;
const HEADER_SIZE: usize = 20;
const DEVICE_INFO_SIZE: usize = 48;
const DEVICE_INFO_TIMEOUT: Duration = Duration::from_secs(5);
const FIRST_DATA_TIMEOUT: Duration = Duration::from_secs(5);
const APP_NAME: &str = "GlobeTune";

pub const CMD_HELLO: u32 = 0;
pub const CMD_SET_SETTING: u32 = 2;

pub const SETTING_STREAMING_MODE: u32 = 0;
pub const SETTING_STREAMING_ENABLED: u32 = 1;
pub const SETTING_GAIN: u32 = 2;
pub const SETTING_IQ_FORMAT: u32 = 100;
pub const SETTING_IQ_FREQUENCY: u32 = 101;
pub const SETTING_IQ_DECIMATION: u32 = 102;
pub const SETTING_IQ_DIGITAL_GAIN: u32 = 103;

pub const STREAM_MODE_IQ_ONLY: u32 = 1;
pub const STREAM_FORMAT_UINT8: u32 = 1;

const MSG_DEVICE_INFO: u32 = 0;
const MSG_UINT8_IQ: u32 = 100;
const MSG_INT16_IQ: u32 = 101;
const MSG_INT24_IQ: u32 = 102;
const MSG_FLOAT_IQ: u32 = 103;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceInfo {
    pub device_type: u32,
    pub device_serial: u32,
    pub maximum_sample_rate: u32,
    pub maximum_bandwidth: u32,
    pub decimation_stage_count: u32,
    pub gain_stage_count: u32,
    pub maximum_gain_index: u32,
    pub minimum_frequency: u32,
    pub maximum_frequency: u32,
    pub resolution: u32,
    pub minimum_iq_decimation: u32,
    pub forced_iq_format: u32,
}

impl DeviceInfo {
    pub fn parse(body: &[u8]) -> Option<Self> {
        if body.len() < DEVICE_INFO_SIZE {
            return None;
        }
        let word = |index: usize| {
            u32::from_le_bytes([
                body[index * 4],
                body[index * 4 + 1],
                body[index * 4 + 2],
                body[index * 4 + 3],
            ])
        };
        Some(Self {
            device_type: word(0),
            device_serial: word(1),
            maximum_sample_rate: word(2),
            maximum_bandwidth: word(3),
            decimation_stage_count: word(4),
            gain_stage_count: word(5),
            maximum_gain_index: word(6),
            minimum_frequency: word(7),
            maximum_frequency: word(8),
            resolution: word(9),
            minimum_iq_decimation: word(10),
            forced_iq_format: word(11),
        })
    }
}

/// Picks `(decimation exponent, IQ sample rate)` targeting `target_hz`:
/// an exact match if available, else the smallest rate >= target, else the
/// largest rate the device offers.
pub fn choose_decimation(
    info: &DeviceInfo,
    target_hz: u32,
) -> Option<(u32, u32)> {
    if info.maximum_sample_rate == 0 {
        return None;
    }
    let mut best_at_or_above: Option<(u32, u32)> = None;
    let mut largest: Option<(u32, u32)> = None;
    for exponent in info.minimum_iq_decimation..=info.decimation_stage_count {
        let rate = info.maximum_sample_rate >> exponent.min(31);
        if rate == 0 {
            continue;
        }
        if rate == target_hz {
            return Some((exponent, rate));
        }
        if rate >= target_hz
            && best_at_or_above.is_none_or(|(_, best)| rate < best)
        {
            best_at_or_above = Some((exponent, rate));
        }
        if largest.is_none_or(|(_, best)| rate > best) {
            largest = Some((exponent, rate));
        }
    }
    best_at_or_above.or(largest)
}

/// SpyServer has no AGC toggle, only a gain index: tuner AGC on selects the
/// maximum gain, off the same conservative midpoint used for manual
/// rtl_tcp gain.
pub fn gain_index(maximum_gain_index: u32, tuner_agc: bool) -> u32 {
    if tuner_agc {
        maximum_gain_index
    } else {
        maximum_gain_index / 2
    }
}

pub fn command_bytes(command_type: u32, body: &[u8]) -> Vec<u8> {
    let mut packet = Vec::with_capacity(8 + body.len());
    packet.extend_from_slice(&command_type.to_le_bytes());
    packet.extend_from_slice(&(body.len() as u32).to_le_bytes());
    packet.extend_from_slice(body);
    packet
}

pub fn hello_bytes(app_name: &str) -> Vec<u8> {
    let mut body = Vec::with_capacity(4 + app_name.len());
    body.extend_from_slice(&PROTOCOL_VERSION.to_le_bytes());
    body.extend_from_slice(app_name.as_bytes());
    command_bytes(CMD_HELLO, &body)
}

pub fn setting_bytes(setting: u32, value: u32) -> Vec<u8> {
    let mut body = Vec::with_capacity(8);
    body.extend_from_slice(&setting.to_le_bytes());
    body.extend_from_slice(&value.to_le_bytes());
    command_bytes(CMD_SET_SETTING, &body)
}

fn gain_linear(gain_db: i16) -> f32 {
    if gain_db == 0 {
        return 1.0;
    }
    let gain = 10f32.powf(f32::from(gain_db) / 20.0);
    if gain > 0.0 && gain.is_finite() {
        gain
    } else {
        1.0
    }
}

/// Converts uint8 IQ to float complex samples, dividing out the server-side
/// digital gain reported in the message header (SDR++ semantics), so the FM
/// pipeline amplitude matches the rtl_tcp path at full float precision.
pub fn uint8_iq_to_complex(body: &[u8], gain_db: i16) -> Vec<ComplexSample> {
    let gain = gain_linear(gain_db);
    body.as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            ComplexSample::new(
                (f32::from(pair[0]) - 128.0) / (128.0 * gain),
                (f32::from(pair[1]) - 128.0) / (128.0 * gain),
            )
        })
        .collect()
}

/// Converts little-endian int16 IQ to float complex samples (used when a
/// server forces the int16 stream format), with the same gain undo.
pub fn int16_iq_to_complex(body: &[u8], gain_db: i16) -> Vec<ComplexSample> {
    let gain = gain_linear(gain_db);
    let mut samples = Vec::with_capacity(body.len() / 4);
    for pair in body.as_chunks::<4>().0 {
        let re = i16::from_le_bytes([pair[0], pair[1]]);
        let im = i16::from_le_bytes([pair[2], pair[3]]);
        samples.push(ComplexSample::new(
            f32::from(re) / (32_768.0 * gain),
            f32::from(im) / (32_768.0 * gain),
        ));
    }
    samples
}

#[derive(Debug)]
enum SpyCommand {
    Bytes(Vec<u8>),
    Disconnect,
}

pub struct SessionHandle {
    tuner_id: String,
    device_type: u32,
    maximum_gain_index: u32,
    iq_sample_rate_hz: u32,
    command_sender: mpsc::Sender<SpyCommand>,
    stop: Arc<AtomicBool>,
    reset_pipeline: Arc<AtomicBool>,
    shutdown: TcpStream,
    writer_thread: Option<JoinHandle<()>>,
    reader_thread: Option<JoinHandle<()>>,
    first_data_rx: Option<mpsc::Receiver<()>>,
}

impl SessionHandle {
    #[allow(clippy::too_many_arguments)]
    pub fn connect(
        tuner_id: String,
        host: &str,
        port: u16,
        center_frequency_hz: u32,
        _rtl_agc: bool,
        tuner_agc: bool,
        audio: AudioProducer,
        output_rate_hz: u32,
        status: Arc<Mutex<ConnectionStatus>>,
        signal_status: Arc<Mutex<RadioSignalStatus>>,
    ) -> Result<Self, String> {
        let server = format!("{host}:{port}");
        // No socket read timeout: the reader thread blocks in read_exact and
        // is woken by socket shutdown on disconnect. The device-info and
        // first-data waits below enforce their own timeouts via channels.
        let stream = connect_tcp(host, port)?;

        let mut reader_stream = stream
            .try_clone()
            .map_err(|error| format!("Could not clone input stream: {error}"))?;
        let mut writer_stream = stream
            .try_clone()
            .map_err(|error| format!("Could not clone output stream: {error}"))?;
        let shutdown = stream
            .try_clone()
            .map_err(|error| format!("Could not clone shutdown stream: {error}"))?;

        let stop = Arc::new(AtomicBool::new(false));
        let reset_pipeline = Arc::new(AtomicBool::new(false));
        let (command_sender, command_receiver) = mpsc::channel::<SpyCommand>();
        let (first_data_sender, first_data_rx) = mpsc::channel::<()>();
        let (device_info_sender, device_info_rx) = mpsc::channel::<DeviceInfo>();

        let writer_thread = std::thread::Builder::new()
            .name("globetune-spyserver-writer".into())
            .spawn(move || {
                while let Ok(command) = command_receiver.recv() {
                    match command {
                        SpyCommand::Bytes(bytes) => {
                            if writer_stream.write_all(&bytes).is_err() {
                                break;
                            }
                        }
                        SpyCommand::Disconnect => break,
                    }
                }
                let _ = writer_stream.shutdown(Shutdown::Both);
            })
            .map_err(|error| format!("Could not start SpyServer writer: {error}"))?;

        let reader_stop = Arc::clone(&stop);
        let reader_reset = Arc::clone(&reset_pipeline);
        let reader_status = Arc::clone(&status);
        let reader_signal_status = Arc::clone(&signal_status);
        let reader_tuner_id = tuner_id.clone();
        let reader_server = server.clone();
        let reader_thread = std::thread::Builder::new()
            .name("globetune-spyserver-reader".into())
            .spawn(move || {
                let mut pipeline: Option<StereoFmPipeline> = None;
                let mut device_info_sender = Some(device_info_sender);
                let mut pcm_output: Vec<f32> = Vec::new();
                let mut read_error: Option<String> = None;
                let mut first_data_signaled = false;
                let mut header = [0u8; HEADER_SIZE];

                'read_loop: while !reader_stop.load(Ordering::Relaxed) {
                    if reader_stream.read_exact(&mut header).is_err() {
                        if !reader_stop.load(Ordering::Relaxed) {
                            read_error = Some(format!(
                                "SpyServer stream from {reader_server} ended or read failed. \
                                 Check the SpyServer server and SDR device."
                            ));
                        }
                        break;
                    }
                    let message_type = u32::from_le_bytes([
                        header[4],
                        header[5],
                        header[6],
                        header[7],
                    ]);
                    let body_size = u32::from_le_bytes([
                        header[16],
                        header[17],
                        header[18],
                        header[19],
                    ]) as usize;
                    if body_size as u32 > MAX_MESSAGE_BODY_SIZE {
                        read_error = Some(format!(
                            "SpyServer sent an oversized message ({body_size} bytes) from {reader_server}."
                        ));
                        break;
                    }
                    let mut body = vec![0u8; body_size];
                    if reader_stream.read_exact(&mut body).is_err() {
                        if !reader_stop.load(Ordering::Relaxed) {
                            read_error = Some(format!(
                                "SpyServer stream from {reader_server} ended or read failed. \
                                 Check the SpyServer server and SDR device."
                            ));
                        }
                        break;
                    }

                    let kind = message_type & 0xFFFF;
                    let flags = (message_type >> 16) as u16 as i16;
                    match kind {
                        MSG_DEVICE_INFO => {
                            if let Some(info) = DeviceInfo::parse(&body) {
                                if let Some(rate) = choose_decimation(&info, SAMPLE_RATE_HZ).map(|(_, rate)| rate)
                                    && pipeline.is_none()
                                {
                                    pipeline = Some(StereoFmPipeline::new(
                                        rate,
                                        output_rate_hz.max(1),
                                    ));
                                }
                                if let Some(sender) = device_info_sender.take() {
                                    let _ = sender.send(info);
                                }
                            }
                        }
                        MSG_UINT8_IQ | MSG_INT16_IQ => {
                            let Some(active_pipeline) = pipeline.as_mut() else {
                                continue 'read_loop;
                            };
                            if reader_reset.swap(false, Ordering::Relaxed) {
                                active_pipeline.reset();
                            }
                            let iq = if kind == MSG_UINT8_IQ {
                                uint8_iq_to_complex(&body, flags)
                            } else {
                                int16_iq_to_complex(&body, flags)
                            };
                            pcm_output.clear();
                            active_pipeline.process_complex_samples(&iq, &mut pcm_output);
                            if let Ok(mut signal) = reader_signal_status.lock() {
                                *signal = active_pipeline.signal_status();
                            }
                            audio.push_samples(&pcm_output);
                            if !first_data_signaled {
                                first_data_signaled = true;
                                let _ = first_data_sender.send(());
                            }
                        }
                        MSG_INT24_IQ | MSG_FLOAT_IQ => {
                            read_error = Some(
                                "SpyServer sent an IQ format GlobeTune cannot decode \
                                 (expected uint8 IQ)."
                                    .to_string(),
                            );
                            break;
                        }
                        _ => {
                            // CLIENT_SYNC / PONG / READ_SETTING / FFT / AF:
                            // parsed and discarded; GlobeTune streams IQ only.
                        }
                    }
                }

                if let Some(error) = read_error
                    && let Ok(mut status) = reader_status.lock()
                {
                    *status = ConnectionStatus {
                        state: ConnectionState::Error,
                        message: Some(error),
                        tuner_id: Some(reader_tuner_id),
                        server: Some(reader_server),
                        tuner_type: None,
                        tuner_gain_count: None,
                        iq_sample_rate_hz: None,
                    };
                    if let Ok(mut signal) = reader_signal_status.lock() {
                        *signal = RadioSignalStatus::default();
                    }
                }
            })
            .map_err(|error| format!("Could not start SpyServer reader: {error}"))?;

        // Everything below that can fail must tear the threads down cleanly.
        let fail = |command_sender: &mpsc::Sender<SpyCommand>,
                    stop: &AtomicBool,
                    shutdown: &TcpStream,
                    writer: Option<JoinHandle<()>>,
                    reader: Option<JoinHandle<()>>| {
            let _ = command_sender.send(SpyCommand::Disconnect);
            if let Some(writer) = writer {
                let _ = writer.join();
            }
            stop.store(true, Ordering::Relaxed);
            let _ = shutdown.shutdown(Shutdown::Both);
            if let Some(reader) = reader {
                let _ = reader.join();
            }
        };

        let hello_error = command_sender
            .send(SpyCommand::Bytes(hello_bytes(APP_NAME)))
            .map_err(|error| format!("Could not queue SpyServer handshake: {error}"));
        if let Err(error) = hello_error {
            fail(
                &command_sender,
                &stop,
                &shutdown,
                Some(writer_thread),
                Some(reader_thread),
            );
            return Err(error);
        }

        let info = match device_info_rx.recv_timeout(DEVICE_INFO_TIMEOUT) {
            Ok(info) => info,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                fail(
                    &command_sender,
                    &stop,
                    &shutdown,
                    Some(writer_thread),
                    Some(reader_thread),
                );
                return Err(format!(
                    "Connected to {server}, but the SpyServer did not send device \
                     information. Check the SpyServer server and SDR device."
                ));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                fail(
                    &command_sender,
                    &stop,
                    &shutdown,
                    // Writer may already be gone; join is harmless either way.
                    Some(writer_thread),
                    Some(reader_thread),
                );
                return Err(format!(
                    "Connection to {server} closed before the SpyServer sent \
                     device information."
                ));
            }
        };

        let Some((decimation, iq_sample_rate_hz)) =
            choose_decimation(&info, SAMPLE_RATE_HZ)
        else {
            fail(
                &command_sender,
                &stop,
                &shutdown,
                Some(writer_thread),
                Some(reader_thread),
            );
            return Err(format!(
                "SpyServer at {server} reported no usable IQ sample rate \
                 (maximum sample rate {} Hz).",
                info.maximum_sample_rate
            ));
        };

        let mut session = Self {
            tuner_id,
            device_type: info.device_type,
            maximum_gain_index: info.maximum_gain_index,
            iq_sample_rate_hz,
            command_sender,
            stop,
            reset_pipeline,
            shutdown,
            writer_thread: Some(writer_thread),
            reader_thread: Some(reader_thread),
            first_data_rx: Some(first_data_rx),
        };

        let settings_error = (|| -> Result<(), String> {
            session.send_setting(SETTING_IQ_FORMAT, STREAM_FORMAT_UINT8)?;
            session.send_setting(SETTING_IQ_DECIMATION, decimation)?;
            session.send_setting(SETTING_IQ_FREQUENCY, center_frequency_hz)?;
            session.send_setting(SETTING_STREAMING_MODE, STREAM_MODE_IQ_ONLY)?;
            session.send_setting(
                SETTING_GAIN,
                gain_index(info.maximum_gain_index, tuner_agc),
            )?;
            // 0 dB digital gain: decimation compensation clips strong
            // carriers when packed into uint8 (measured pilot/RDS SNR
            // collapse); server decimation preserves carrier amplitude.
            session.send_setting(SETTING_IQ_DIGITAL_GAIN, 0)?;
            session.send_setting(SETTING_STREAMING_ENABLED, 1)?;
            Ok(())
        })();
        if let Err(error) = settings_error {
            session.disconnect();
            return Err(error);
        }
        if let Err(error) = session.wait_for_first_data(&server) {
            session.disconnect();
            return Err(error);
        }
        Ok(session)
    }

    fn wait_for_first_data(&mut self, server: &str) -> Result<(), String> {
        let Some(receiver) = self.first_data_rx.take() else {
            return Ok(());
        };
        match receiver.recv_timeout(FIRST_DATA_TIMEOUT) {
            Ok(()) => Ok(()),
            Err(_) => Err(format!(
                "Connected to {server}, but no IQ samples arrived; the SpyServer \
                 stream ended or read failed. Check the SpyServer server and SDR device."
            )),
        }
    }

    pub fn tuner_id(&self) -> &str {
        &self.tuner_id
    }

    pub fn tuner_type(&self) -> u32 {
        self.device_type
    }

    pub fn tuner_gain_count(&self) -> u32 {
        self.maximum_gain_index
    }

    pub fn iq_sample_rate_hz(&self) -> u32 {
        self.iq_sample_rate_hz
    }

    pub fn send_setting(&self, setting: u32, value: u32) -> Result<(), String> {
        self.command_sender
            .send(SpyCommand::Bytes(setting_bytes(setting, value)))
            .map_err(|error| format!("Could not queue SpyServer command: {error}"))
    }

    pub fn set_frequency(&self, frequency_hz: u32) -> Result<(), String> {
        let result = self.send_setting(SETTING_IQ_FREQUENCY, frequency_hz);
        if result.is_ok() {
            self.reset_pipeline.store(true, Ordering::Relaxed);
        }
        result
    }

    /// SpyServer has no RTL AGC setting (that is an rtl_tcp/librtlsdr
    /// control), so the persisted checkbox is a no-op for this protocol.
    pub fn set_rtl_agc(&self, _enabled: bool) -> Result<(), String> {
        Ok(())
    }

    pub fn set_tuner_agc(&self, enabled: bool) -> Result<(), String> {
        self.send_setting(
            SETTING_GAIN,
            gain_index(self.maximum_gain_index, enabled),
        )
    }

    pub fn disconnect(mut self) {
        let _ = self.command_sender.send(SpyCommand::Disconnect);
        if let Some(writer_thread) = self.writer_thread.take() {
            let _ = writer_thread.join();
        }
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.shutdown.shutdown(Shutdown::Both);
        if let Some(reader_thread) = self.reader_thread.take() {
            let _ = reader_thread.join();
        }
    }
}

impl Drop for SessionHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.shutdown.shutdown(Shutdown::Both);
        let _ = self.command_sender.send(SpyCommand::Disconnect);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device_info(maximum_sample_rate: u32, min_decimation: u32, stages: u32) -> DeviceInfo {
        DeviceInfo {
            device_type: 3,
            device_serial: 0x1234,
            maximum_sample_rate,
            maximum_bandwidth: maximum_sample_rate,
            decimation_stage_count: stages,
            gain_stage_count: 29,
            maximum_gain_index: 28,
            minimum_frequency: 0,
            maximum_frequency: 1_700_000_000,
            resolution: 1,
            minimum_iq_decimation: min_decimation,
            forced_iq_format: 0,
        }
    }

    fn device_info_body(info: &DeviceInfo) -> Vec<u8> {
        let mut body = Vec::with_capacity(DEVICE_INFO_SIZE);
        for word in [
            info.device_type,
            info.device_serial,
            info.maximum_sample_rate,
            info.maximum_bandwidth,
            info.decimation_stage_count,
            info.gain_stage_count,
            info.maximum_gain_index,
            info.minimum_frequency,
            info.maximum_frequency,
            info.resolution,
            info.minimum_iq_decimation,
            info.forced_iq_format,
        ] {
            body.extend_from_slice(&word.to_le_bytes());
        }
        body
    }

    fn server_message(message_type: u32, body: &[u8]) -> Vec<u8> {
        let mut message = Vec::with_capacity(HEADER_SIZE + body.len());
        message.extend_from_slice(&PROTOCOL_VERSION.to_le_bytes());
        message.extend_from_slice(&message_type.to_le_bytes());
        message.extend_from_slice(&1u32.to_le_bytes());
        message.extend_from_slice(&0u32.to_le_bytes());
        message.extend_from_slice(&(body.len() as u32).to_le_bytes());
        message.extend_from_slice(body);
        message
    }

    #[test]
    fn hello_and_setting_packets_are_little_endian() {
        let hello = hello_bytes("GlobeTune");
        assert_eq!(&hello[0..4], &CMD_HELLO.to_le_bytes());
        assert_eq!(&hello[4..8], &13u32.to_le_bytes());
        assert_eq!(&hello[8..12], &PROTOCOL_VERSION.to_le_bytes());
        assert_eq!(&hello[12..], b"GlobeTune");

        let setting = setting_bytes(SETTING_IQ_FREQUENCY, 98_500_000);
        assert_eq!(&setting[0..4], &CMD_SET_SETTING.to_le_bytes());
        assert_eq!(&setting[4..8], &8u32.to_le_bytes());
        assert_eq!(&setting[8..12], &SETTING_IQ_FREQUENCY.to_le_bytes());
        assert_eq!(&setting[12..16], &98_500_000u32.to_le_bytes());
    }

    #[test]
    fn parses_device_info() {
        let info = device_info(2_400_000, 0, 4);
        let parsed = DeviceInfo::parse(&device_info_body(&info)).unwrap();
        assert_eq!(parsed, info);
        assert!(DeviceInfo::parse(&[0u8; 12]).is_none());
    }

    #[test]
    fn decimation_prefers_exact_then_smallest_rate_at_or_above_target() {
        // 2.4 MHz RTL-SDR: 2.4M/1.2M/600k/300k/150k -> 300k (smallest >= 250k).
        assert_eq!(
            choose_decimation(&device_info(2_400_000, 0, 4), SAMPLE_RATE_HZ),
            Some((3, 300_000))
        );
        // 2.0 MHz device: /8 is exactly 250 kHz.
        assert_eq!(
            choose_decimation(&device_info(2_000_000, 0, 4), SAMPLE_RATE_HZ),
            Some((3, 250_000))
        );
        // Minimum decimation exponent narrows the choices.
        assert_eq!(
            choose_decimation(&device_info(2_400_000, 2, 4), SAMPLE_RATE_HZ),
            Some((3, 300_000))
        );
        // Every rate below target -> largest available.
        assert_eq!(
            choose_decimation(&device_info(480_000, 0, 2), SAMPLE_RATE_HZ),
            Some((0, 480_000))
        );
        assert_eq!(
            choose_decimation(&device_info(200_000, 0, 1), SAMPLE_RATE_HZ),
            Some((0, 200_000))
        );
        assert_eq!(choose_decimation(&device_info(0, 0, 4), SAMPLE_RATE_HZ), None);
    }

    #[test]
    fn gain_index_maps_tuner_agc_to_max_and_manual_to_midpoint() {
        assert_eq!(gain_index(28, true), 28);
        assert_eq!(gain_index(28, false), 14);
        assert_eq!(gain_index(29, false), 14);
        assert_eq!(gain_index(0, true), 0);
    }

    #[test]
    fn uint8_iq_converts_to_complex_with_gain_undone_in_float() {
        // (128, 255) at 0 dB -> (0, 127/128); at +20 dB the server scaled
        // samples by 10x, so the same bytes convert 10x smaller.
        let body = [128u8, 255, 28, 128];
        let plain = uint8_iq_to_complex(&body, 0);
        assert!((plain[0].re - 0.0).abs() < 1e-6);
        assert!((plain[0].im - 127.0 / 128.0).abs() < 1e-6);
        assert!((plain[1].re - (-100.0 / 128.0)).abs() < 1e-6);
        let scaled = uint8_iq_to_complex(&body, 20);
        assert!((scaled[0].im - 127.0 / 1280.0).abs() < 1e-6);
        assert!((scaled[1].re - (-100.0 / 1280.0)).abs() < 1e-6);
    }

    #[test]
    fn int16_iq_converts_to_complex() {
        let mut body = Vec::new();
        for sample in [0i16, 32_767, -32_768, 256] {
            body.extend_from_slice(&sample.to_le_bytes());
        }
        let converted = int16_iq_to_complex(&body, 0);
        assert_eq!(converted.len(), 2);
        assert!((converted[0].re - 0.0).abs() < 1e-6);
        assert!((converted[0].im - 32_767.0 / 32_768.0).abs() < 1e-6);
        assert!((converted[1].re - -1.0).abs() < 1e-6);
        assert!((converted[1].im - 256.0 / 32_768.0).abs() < 1e-6);
    }

    fn read_command(socket: &mut impl Read) -> Option<(u32, Vec<u8>)> {
        let mut header = [0u8; 8];
        socket.read_exact(&mut header).ok()?;
        let command = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
        let size = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
        let mut body = vec![0u8; size];
        socket.read_exact(&mut body).ok()?;
        Some((command, body))
    }

    fn setting_of(body: &[u8]) -> (u32, u32) {
        (
            u32::from_le_bytes([body[0], body[1], body[2], body[3]]),
            u32::from_le_bytes([body[4], body[5], body[6], body[7]]),
        )
    }

    #[test]
    fn mock_spyserver_receives_canonical_settings() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let info = device_info(2_400_000, 0, 4);
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let (command, body) = read_command(&mut socket).expect("hello");
            assert_eq!(command, CMD_HELLO);
            assert_eq!(&body[0..4], &PROTOCOL_VERSION.to_le_bytes());
            assert_eq!(&body[4..], b"GlobeTune");

            socket
                .write_all(&server_message(MSG_DEVICE_INFO, &device_info_body(&info)))
                .unwrap();

            let mut settings = Vec::new();
            let mut streaming = false;
            while let Some((command, body)) = read_command(&mut socket) {
                if command != CMD_SET_SETTING {
                    continue;
                }
                let setting = setting_of(&body);
                settings.push(setting);
                if setting == (SETTING_STREAMING_ENABLED, 1) && !streaming {
                    streaming = true;
                    let mut iq_socket = socket.try_clone().unwrap();
                    let chunk = server_message(MSG_UINT8_IQ, &vec![128u8; 8192]);
                    // Small burst only: closing the client socket with unread
                    // IQ buffered can RST-discard settings still in this
                    // server's receive buffer (same caveat as the rtl_tcp
                    // mock test).
                    std::thread::spawn(move || {
                        for _ in 0..16 {
                            if iq_socket.write_all(&chunk).is_err() {
                                break;
                            }
                        }
                    });
                }
            }
            settings
        });

        let status = Arc::new(Mutex::new(ConnectionStatus::disconnected()));
        let session = SessionHandle::connect(
            "test".into(),
            "127.0.0.1",
            port,
            98_500_000,
            true,
            true,
            AudioProducer::discarding(),
            48_000,
            status,
            Arc::new(Mutex::new(RadioSignalStatus::default())),
        )
        .unwrap();
        assert_eq!(session.tuner_type(), 3);
        assert_eq!(session.tuner_gain_count(), 28);
        assert_eq!(session.iq_sample_rate_hz(), 300_000);

        let retuned = 105_700_000;
        session.set_frequency(retuned).unwrap();
        session.set_tuner_agc(false).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        session.disconnect();

        let settings = server.join().unwrap();
        assert!(settings.contains(&(SETTING_IQ_FORMAT, STREAM_FORMAT_UINT8)));
        assert!(settings.contains(&(SETTING_IQ_DECIMATION, 3)));
        assert!(settings.contains(&(SETTING_IQ_FREQUENCY, 98_500_000)));
        assert!(settings.contains(&(SETTING_IQ_FREQUENCY, retuned)));
        assert!(settings.contains(&(SETTING_STREAMING_MODE, STREAM_MODE_IQ_ONLY)));
        assert!(settings.contains(&(SETTING_GAIN, 28)));
        assert!(settings.contains(&(SETTING_GAIN, 14)));
        assert!(settings.contains(&(SETTING_IQ_DIGITAL_GAIN, 0)));
        assert!(settings.contains(&(SETTING_STREAMING_ENABLED, 1)));
    }

    #[test]
    fn server_closing_before_device_info_fails_connect() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let _ = read_command(&mut socket);
            // Close without sending DEVICE_INFO.
        });

        let status = Arc::new(Mutex::new(ConnectionStatus::disconnected()));
        let result = SessionHandle::connect(
            "test".into(),
            "127.0.0.1",
            port,
            98_500_000,
            true,
            true,
            AudioProducer::discarding(),
            48_000,
            status,
            Arc::new(Mutex::new(RadioSignalStatus::default())),
        );
        server.join().unwrap();

        let error = match result {
            Ok(session) => {
                session.disconnect();
                panic!("connect unexpectedly succeeded")
            }
            Err(error) => error,
        };
        assert!(
            error.contains("before the SpyServer sent device information"),
            "unexpected error: {error}"
        );
    }
}
