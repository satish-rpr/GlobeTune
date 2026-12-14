use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::audio::AudioProducer;
use crate::fm::StereoFmPipeline;
use crate::models::{ConnectionState, ConnectionStatus, RadioSignalStatus, SAMPLE_RATE_HZ};

pub const SET_FREQUENCY: u8 = 0x01;
pub const SET_SAMPLE_RATE: u8 = 0x02;
pub const SET_GAIN_MODE: u8 = 0x03;
pub const SET_GAIN: u8 = 0x04;

pub const SET_AGC_MODE: u8 = 0x08;
pub const SET_GAIN_BY_INDEX: u8 = 0x0d;
pub const COMMAND_LENGTH: usize = 5;
pub const CHUNK_SAMPLES: usize = 4096;
pub const CHUNK_BYTES: usize = CHUNK_SAMPLES * 2;
const FIRST_DATA_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RtlTcpHeader {
    pub tuner_type: u32,
    pub tuner_gain_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RtlCommand {
    Packet([u8; COMMAND_LENGTH]),
    Disconnect,
}

pub fn command_packet(command: u8, parameter: u32) -> [u8; COMMAND_LENGTH] {
    let bytes = parameter.to_be_bytes();
    [command, bytes[0], bytes[1], bytes[2], bytes[3]]
}

pub fn frequency_packet(frequency_hz: u32) -> [u8; COMMAND_LENGTH] {
    command_packet(SET_FREQUENCY, frequency_hz)
}

pub fn agc_mode_packet(enabled: bool) -> [u8; COMMAND_LENGTH] {
    command_packet(SET_AGC_MODE, u32::from(enabled))
}

pub fn tuner_agc_packet(enabled: bool) -> [u8; COMMAND_LENGTH] {
    // rtl_tcp SET_GAIN_MODE: 0 = automatic tuner gain, 1 = manual.
    command_packet(SET_GAIN_MODE, u32::from(!enabled))
}

pub fn read_header(stream: &mut impl Read) -> Result<RtlTcpHeader, String> {
    let mut header = [0u8; 12];
    stream
        .read_exact(&mut header)
        .map_err(|error| format!("Could not read rtl-tcp server header: {error}"))?;

    if &header[0..4] != b"RTL0" {
        return Err("Server did not send the canonical rtl-tcp RTL0 header".to_string());
    }

    Ok(RtlTcpHeader {
        tuner_type: u32::from_be_bytes([header[4], header[5], header[6], header[7]]),
        tuner_gain_count: u32::from_be_bytes([header[8], header[9], header[10], header[11]]),
    })
}

pub struct SessionHandle {
    tuner_id: String,
    tuner_type: u32,
    tuner_gain_count: u32,
    command_sender: mpsc::Sender<RtlCommand>,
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
        rtl_agc: bool,
        tuner_agc: bool,
        audio: AudioProducer,
        output_rate_hz: u32,
        status: Arc<Mutex<ConnectionStatus>>,
        signal_status: Arc<Mutex<RadioSignalStatus>>,
    ) -> Result<Self, String> {
        let server = format!("{host}:{port}");
        let mut stream = connect_tcp(host, port)?;
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .map_err(|error| format!("Could not set connection timeout: {error}"))?;
        let header = read_header(&mut stream)?;
        stream
            .set_read_timeout(None)
            .map_err(|error| format!("Could not clear connection timeout: {error}"))?;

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
        let (command_sender, command_receiver) = mpsc::channel::<RtlCommand>();

        let writer_thread = std::thread::Builder::new()
            .name("globetune-rtl-tcp-writer".into())
            .spawn(move || {
                while let Ok(command) = command_receiver.recv() {
                    match command {
                        RtlCommand::Packet(packet) => {
                            if writer_stream.write_all(&packet).is_err() {
                                break;
                            }
                        }
                        RtlCommand::Disconnect => break,
                    }
                }
                let _ = writer_stream.shutdown(Shutdown::Both);
            })
            .map_err(|error| format!("Could not start rtl-tcp writer: {error}"))?;

        let (first_data_sender, first_data_rx) = mpsc::channel::<()>();
        let reader_stop = Arc::clone(&stop);
        let reader_reset = Arc::clone(&reset_pipeline);
        let reader_status = Arc::clone(&status);
        let reader_signal_status = Arc::clone(&signal_status);
        let reader_tuner_id = tuner_id.clone();
        let reader_server = server.clone();
        let reader_thread = std::thread::Builder::new()
            .name("globetune-rtl-tcp-reader".into())
            .spawn(move || {
                let mut pipeline = StereoFmPipeline::new(SAMPLE_RATE_HZ, output_rate_hz.max(1));
                let mut iq_chunk = vec![0u8; CHUNK_BYTES];
                let mut pcm_output = Vec::with_capacity(CHUNK_SAMPLES);
                let mut read_error: Option<String> = None;
                let mut first_data_signaled = false;

                while !reader_stop.load(Ordering::Relaxed) {
                    if reader_reset.swap(false, Ordering::Relaxed) {
                        pipeline.reset();
                    }
                    if reader_stream.read_exact(&mut iq_chunk).is_err() {
                        if !reader_stop.load(Ordering::Relaxed) {
                            read_error = Some(format!(
                                "rtl-tcp stream from {reader_server} ended or read failed. \
                                 Check the rtl-tcp server and RTL-SDR device."
                            ));
                        }
                        break;
                    }
                    if !first_data_signaled {
                        first_data_signaled = true;
                        let _ = first_data_sender.send(());
                    }

                    pcm_output.clear();
                    pipeline.process_iq_chunk(&iq_chunk, &mut pcm_output);
                    if let Ok(mut signal) = reader_signal_status.lock() {
                        *signal = pipeline.signal_status();
                    }
                    audio.push_samples(&pcm_output);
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
            .map_err(|error| format!("Could not start rtl-tcp reader: {error}"))?;

        let mut session = Self {
            tuner_id,
            tuner_type: header.tuner_type,
            tuner_gain_count: header.tuner_gain_count,
            command_sender,
            stop,
            reset_pipeline,
            shutdown,
            writer_thread: Some(writer_thread),
            reader_thread: Some(reader_thread),
            first_data_rx: Some(first_data_rx),
        };

        session.send_command(SET_SAMPLE_RATE, SAMPLE_RATE_HZ)?;
        session.send_command(SET_FREQUENCY, center_frequency_hz)?;
        session.send_agc(rtl_agc, tuner_agc)?;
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
                "Connected to {server}, but no IQ samples arrived; the rtl-tcp \
                 stream ended or read failed. Check the rtl-tcp server and RTL-SDR device."
            )),
        }
    }

    pub fn tuner_id(&self) -> &str {
        &self.tuner_id
    }

    pub fn tuner_type(&self) -> u32 {
        self.tuner_type
    }

    pub fn tuner_gain_count(&self) -> u32 {
        self.tuner_gain_count
    }

    pub fn send_command(&self, command: u8, parameter: u32) -> Result<(), String> {
        self.send_packet(command_packet(command, parameter))
    }

    pub fn send_packet(&self, packet: [u8; COMMAND_LENGTH]) -> Result<(), String> {
        self.command_sender
            .send(RtlCommand::Packet(packet))
            .map_err(|error| format!("Could not queue rtl-tcp command: {error}"))
    }

    pub fn set_frequency(&self, frequency_hz: u32) -> Result<(), String> {
        let result = self.send_packet(frequency_packet(frequency_hz));
        if result.is_ok() {
            self.reset_pipeline.store(true, Ordering::Relaxed);
        }
        result
    }

    pub fn set_rtl_agc(&self, enabled: bool) -> Result<(), String> {
        self.send_packet(agc_mode_packet(enabled))
    }

    pub fn set_tuner_agc(&self, enabled: bool) -> Result<(), String> {
        self.send_packet(tuner_agc_packet(enabled))?;
        if !enabled {
            self.apply_conservative_manual_gain()?;
        }
        Ok(())
    }

    pub fn send_agc(&self, rtl_agc: bool, tuner_agc: bool) -> Result<(), String> {
        self.set_rtl_agc(rtl_agc)?;
        self.set_tuner_agc(tuner_agc)?;
        Ok(())
    }

    fn apply_conservative_manual_gain(&self) -> Result<(), String> {
        if self.tuner_gain_count > 0 {
            let midpoint_index = self.tuner_gain_count / 2;
            self.send_command(SET_GAIN_BY_INDEX, midpoint_index)
        } else {
            // rtl_tcp SET_GAIN uses tenths of a dB. 20.0 dB is a conservative
            // fallback when the server did not report a gain table.
            self.send_command(SET_GAIN, 200)
        }
    }

    pub fn disconnect(mut self) {
        // `Disconnect` is queued after all previously sent packets. Joining the
        // writer first flushes queued commands before the socket is shut down.
        let _ = self.command_sender.send(RtlCommand::Disconnect);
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
        let _ = self.command_sender.send(RtlCommand::Disconnect);
        // Explicit `disconnect` normally joins. Drop only closes; it never
        // blocks application shutdown waiting on a remote server.
    }
}

pub(crate) fn connect_tcp(host: &str, port: u16) -> Result<TcpStream, String> {
    let host = host.trim();
    if host.is_empty() {
        return Err("Server IP address or hostname is required".to_string());
    }
    if port == 0 {
        return Err("Port must be between 1 and 65535".to_string());
    }

    let addresses: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|error| format!("Could not resolve server address {host}:{port}: {error}"))?
        .collect();
    if addresses.is_empty() {
        return Err(format!("Could not resolve server address {host}:{port}"));
    }

    let timeout = Duration::from_secs(5);
    let mut last_error = String::new();
    for address in addresses {
        match TcpStream::connect_timeout(&address, timeout) {
            Ok(stream) => return Ok(stream),
            Err(error) => last_error = error.to_string(),
        }
    }

    Err(format!("Could not connect to {host}:{port}: {last_error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mock_server_receives_canonical_commands() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut header = b"RTL0".to_vec();
            header.extend_from_slice(&5u32.to_be_bytes());
            header.extend_from_slice(&29u32.to_be_bytes());
            socket.write_all(&header).unwrap();

            // Stream a bounded burst of IQ samples so the client's
            // first-data check passes without flooding the test run. Keep
            // the burst small: closing the client socket with megabytes of
            // unread IQ buffered makes the kernel RST discard command
            // packets still in this server's receive buffer.
            let mut data_socket = socket.try_clone().unwrap();
            std::thread::spawn(move || {
                let chunk = vec![128u8; CHUNK_BYTES];
                for _ in 0..16 {
                    if data_socket.write_all(&chunk).is_err() {
                        break;
                    }
                }
            });

            // Read command packets until the client disconnects.
            let mut packets = Vec::new();
            let mut packet = [0u8; COMMAND_LENGTH];
            while socket.read_exact(&mut packet).is_ok() {
                packets.push(packet);
            }
            packets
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

        let retuned = 105_700_000;
        session.set_frequency(retuned).unwrap();
        // Let the mock server consume the retune packet before disconnect
        // closes the socket (see the burst-size note above).
        std::thread::sleep(Duration::from_millis(100));
        session.disconnect();

        let packets = server.join().unwrap();
        assert!(packets.contains(&command_packet(SET_SAMPLE_RATE, SAMPLE_RATE_HZ)));
        assert!(packets.contains(&frequency_packet(98_500_000)));
        assert!(packets.contains(&frequency_packet(retuned)));
        assert!(packets.contains(&agc_mode_packet(true)));
        assert!(packets.contains(&tuner_agc_packet(true)));
    }

    #[test]
    fn server_that_closes_without_iq_fails_connect() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut header = b"RTL0".to_vec();
            header.extend_from_slice(&5u32.to_be_bytes());
            header.extend_from_slice(&29u32.to_be_bytes());
            socket.write_all(&header).unwrap();
            // Close without sending any IQ samples (dead device/server).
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
            error.contains("no IQ samples arrived"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn packet_is_five_bytes_big_endian() {
        let packet = frequency_packet(98_500_000);
        assert_eq!(packet.len(), 5);
        assert_eq!(packet[0], SET_FREQUENCY);
        assert_eq!(&packet[1..], &98_500_000u32.to_be_bytes());
    }

    #[test]
    fn sample_rate_and_agc_packets_match_rtl_tcp() {
        assert_eq!(
            command_packet(SET_SAMPLE_RATE, 250_000),
            [2, 0, 3, 0xd0, 0x90]
        );
        assert_eq!(agc_mode_packet(true), [8, 0, 0, 0, 1]);
        assert_eq!(agc_mode_packet(false), [8, 0, 0, 0, 0]);
        assert_eq!(tuner_agc_packet(true), [3, 0, 0, 0, 0]);
        assert_eq!(tuner_agc_packet(false), [3, 0, 0, 0, 1]);
    }

    #[test]
    fn reads_canonical_rtl0_header() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RTL0");
        bytes.extend_from_slice(&5u32.to_be_bytes());
        bytes.extend_from_slice(&29u32.to_be_bytes());
        let header = read_header(&mut bytes.as_slice()).unwrap();
        assert_eq!(header.tuner_type, 5);
        assert_eq!(header.tuner_gain_count, 29);
    }

    #[test]
    fn rejects_wrong_magic_and_truncated_header() {
        let mut wrong = [0u8; 12];
        wrong[0..4].copy_from_slice(b"NOPE");
        assert!(read_header(&mut wrong.as_slice()).is_err());
        let short = b"RTL0".to_vec();
        assert!(read_header(&mut short.as_slice()).is_err());
    }
}
