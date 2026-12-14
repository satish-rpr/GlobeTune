use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};

pub type SharedProducer = Arc<Mutex<rtrb::Producer<f32>>>;

#[derive(Debug, Clone, Copy)]
pub struct AudioInfo {
    pub output_rate_hz: u32,
}

#[derive(Clone)]
pub struct AudioProducer {
    producer: SharedProducer,
}

impl AudioProducer {
    #[cfg(test)]
    pub(crate) fn discarding() -> Self {
        let (producer, _consumer) = rtrb::RingBuffer::new(8192);
        Self {
            producer: Arc::new(Mutex::new(producer)),
        }
    }

    pub fn push_samples(&self, samples: &[f32]) {
        if let Ok(mut producer) = self.producer.lock() {
            for sample in samples {
                let _ = producer.push(sample.clamp(-1.0, 1.0));
            }
        }
    }
}

enum AudioCommand {
    Pause,
    Resume,
    Stop,
}

pub struct AudioOutput {
    command_sender: Option<std::sync::mpsc::Sender<AudioCommand>>,
    thread: Option<JoinHandle<()>>,
    volume: Arc<AtomicU32>,
    info: AudioInfo,
}

impl AudioOutput {
    pub fn start() -> Result<(Self, AudioProducer), String> {
        let (ready_sender, ready_receiver) =
            std::sync::mpsc::channel::<Result<AudioInfo, String>>();
        let (command_sender, command_receiver) = std::sync::mpsc::channel::<AudioCommand>();

        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| "No audio output device is available".to_string())?;
        let supported = device
            .default_output_config()
            .map_err(|error| format!("Could not read audio output configuration: {error}"))?;

        let output_rate_hz = supported.sample_rate();
        let output_channels = supported.channels();
        let sample_format = supported.sample_format();
        let stream_config: StreamConfig = supported.into();
        let capacity = output_rate_hz as usize * 4;

        let (producer, consumer) = rtrb::RingBuffer::<f32>::new(capacity.max(4096));
        let shared_producer: SharedProducer = Arc::new(Mutex::new(producer));
        let shared_consumer = Arc::new(Mutex::new(consumer));
        let drain_consumer = Arc::clone(&shared_consumer);
        let volume = Arc::new(AtomicU32::new(0.65f32.to_bits()));
        let callback_volume = Arc::clone(&volume);

        let thread = std::thread::Builder::new()
            .name("globetune-audio".into())
            .spawn(move || {
                let build_result = build_output_stream(
                    &device,
                    stream_config,
                    output_channels,
                    sample_format,
                    shared_consumer,
                    callback_volume,
                );

                let stream = match build_result {
                    Ok(stream) => stream,
                    Err(error) => {
                        let _ = ready_sender.send(Err(error));
                        return;
                    }
                };

                if let Err(error) = stream.play() {
                    let _ =
                        ready_sender.send(Err(format!("Could not start audio output: {error}")));
                    return;
                }

                let info = AudioInfo { output_rate_hz };
                let _ = ready_sender.send(Ok(info));
                // Pause/resume support Android audio-focus loss (e.g. a
                // phone call): the system may pause the stream, and
                // regaining focus must explicitly play() again — CPAL
                // streams do not reliably restart on their own.
                while let Ok(command) = command_receiver.recv() {
                    match command {
                        AudioCommand::Pause => {
                            let _ = stream.pause();
                        }
                        AudioCommand::Resume => {
                            // Discard backlog accumulated while paused
                            // (seek scans, calls): the ring holds up to
                            // ~2 s of stale audio that would otherwise
                            // replay first (old station/snippets).
                            if let Ok(mut consumer) = drain_consumer.lock() {
                                while consumer.pop().is_ok() {}
                            }
                            let _ = stream.play();
                        }
                        AudioCommand::Stop => break,
                    }
                }
                drop(stream);
            })
            .map_err(|error| format!("Could not start audio thread: {error}"))?;

        let info = ready_receiver
            .recv()
            .map_err(|error| format!("Audio thread stopped during startup: {error}"))??;

        Ok((
            Self {
                command_sender: Some(command_sender),
                thread: Some(thread),
                volume,
                info,
            },
            AudioProducer {
                producer: shared_producer,
            },
        ))
    }

    pub fn info(&self) -> AudioInfo {
        self.info
    }

    pub fn set_volume(&self, volume: f32) {
        let volume = if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.volume.store(volume.to_bits(), Ordering::Relaxed);
    }

    /// Pauses the underlying stream (audio focus lost, e.g. a call).
    /// The DSP reader keeps running into the ring buffer, which drops
    /// samples while full, so resuming never replays stale audio.
    pub fn pause(&self) {
        if let Some(sender) = &self.command_sender {
            let _ = sender.send(AudioCommand::Pause);
        }
    }

    /// Resumes a stream paused via [`Self::pause`] (focus regained).
    pub fn resume(&self) {
        if let Some(sender) = &self.command_sender {
            let _ = sender.send(AudioCommand::Resume);
        }
    }

    pub fn stop(mut self) {
        if let Some(sender) = self.command_sender.take() {
            let _ = sender.send(AudioCommand::Stop);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for AudioOutput {
    fn drop(&mut self) {
        if let Some(sender) = self.command_sender.take() {
            let _ = sender.send(AudioCommand::Stop);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn build_output_stream(
    device: &cpal::Device,
    config: StreamConfig,
    output_channels: u16,
    sample_format: SampleFormat,
    consumer: Arc<Mutex<rtrb::Consumer<f32>>>,
    volume: Arc<AtomicU32>,
) -> Result<Stream, String> {
    let error_callback = |error| eprintln!("Audio output error: {error}");

    match sample_format {
        SampleFormat::F32 => {
            let mut smoothed_volume = 0.0f32;
            device
                .build_output_stream(
                    config,
                    move |data: &mut [f32], _info| {
                        if let Ok(mut consumer) = consumer.lock() {
                            fill_f32(
                                data,
                                output_channels,
                                &mut consumer,
                                &volume,
                                &mut smoothed_volume,
                            );
                        } else {
                            data.fill(0.0);
                        }
                    },
                    error_callback,
                    None,
                )
                .map_err(|error| format!("Could not build F32 audio stream: {error}"))
        }
        SampleFormat::I16 => {
            let mut smoothed_volume = 0.0f32;
            device
                .build_output_stream(
                    config,
                    move |data: &mut [i16], _info| {
                        if let Ok(mut consumer) = consumer.lock() {
                            fill_i16(
                                data,
                                output_channels,
                                &mut consumer,
                                &volume,
                                &mut smoothed_volume,
                            );
                        } else {
                            data.fill(0);
                        }
                    },
                    error_callback,
                    None,
                )
                .map_err(|error| format!("Could not build I16 audio stream: {error}"))
        }
        other => Err(format!("Unsupported audio sample format: {other}")),
    }
}

fn pop_stereo(consumer: &mut rtrb::Consumer<f32>) -> (f32, f32) {
    let left = consumer.pop().unwrap_or(0.0);
    let right = consumer.pop().unwrap_or(0.0);
    (left.clamp(-1.0, 1.0), right.clamp(-1.0, 1.0))
}

fn target_volume(volume: &AtomicU32) -> f32 {
    let value = f32::from_bits(volume.load(Ordering::Relaxed));
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn fill_f32(
    data: &mut [f32],
    output_channels: u16,
    consumer: &mut rtrb::Consumer<f32>,
    volume: &AtomicU32,
    smoothed_volume: &mut f32,
) {
    let channels = usize::from(output_channels.max(1));
    let target = target_volume(volume);
    *smoothed_volume += 0.05 * (target - *smoothed_volume);

    for frame in data.chunks_mut(channels) {
        let (left, right) = pop_stereo(consumer);
        let gain = *smoothed_volume * *smoothed_volume;
        write_frame(frame, left * gain, right * gain, |sample| {
            sample.clamp(-1.0, 1.0)
        });
    }
}

fn fill_i16(
    data: &mut [i16],
    output_channels: u16,
    consumer: &mut rtrb::Consumer<f32>,
    volume: &AtomicU32,
    smoothed_volume: &mut f32,
) {
    let channels = usize::from(output_channels.max(1));
    let target = target_volume(volume);
    *smoothed_volume += 0.05 * (target - *smoothed_volume);

    for frame in data.chunks_mut(channels) {
        let (left, right) = pop_stereo(consumer);
        let gain = *smoothed_volume * *smoothed_volume;
        write_frame(frame, left * gain, right * gain, |sample| {
            (sample.clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16
        });
    }
}

fn write_frame<T>(frame: &mut [T], left: f32, right: f32, convert: impl Fn(f32) -> T) {
    if frame.is_empty() {
        return;
    }
    if frame.len() == 1 {
        frame[0] = convert((left + right) * 0.5);
        return;
    }

    frame[0] = convert(left);
    frame[1] = convert(right);
    for sample in frame.iter_mut().skip(2) {
        *sample = convert(0.0);
    }
}
