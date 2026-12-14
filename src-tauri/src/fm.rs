use std::collections::VecDeque;
use std::f32::consts::PI;
use std::sync::OnceLock;

use crate::models::{RadioSignalStatus, SAMPLE_RATE_HZ};

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ComplexSample {
    pub re: f32,
    pub im: f32,
}

impl ComplexSample {
    pub fn new(re: f32, im: f32) -> Self {
        Self { re, im }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct StereoFrame {
    pub left: f32,
    pub right: f32,
}

pub struct FmDiscriminator {
    previous: Option<ComplexSample>,
    scale: f32,
}

impl FmDiscriminator {
    pub fn new(sample_rate_hz: u32, deviation_hz: f32) -> Self {
        let scale = sample_rate_hz as f32 / (2.0 * PI * deviation_hz.max(1.0));
        Self {
            previous: None,
            scale,
        }
    }

    pub fn reset(&mut self) {
        self.previous = None;
    }

    pub fn process(&mut self, sample: ComplexSample) -> f32 {
        let output = if let Some(previous) = self.previous {
            // arg(sample * conjugate(previous)); no atan2(previous-phase) ambiguity.
            let real = sample.re * previous.re + sample.im * previous.im;
            let imaginary = sample.im * previous.re - sample.re * previous.im;
            imaginary.atan2(real) * self.scale
        } else {
            0.0
        };
        self.previous = Some(sample);
        output
    }
}

pub struct FirFilter {
    taps: Vec<f32>,
    /// Circular sample history, oldest-to-newest starting at `pos` once
    /// full (before that, valid samples are `buf[..filled]` in order).
    /// Contiguous slices let the convolution sum auto-vectorize, unlike
    /// iterating a `VecDeque` — this runs twice per IQ sample.
    buf: Vec<f32>,
    pos: usize,
    filled: usize,
}

impl FirFilter {
    pub fn low_pass(cutoff_hz: f32, sample_rate_hz: u32, length: usize) -> Self {
        let length = length.max(3) | 1;
        let cutoff_normalized = (cutoff_hz / sample_rate_hz as f32).clamp(0.001, 0.49);
        let middle = (length - 1) as f32 / 2.0;
        let mut taps = Vec::with_capacity(length);

        for index in 0..length {
            let n = index as f32 - middle;
            let sinc = if n.abs() < f32::EPSILON {
                2.0 * cutoff_normalized
            } else {
                (2.0 * PI * cutoff_normalized * n).sin() / (PI * n)
            };
            let window = 0.54 - 0.46 * (2.0 * PI * index as f32 / (length - 1) as f32).cos();
            taps.push(sinc * window);
        }

        let sum: f32 = taps.iter().sum();
        if sum.abs() > f32::EPSILON {
            for tap in &mut taps {
                *tap /= sum;
            }
        }

        Self {
            taps,
            buf: vec![0.0; length],
            pos: 0,
            filled: 0,
        }
    }

    pub fn process(&mut self, input: f32) -> f32 {
        let length = self.buf.len();
        self.buf[self.pos] = input;
        self.pos = if self.pos + 1 == length {
            0
        } else {
            self.pos + 1
        };
        self.filled = (self.filled + 1).min(length);

        // Taps are symmetric (sinc x Hamming), so summing taps against
        // chronological history equals the usual newest-first convolution.
        // Before the buffer fills, missing older samples contribute zero
        // (taps beyond `filled` are skipped), matching the previous
        // VecDeque behaviour of summing only available samples.
        let (first, second): (&[f32], &[f32]) = if self.filled == length {
            (&self.buf[self.pos..], &self.buf[..self.pos])
        } else {
            (&self.buf[..self.filled], &[])
        };
        let split = first.len();
        let sum_first: f32 = self.taps[..split]
            .iter()
            .zip(first.iter())
            .map(|(tap, sample)| tap * sample)
            .sum();
        let sum_second: f32 = self.taps[split..]
            .iter()
            .zip(second.iter())
            .map(|(tap, sample)| tap * sample)
            .sum();
        sum_first + sum_second
    }

    pub fn reset(&mut self) {
        self.pos = 0;
        self.filled = 0;
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PilotState {
    pub carrier_38k: f32,
    pub carrier_57k_cos: f32,
    pub carrier_57k_sin: f32,
    pub stereo_blend: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct MpxOutput {
    pub frame: StereoFrame,
    pub pilot: PilotState,
}

pub struct PilotPll {
    phase: f32,
    phase_increment: f32,
    proportional_gain: f32,
    integral_gain: f32,
    integrator: f32,
    i_filter: f32,
    q_filter: f32,
    filter_alpha: f32,
    pilot_amplitude: f32,
}

impl PilotPll {
    pub fn new(sample_rate_hz: u32) -> Self {
        Self {
            phase: 0.0,
            phase_increment: 2.0 * PI * 19_000.0 / sample_rate_hz as f32,
            proportional_gain: 0.015,
            integral_gain: 0.00015,
            integrator: 0.0,
            i_filter: 0.0,
            q_filter: 0.0,
            filter_alpha: 0.01,
            pilot_amplitude: 0.0,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new(
            (2.0 * PI * 19_000.0 / self.phase_increment)
                .round()
                .max(1.0) as u32,
        );
    }

    pub fn process(&mut self, sample: f32) -> PilotState {
        let phase_cos = self.phase.cos();
        let phase_sin = self.phase.sin();
        let x_cos = sample * phase_cos;
        let x_sin = sample * phase_sin;

        self.i_filter += self.filter_alpha * (x_cos - self.i_filter);
        self.q_filter += self.filter_alpha * (x_sin - self.q_filter);

        // For sample = A sin(phase + offset):
        // LPF(x_cos) = A/2 sin(offset), LPF(x_sin) = A/2 cos(offset).
        let error = self
            .i_filter
            .atan2(self.q_filter)
            .clamp(-PI / 4.0, PI / 4.0);
        let raw_error = if self.pilot_amplitude > 0.0005 {
            error
        } else {
            0.0
        };
        self.integrator = (self.integrator + raw_error * self.integral_gain).clamp(-0.05, 0.05);

        let adjustment = raw_error * self.proportional_gain + self.integrator;
        self.phase += self.phase_increment + adjustment;
        while self.phase >= 2.0 * PI {
            self.phase -= 2.0 * PI;
        }
        while self.phase < 0.0 {
            self.phase += 2.0 * PI;
        }

        self.pilot_amplitude += 0.002
            * (2.0 * (self.i_filter * self.i_filter + self.q_filter * self.q_filter).sqrt()
                - self.pilot_amplitude);
        let stereo_blend = ((self.pilot_amplitude - 0.004) / (0.02 - 0.004)).clamp(0.0, 1.0);

        PilotState {
            carrier_38k: (2.0 * self.phase).sin(),
            carrier_57k_cos: (3.0 * self.phase).cos(),
            carrier_57k_sin: (3.0 * self.phase).sin(),
            stereo_blend,
        }
    }
}

pub struct StereoMpxDecoder {
    lpr_filter: FirFilter,
    lmr_filter: FirFilter,
    pilot_pll: PilotPll,
}

impl StereoMpxDecoder {
    pub fn new(sample_rate_hz: u32) -> Self {
        Self {
            lpr_filter: FirFilter::low_pass(15_000.0, sample_rate_hz, 127),
            lmr_filter: FirFilter::low_pass(15_000.0, sample_rate_hz, 127),
            pilot_pll: PilotPll::new(sample_rate_hz),
        }
    }

    pub fn process(&mut self, sample: f32) -> MpxOutput {
        let pilot = self.pilot_pll.process(sample);
        let lpr = self.lpr_filter.process(sample);
        let lmr = self.lmr_filter.process(sample * 2.0 * pilot.carrier_38k);

        let stereo_left = lpr + lmr;
        let stereo_right = lpr - lmr;
        let mono = lpr;
        let blend = pilot.stereo_blend;

        MpxOutput {
            frame: StereoFrame {
                left: mono + blend * (stereo_left - mono),
                right: mono + blend * (stereo_right - mono),
            },
            pilot,
        }
    }

    pub fn reset(&mut self) {
        self.lpr_filter.reset();
        self.lmr_filter.reset();
        self.pilot_pll.reset();
    }
}

pub struct Deemphasis {
    alpha: f32,
    previous: f32,
}

impl Deemphasis {
    pub fn new(tau_seconds: f32, sample_rate_hz: u32) -> Self {
        let dt = 1.0 / sample_rate_hz as f32;
        let alpha = dt / (tau_seconds + dt);
        Self {
            alpha,
            previous: 0.0,
        }
    }

    pub fn process(&mut self, input: f32) -> f32 {
        let output = self.alpha * input + (1.0 - self.alpha) * self.previous;
        self.previous = output;
        output
    }

    pub fn reset(&mut self) {
        self.previous = 0.0;
    }
}

pub struct LinearResampler {
    step: f64,
    source_position: f64,
    buffer: VecDeque<f32>,
}

impl LinearResampler {
    pub fn new(input_rate_hz: u32, output_rate_hz: u32) -> Self {
        let input_rate_hz = input_rate_hz.max(1);
        let output_rate_hz = output_rate_hz.max(1);
        Self {
            step: input_rate_hz as f64 / output_rate_hz as f64,
            source_position: 0.0,
            buffer: VecDeque::new(),
        }
    }

    pub fn process(&mut self, input: &[f32], output: &mut Vec<f32>) {
        for sample in input {
            self.buffer.push_back(*sample);
        }

        while self.source_position + 1.0 < self.buffer.len() as f64 {
            let lower = self.source_position.floor() as usize;
            let fraction = (self.source_position - lower as f64) as f32;
            let first = self.buffer[lower];
            let second = self.buffer[lower + 1];
            output.push(first + fraction * (second - first));
            self.source_position += self.step;
        }

        let consumed = (self.source_position.floor() as usize).min(self.buffer.len());
        for _ in 0..consumed {
            self.buffer.pop_front();
        }
        self.source_position -= consumed as f64;
    }

    pub fn reset(&mut self) {
        self.source_position = 0.0;
        self.buffer.clear();
    }
}

const RDS_OFFSET_A: u16 = 0x0FC;
const RDS_OFFSET_B: u16 = 0x198;
const RDS_OFFSET_C: u16 = 0x168;
const RDS_OFFSET_D: u16 = 0x1B4;
const RDS_OFFSET_C_PRIME: u16 = 0x350;
const RDS_POLYNOMIAL: u32 = 0x5B9;
const RDS_BASEBAND_RATE_HZ: u32 = 10_000;
const RDS_PROCESSING_RATE_HZ: u32 = 9_500;
/// Clear stale text after roughly one second without a decoded group.
const RDS_STALE_SAMPLE_LIMIT: u64 = 9_500;

/// See Annex B of the RDS standard: a 10-bit CRC over the 16 information bits.
fn rds_crc(message: u32, bit_length: u8) -> u16 {
    let mut reg = 0u32;
    for index in (0..bit_length).rev() {
        reg = (reg << 1) | ((message >> index) & 1);
        if reg & (1 << 10) != 0 {
            reg ^= RDS_POLYNOMIAL;
        }
    }
    for _ in 0..10 {
        reg <<= 1;
        if reg & (1 << 10) != 0 {
            reg ^= RDS_POLYNOMIAL;
        }
    }
    (reg & 0x3FF) as u16
}

fn rds_block_is_valid(block: u32, offset_word: u16) -> bool {
    let data = (block >> 10) & 0xFFFF;
    let checkword = (block & 0x3FF) as u16;
    rds_crc(data, 16) == checkword ^ offset_word
}

fn rds_block_data(block: u32) -> u16 {
    ((block >> 10) & 0xFFFF) as u16
}

/// Syndrome contributed by flipping one bit of the 26-bit block word:
/// block bits 0..9 are check bits, bits 10..25 are the 16 information bits.
fn rds_error_syndrome(block_bit: usize) -> u16 {
    if block_bit < 10 {
        1u16 << block_bit
    } else {
        rds_crc(1u32 << (block_bit - 10), 16)
    }
}

/// Maps a syndrome to the bit mask of a correctable single-bit error.
/// The RDS (26,16) code has minimum distance 3, so two-bit patterns are not
/// uniquely correctable; zero means "not correctable".
fn rds_correction_table() -> &'static [u32; 1024] {
    static TABLE: OnceLock<[u32; 1024]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = [0u32; 1024];
        fn add(table: &mut [u32; 1024], syndrome: u16, mask: u32) {
            let slot = &mut table[syndrome as usize];
            if *slot == 0 {
                *slot = mask;
            } else if *slot != mask {
                *slot = u32::MAX;
            }
        }

        for bit in 0..26 {
            add(&mut table, rds_error_syndrome(bit), 1u32 << bit);
        }
        table
    })
}

/// Corrects a single bit error. Used only after the group boundary is
/// established; using it while scanning would make random 26-bit windows look
/// like valid blocks far too often.
fn rds_block_data_corrected(block: u32, offset: u16) -> Option<u16> {
    let data = (block >> 10) & 0xFFFF;
    let checkword = (block & 0x3FF) as u16;
    let syndrome = rds_crc(data, 16) ^ checkword ^ offset;
    let correction = if syndrome == 0 {
        0
    } else {
        let correction = rds_correction_table()[syndrome as usize];
        if correction == 0 || correction == u32::MAX {
            return None;
        }
        correction
    };

    let corrected = block ^ correction;
    if rds_block_is_valid(corrected, offset) {
        Some(rds_block_data(corrected))
    } else {
        None
    }
}

fn rds_pty_name(pty: u8) -> &'static str {
    match pty {
        0 => "Undefined",
        1 => "News",
        2 => "Current Affairs",
        3 => "Information",
        4 => "Sport",
        5 => "Education",
        6 => "Drama",
        7 => "Culture",
        8 => "Science",
        9 => "Varied",
        10 => "Pop Music",
        11 => "Rock Music",
        12 => "Easy Listening",
        13 => "Light Classical",
        14 => "Serious Classical",
        15 => "Other Music",
        16 => "Weather",
        17 => "Finance",
        18 => "Children's Programmes",
        19 => "Social Affairs",
        20 => "Religion",
        21 => "Phone-In",
        22 => "Travel",
        23 => "Leisure",
        24 => "Jazz Music",
        25 => "Country Music",
        26 => "National Music",
        27 => "Oldies Music",
        28 => "Folk Music",
        29 => "Documentary",
        30 => "Alarm Test",
        31 => "Alarm",
        _ => "Undefined",
    }
}

fn decode_rds_text(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len());
    for &byte in bytes {
        match byte {
            0x0D => break,
            0x20..=0x7E => text.push(byte as char),
            0x0A => text.push(' '),
            _ => text.push(' '),
        }
    }
    text.trim().to_string()
}

#[derive(Debug, Clone, Copy, Default)]
struct BiquadF64 {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl BiquadF64 {
    fn low_pass(cutoff_hz: f32, sample_rate_hz: u32) -> Self {
        let sample_rate = f64::from(sample_rate_hz.max(1));
        let omega = 2.0 * std::f64::consts::PI * f64::from(cutoff_hz) / sample_rate;
        let cosine = omega.cos();
        let sine = omega.sin();
        let alpha = sine / (2.0 * std::f64::consts::FRAC_1_SQRT_2);
        let a0 = 1.0 + alpha;
        let b0 = (1.0 - cosine) / 2.0;
        Self {
            b0: b0 / a0,
            b1: (1.0 - cosine) / a0,
            b2: b0 / a0,
            a1: (-2.0 * cosine) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn process(&mut self, input: f64) -> f64 {
        let output = self.b0 * input + self.z1;
        self.z1 = self.b1 * input - self.a1 * output + self.z2;
        self.z2 = self.b2 * input - self.a2 * output;
        output
    }

    fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RdsTextState {
    available: bool,
    pi: String,
    ps: String,
    radio_text: String,
    pty: Option<u8>,
    pty_name: String,
}

#[derive(Debug, Clone)]
struct RdsAssembler {
    pi: Option<u16>,
    pty: Option<u8>,
    ps: [u8; 8],
    ps_valid: u8,
    rt: Vec<u8>,
    rt_valid: u64,
    rt_ab: Option<bool>,
}

impl Default for RdsAssembler {
    fn default() -> Self {
        Self {
            pi: None,
            pty: None,
            ps: [0; 8],
            ps_valid: 0,
            rt: vec![0; 64],
            rt_valid: 0,
            rt_ab: None,
        }
    }
}

impl RdsAssembler {
    fn clear(&mut self) {
        *self = Self::default();
    }

    fn set_ps(&mut self, position: usize, byte: u8) {
        if position < self.ps.len() {
            self.ps[position] = byte;
            self.ps_valid |= 1 << position;
        }
    }

    fn set_rt(&mut self, position: usize, byte: u8) {
        if position < self.rt.len() {
            self.rt[position] = byte;
            self.rt_valid |= 1u64 << position;
        }
    }

    fn apply_group(&mut self, group: [u16; 4]) {
        let block_b = group[1];
        self.pi = Some(group[0]);
        self.pty = Some(((block_b >> 5) & 0x1F) as u8);

        let group_type = ((block_b >> 12) & 0x0F) as u8;
        let version_b = ((block_b >> 11) & 1) != 0;
        match group_type {
            0 => {
                // 0A and 0B both carry two PS characters in block D.
                let segment = (block_b & 0x03) as usize;
                let high = (group[3] >> 8) as u8;
                let low = (group[3] & 0xFF) as u8;
                self.set_ps(segment * 2, high);
                self.set_ps(segment * 2 + 1, low);
            }
            2 => {
                let segment = (block_b & 0x0F) as usize;
                let ab_flag = ((block_b >> 4) & 1) != 0;
                if self.rt_ab != Some(ab_flag) {
                    self.rt.fill(0);
                    self.rt_valid = 0;
                    self.rt_ab = Some(ab_flag);
                }
                if version_b {
                    self.set_rt(segment * 2, (group[3] >> 8) as u8);
                    self.set_rt(segment * 2 + 1, (group[3] & 0xFF) as u8);
                } else {
                    self.set_rt(segment * 4, (group[2] >> 8) as u8);
                    self.set_rt(segment * 4 + 1, (group[2] & 0xFF) as u8);
                    self.set_rt(segment * 4 + 2, (group[3] >> 8) as u8);
                    self.set_rt(segment * 4 + 3, (group[3] & 0xFF) as u8);
                }
            }
            _ => {}
        }
    }

    fn snapshot(&self) -> RdsTextState {
        let ps = if self.ps_valid == 0xFF {
            decode_rds_text(&self.ps)
        } else {
            String::new()
        };

        // Only expose a contiguous prefix so out-of-order RadioText segments
        // never show as a string with holes.
        let mut rt_length = 0;
        while rt_length < self.rt.len() && (self.rt_valid & (1u64 << rt_length)) != 0 {
            rt_length += 1;
        }
        let radio_text = decode_rds_text(&self.rt[..rt_length]);

        let pty = self.pty;
        RdsTextState {
            available: self.pi.is_some() || !ps.is_empty() || !radio_text.is_empty(),
            pi: self.pi.map(|pi| format!("{pi:04X}")).unwrap_or_default(),
            ps,
            radio_text,
            pty,
            pty_name: pty.map(rds_pty_name).unwrap_or("").to_string(),
        }
    }
}

#[derive(Debug, Clone, Default)]
struct RdsBlockDecoder {
    register: u32,
    synchronized: bool,
    block_bit_count: u32,
    expected_block: usize,
    group: [u16; 4],
}

impl RdsBlockDecoder {
    fn push(&mut self, bit: bool) -> Option<[u16; 4]> {
        self.register = ((self.register << 1) | u32::from(bit)) & 0x03FF_FFFF;

        if !self.synchronized {
            if rds_block_is_valid(self.register, RDS_OFFSET_A) {
                self.group[0] = rds_block_data(self.register);
                self.synchronized = true;
                self.expected_block = 1;
                self.block_bit_count = 0;
            }
            return None;
        }

        self.block_bit_count += 1;
        if self.block_bit_count < 26 {
            return None;
        }
        self.block_bit_count = 0;

        let offset = match self.expected_block {
            0 => RDS_OFFSET_A,
            1 => RDS_OFFSET_B,
            2 => {
                // 0B and 2B put PI in block C' while 0A/2A use C.
                if (self.group[1] >> 11) & 1 != 0 {
                    RDS_OFFSET_C_PRIME
                } else {
                    RDS_OFFSET_C
                }
            }
            _ => RDS_OFFSET_D,
        };

        let Some(data) = rds_block_data_corrected(self.register, offset) else {
            self.synchronized = false;
            return None;
        };

        self.group[self.expected_block] = data;
        self.expected_block = (self.expected_block + 1) % 4;
        if self.expected_block == 0 {
            Some(self.group)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Default)]
struct RdsCandidate {
    previous_encoded: bool,
    has_previous: bool,
    block: RdsBlockDecoder,
}

impl RdsCandidate {
    fn push_encoded(&mut self, encoded: bool) -> Option<[u16; 4]> {
        let data = if self.has_previous {
            encoded ^ self.previous_encoded
        } else {
            false
        };
        self.previous_encoded = encoded;
        self.has_previous = true;
        self.block.push(data)
    }
}

pub struct RdsDecoder {
    i_filter_a: BiquadF64,
    i_filter_b: BiquadF64,
    q_filter_a: BiquadF64,
    q_filter_b: BiquadF64,
    decimation: usize,
    decimation_counter: usize,
    i_decimated: Vec<f32>,
    q_decimated: Vec<f32>,
    i_resampler: LinearResampler,
    q_resampler: LinearResampler,
    history: [ComplexSample; 8],
    history_position: usize,
    sample_index: u64,
    candidates: [RdsCandidate; 16],
    assembler: RdsAssembler,
    samples_since_group: u64,
}

impl RdsDecoder {
    pub fn new(input_rate_hz: u32) -> Self {
        let input_rate_hz = input_rate_hz.max(1);
        Self {
            i_filter_a: BiquadF64::low_pass(3_000.0, input_rate_hz),
            i_filter_b: BiquadF64::low_pass(3_000.0, input_rate_hz),
            q_filter_a: BiquadF64::low_pass(3_000.0, input_rate_hz),
            q_filter_b: BiquadF64::low_pass(3_000.0, input_rate_hz),
            decimation: (input_rate_hz as usize / RDS_BASEBAND_RATE_HZ as usize).max(1),
            decimation_counter: 0,
            i_decimated: Vec::with_capacity(128),
            q_decimated: Vec::with_capacity(128),
            i_resampler: LinearResampler::new(RDS_BASEBAND_RATE_HZ, RDS_PROCESSING_RATE_HZ),
            q_resampler: LinearResampler::new(RDS_BASEBAND_RATE_HZ, RDS_PROCESSING_RATE_HZ),
            history: [ComplexSample::default(); 8],
            history_position: 0,
            sample_index: 0,
            candidates: std::array::from_fn(|_| RdsCandidate::default()),
            assembler: RdsAssembler::default(),
            samples_since_group: 0,
        }
    }

    pub fn process_mpx(&mut self, mpx: f32, carrier_cos: f32, carrier_sin: f32) {
        let mixed_i = f64::from(mpx) * f64::from(carrier_cos);
        let mixed_q = f64::from(mpx) * f64::from(carrier_sin);
        let filtered_i = self.i_filter_b.process(self.i_filter_a.process(mixed_i));
        let filtered_q = self.q_filter_b.process(self.q_filter_a.process(mixed_q));

        self.decimation_counter += 1;
        if self.decimation_counter < self.decimation {
            return;
        }
        self.decimation_counter = 0;
        self.i_decimated.push(filtered_i as f32);
        self.q_decimated.push(filtered_q as f32);

        if self.i_decimated.len() >= 64 {
            self.flush_resampler();
        }
    }

    fn flush_resampler(&mut self) {
        let mut i_output = Vec::with_capacity(72);
        let mut q_output = Vec::with_capacity(72);
        self.i_resampler.process(&self.i_decimated, &mut i_output);
        self.q_resampler.process(&self.q_decimated, &mut q_output);
        self.i_decimated.clear();
        self.q_decimated.clear();

        let count = i_output.len().min(q_output.len());
        for index in 0..count {
            self.push_baseband(ComplexSample::new(i_output[index], q_output[index]));
        }
    }

    fn push_baseband(&mut self, sample: ComplexSample) {
        self.history[self.history_position] = sample;
        self.history_position = (self.history_position + 1) % self.history.len();

        if self.sample_index >= 7 {
            let mut first = ComplexSample::default();
            let mut second = ComplexSample::default();
            for offset in 0..4 {
                let value = self.history[(self.history_position + offset) % 8];
                first.re += value.re;
                first.im += value.im;
            }
            for offset in 4..8 {
                let value = self.history[(self.history_position + offset) % 8];
                second.re += value.re;
                second.im += value.im;
            }

            let correlation = ComplexSample::new(first.re - second.re, first.im - second.im);
            let phase = ((self.sample_index - 7) & 7) as usize;
            if let Some(group) = self.candidates[phase * 2].push_encoded(correlation.re >= 0.0) {
                self.handle_group(group);
            }
            if let Some(group) = self.candidates[phase * 2 + 1].push_encoded(correlation.im >= 0.0)
            {
                self.handle_group(group);
            }
        }

        self.sample_index += 1;
        self.samples_since_group += 1;
        if self.samples_since_group > RDS_STALE_SAMPLE_LIMIT {
            self.assembler.clear();
            self.samples_since_group = 0;
        }
    }

    fn handle_group(&mut self, group: [u16; 4]) {
        self.assembler.apply_group(group);
        self.samples_since_group = 0;
    }

    pub fn text_state(&self) -> RdsTextState {
        self.assembler.snapshot()
    }

    pub fn reset(&mut self) {
        self.i_filter_a.reset();
        self.i_filter_b.reset();
        self.q_filter_a.reset();
        self.q_filter_b.reset();
        self.decimation_counter = 0;
        self.i_decimated.clear();
        self.q_decimated.clear();
        self.i_resampler.reset();
        self.q_resampler.reset();
        self.history = [ComplexSample::default(); 8];
        self.history_position = 0;
        self.sample_index = 0;
        self.candidates = std::array::from_fn(|_| RdsCandidate::default());
        self.assembler.clear();
        self.samples_since_group = 0;
    }
}

impl Default for RdsDecoder {
    fn default() -> Self {
        Self::new(SAMPLE_RATE_HZ)
    }
}

pub struct StereoFmPipeline {
    discriminator: FmDiscriminator,
    stereo: StereoMpxDecoder,
    rds: RdsDecoder,
    left_deemphasis: Deemphasis,
    right_deemphasis: Deemphasis,
    left_resampler: LinearResampler,
    right_resampler: LinearResampler,
    last_pilot: PilotState,
    /// EMA of IQ power (|sample|^2) since the last reset/tune.
    iq_power: f32,
    /// EMA of discriminator (MPX) output power since the last reset/tune.
    mpx_power: f32,
    /// Samples processed since reset; lets seek verify freshness of a
    /// strength reading after a retune over a latent link.
    samples_since_tune: u64,
}

impl StereoFmPipeline {
    pub fn new(input_rate_hz: u32, output_rate_hz: u32) -> Self {
        let output_rate_hz = output_rate_hz.max(1);
        Self {
            discriminator: FmDiscriminator::new(input_rate_hz, 75_000.0),
            stereo: StereoMpxDecoder::new(input_rate_hz),
            rds: RdsDecoder::new(input_rate_hz),
            left_deemphasis: Deemphasis::new(50e-6, input_rate_hz),
            right_deemphasis: Deemphasis::new(50e-6, input_rate_hz),
            left_resampler: LinearResampler::new(input_rate_hz, output_rate_hz),
            right_resampler: LinearResampler::new(input_rate_hz, output_rate_hz),
            last_pilot: PilotState::default(),
            iq_power: 0.0,
            mpx_power: 0.0,
            samples_since_tune: 0,
        }
    }

    pub fn process_iq_chunk(&mut self, bytes: &[u8], output: &mut Vec<f32>) {
        let samples: Vec<ComplexSample> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| {
                ComplexSample::new(
                    (pair[0] as f32 - 128.0) / 128.0,
                    (pair[1] as f32 - 128.0) / 128.0,
                )
            })
            .collect();
        self.process_complex_samples(&samples, output);
    }

    pub fn process_complex_samples(
        &mut self,
        samples: &[ComplexSample],
        output: &mut Vec<f32>,
    ) {
        let mut left_input = Vec::with_capacity(samples.len());
        let mut right_input = Vec::with_capacity(samples.len());

        for &sample in samples {
            let frame = self.process_one_sample(sample);
            left_input.push(frame.left);
            right_input.push(frame.right);
        }

        let mut left_output = Vec::new();
        let mut right_output = Vec::new();
        self.left_resampler.process(&left_input, &mut left_output);
        self.right_resampler
            .process(&right_input, &mut right_output);

        let output_count = left_output.len().min(right_output.len());
        output.reserve(output_count * 2);
        for index in 0..output_count {
            output.push(left_output[index].clamp(-1.0, 1.0));
            output.push(right_output[index].clamp(-1.0, 1.0));
        }
    }

    fn process_one_sample(&mut self, sample: ComplexSample) -> StereoFrame {
        self.samples_since_tune += 1;
        // ~500-sample EMA (a few ms at FM IQ rates) for the seek/strength
        // metric; reset on every retune so measurements are per-frequency.
        self.iq_power += 0.002 * (sample.re * sample.re + sample.im * sample.im - self.iq_power);
        let mpx = self.discriminator.process(sample);
        self.mpx_power += 0.002 * (mpx * mpx - self.mpx_power);
        let output = self.stereo.process(mpx);
        self.last_pilot = output.pilot;
        self.rds.process_mpx(
            mpx,
            output.pilot.carrier_57k_cos,
            output.pilot.carrier_57k_sin,
        );
        StereoFrame {
            left: self.left_deemphasis.process(output.frame.left),
            right: self.right_deemphasis.process(output.frame.right),
        }
    }

    /// Station-strength estimate in 0.0..=1.0 for the UI meter and seek.
    ///
    /// Combines two cues measured on real RTL-SDR IQ (fixed gain):
    /// - IQ magnitude: noise-only RMS ≈ 0.05–0.11, on-station 0.48–0.86
    ///   (FM is constant-envelope, so a carrier raises |IQ| well above the
    ///   noise floor).
    /// - FM quieting: discriminator RMS ≈ 1.1 on noise, dropping to
    ///   ≈ 0.5–0.7 when a carrier captures the discriminator (this stays
    ///   high even during quiet passages on a station, unlike audio RMS).
    ///
    /// The pilot blend is deliberately NOT used: it saturates at 1.0 on
    /// pure noise (the PLL amplitude estimator sees wideband MPX noise as
    /// a loud 19 kHz component), so it cannot indicate carrier presence.
    fn signal_strength(&self) -> f32 {
        if self.iq_power <= 0.0 {
            // No samples measured yet (just reset/connected) or digital
            // silence: quieting alone would misleadingly read as a carrier.
            return 0.0;
        }
        let mag_rms = self.iq_power.sqrt();
        let mag_score = ((mag_rms - 0.06) / 0.39).clamp(0.0, 1.0);
        let mpx_rms = self.mpx_power.sqrt();
        let quiet_score = ((1.15 - mpx_rms) / 0.60).clamp(0.0, 1.0);
        (0.75 * mag_score + 0.25 * quiet_score).clamp(0.0, 1.0)
    }

    pub fn signal_status(&self) -> RadioSignalStatus {
        let text = self.rds.text_state();
        RadioSignalStatus {
            stereo: self.last_pilot.stereo_blend >= 0.25,
            stereo_blend: self.last_pilot.stereo_blend,
            signal_strength: self.signal_strength(),
            samples_since_tune: self.samples_since_tune,
            iq_mag_rms: self.iq_power.sqrt(),
            mpx_rms: self.mpx_power.sqrt(),
            rds_available: text.available,
            rds_pi: text.pi,
            rds_ps: text.ps,
            rds_radio_text: text.radio_text,
            rds_pty: text.pty,
            rds_pty_name: text.pty_name,
        }
    }

    pub fn reset(&mut self) {
        self.discriminator.reset();
        self.stereo.reset();
        self.rds.reset();
        self.left_deemphasis.reset();
        self.right_deemphasis.reset();
        self.left_resampler.reset();
        self.right_resampler.reset();
        self.last_pilot = PilotState::default();
        self.iq_power = 0.0;
        self.mpx_power = 0.0;
        self.samples_since_tune = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms(samples: &[f32]) -> f32 {
        (samples.iter().map(|sample| sample * sample).sum::<f32>() / samples.len().max(1) as f32)
            .sqrt()
    }

    #[test]
    fn discriminator_recovers_frequency_deviation() {
        let sample_rate = 250_000.0;
        let deviation = 75_000.0;
        let test_frequency = 1_000.0;
        let amplitude = 0.1; // radians of instantaneous phase modulation per test cycle
        let mut discriminator = FmDiscriminator::new(sample_rate as u32, deviation);
        let mut phase = 0.0f32;
        let mut output = Vec::new();

        for index in 0..10_000 {
            let time = index as f32 / sample_rate;
            let instantaneous_frequency =
                deviation * amplitude * (2.0 * PI * test_frequency * time).sin();
            phase += 2.0 * PI * instantaneous_frequency / sample_rate;
            output.push(discriminator.process(ComplexSample::new(phase.cos(), phase.sin())));
        }

        let tail = &output[1000..];
        let measured_rms = rms(tail);
        let expected_rms = amplitude / std::f32::consts::SQRT_2;
        assert!(
            (measured_rms - expected_rms).abs() < 0.02,
            "measured {measured_rms}, expected {expected_rms}"
        );
    }

    #[test]
    fn discriminator_recovers_constant_deviation() {
        let sample_rate = 250_000u32;
        let deviation = 75_000.0;
        let mut discriminator = FmDiscriminator::new(sample_rate, deviation);
        let offset_hz = 10_000.0;
        let mut phase = 0.0f32;
        let mut output = Vec::new();
        for _ in 0..1000 {
            phase += 2.0 * PI * offset_hz / sample_rate as f32;
            output.push(discriminator.process(ComplexSample::new(phase.cos(), phase.sin())));
        }
        let tail_mean = output[100..].iter().sum::<f32>() / (output.len() - 100) as f32;
        let expected = offset_hz / deviation;
        assert!((tail_mean - expected).abs() < 0.01);
    }

    #[test]
    fn deemphasis_has_fifty_microsecond_response() {
        let sample_rate = 250_000;
        let mut deemphasis = Deemphasis::new(50e-6, sample_rate);
        let first = deemphasis.process(1.0);
        let alpha = (1.0 / sample_rate as f32) / (50e-6 + 1.0 / sample_rate as f32);
        assert!((first - alpha).abs() < f32::EPSILON);
    }

    #[test]
    fn stereo_mpx_recovers_left_and_right_with_mono_fallback() {
        let sample_rate = 250_000u32;
        let audio_frequency = 1_000.0f32;

        fn render_stereo(
            left_amplitude: f32,
            right_amplitude: f32,
            sample_rate: u32,
        ) -> (Vec<f32>, Vec<f32>) {
            let mut stereo = StereoMpxDecoder::new(sample_rate);
            let mut output_left = Vec::new();
            let mut output_right = Vec::new();
            for index in 0..50_000 {
                let time = index as f32 / sample_rate as f32;
                let audio_phase = 2.0 * PI * 1_000.0 * time;
                let left = left_amplitude * audio_phase.sin();
                let right = right_amplitude * audio_phase.sin();
                let lpr = left + right;
                let lmr = left - right;
                let pilot_phase = 2.0 * PI * 19_000.0 * time;
                let mpx = lpr + lmr * (2.0 * pilot_phase).sin() + 0.1 * pilot_phase.sin();
                let output = stereo.process(mpx);
                output_left.push(output.frame.left);
                output_right.push(output.frame.right);
            }
            (output_left, output_right)
        }

        let start = 20_000;
        let end = 30_000;
        let (left_only_left, left_only_right) = render_stereo(1.0, 0.0, sample_rate);
        let left_l = rms(&left_only_left[start..end]);
        let left_r = rms(&left_only_right[start..end]);
        assert!(
            left_l > left_r * 2.0 + 0.05,
            "left-only L {left_l}, R {left_r}"
        );

        let (right_only_left, right_only_right) = render_stereo(0.0, 1.0, sample_rate);
        let right_l = rms(&right_only_left[start..end]);
        let right_r = rms(&right_only_right[start..end]);
        assert!(
            right_r > right_l * 2.0 + 0.05,
            "right-only L {right_l}, R {right_r}"
        );

        // With no pilot or L-R subcarrier, the same mono source reaches both sides.
        let mut mono_only = StereoMpxDecoder::new(sample_rate);
        let mut fallback_left = Vec::new();
        let mut fallback_right = Vec::new();
        for index in 0..50_000 {
            let time = index as f32 / sample_rate as f32;
            let mono = (2.0 * PI * audio_frequency * time).sin();
            let output = mono_only.process(mono);
            fallback_left.push(output.frame.left);
            fallback_right.push(output.frame.right);
        }
        let mono_left = rms(&fallback_left[start..end]);
        let mono_right = rms(&fallback_right[start..end]);
        assert!((mono_left - mono_right).abs() < 0.1);
    }

    #[test]
    fn fm_pipeline_produces_finite_stereo_at_output_rate() {
        let mut pipeline = StereoFmPipeline::new(250_000, 48_000);
        let mut output = Vec::new();
        let mut bytes = Vec::new();
        for index in 0u32..1000 {
            let phase = 2.0 * PI * 19_000.0 * index as f32 / 250_000.0;
            bytes.push((128.0 + 10.0 * phase.cos()) as u8);
            bytes.push((128.0 + 10.0 * phase.sin()) as u8);
        }
        pipeline.process_iq_chunk(&bytes, &mut output);
        assert!(!output.is_empty());
        assert!(output.iter().all(|sample| sample.is_finite()));
    }

    #[test]
    fn signal_strength_distinguishes_noise_from_fm_carrier() {
        // Deterministic pseudo-noise IQ (no carrier): strength stays low.
        let mut pipeline = StereoFmPipeline::new(250_000, 48_000);
        let mut output = Vec::new();
        let mut state = 0x1234_5678u32;
        let mut next_byte = move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            96 + (state % 65) as u8
        };
        for _ in 0..200 {
            let chunk: Vec<u8> = (0..8192).map(|_| next_byte()).collect();
            pipeline.process_iq_chunk(&chunk, &mut output);
            output.clear();
        }
        let noise_strength = pipeline.signal_status().signal_strength;
        assert!(
            noise_strength < 0.35,
            "noise strength unexpectedly high: {noise_strength}"
        );

        // Loud FM-modulated carrier (1 kHz tone, 50% deviation): strength high.
        let mut pipeline = StereoFmPipeline::new(250_000, 48_000);
        let mut phase = 0.0f32;
        let mut bytes = Vec::with_capacity(100_000);
        for index in 0..50_000u32 {
            let t = index as f32 / 250_000.0;
            phase += 2.0 * PI * 75_000.0 / 250_000.0 * 0.5 * (2.0 * PI * 1_000.0 * t).sin();
            bytes.push((128.0 + 100.0 * phase.cos()).clamp(0.0, 255.0) as u8);
            bytes.push((128.0 + 100.0 * phase.sin()).clamp(0.0, 255.0) as u8);
        }
        for chunk in bytes.as_chunks::<8192>().0 {
            pipeline.process_iq_chunk(chunk, &mut output);
            output.clear();
        }
        let fm_strength = pipeline.signal_status().signal_strength;
        assert!(
            fm_strength > 0.5,
            "FM carrier strength unexpectedly low: {fm_strength}"
        );
        assert!(fm_strength > noise_strength + 0.2);

        assert!(pipeline.signal_status().samples_since_tune > 0);

        // Reset (retune) clears the measurement accumulators.
        pipeline.reset();
        assert_eq!(pipeline.signal_status().samples_since_tune, 0);
        assert!(pipeline.signal_status().signal_strength < 0.25);
    }

    fn rds_codeword(data: u16, offset: u16) -> u32 {
        (u32::from(data) << 10) | u32::from(rds_crc(u32::from(data), 16) ^ offset)
    }

    fn rds_group_bits(group: [u16; 4]) -> Vec<bool> {
        let words = [
            rds_codeword(group[0], RDS_OFFSET_A),
            rds_codeword(group[1], RDS_OFFSET_B),
            rds_codeword(group[2], RDS_OFFSET_C),
            rds_codeword(group[3], RDS_OFFSET_D),
        ];
        let mut bits = Vec::with_capacity(104);
        for word in words {
            for index in (0..26).rev() {
                bits.push((word >> index) & 1 != 0);
            }
        }
        bits
    }

    fn biphase_baseband(bits: &[bool]) -> Vec<ComplexSample> {
        let mut previous_encoded = false;
        let mut samples = Vec::with_capacity(bits.len() * 8);
        for &bit in bits {
            let encoded = bit ^ previous_encoded;
            previous_encoded = encoded;
            let (first, second) = if encoded { (1.0, -1.0) } else { (-1.0, 1.0) };
            for _ in 0..4 {
                samples.push(ComplexSample::new(first, 0.0));
            }
            for _ in 0..4 {
                samples.push(ComplexSample::new(second, 0.0));
            }
        }
        samples
    }

    #[test]
    fn rds_block_checkwords_validate_and_reject_bit_errors() {
        let block = rds_codeword(0x1234, RDS_OFFSET_A);
        assert!(rds_block_is_valid(block, RDS_OFFSET_A));
        assert!(!rds_block_is_valid(block, RDS_OFFSET_B));
        for bit in 0..26 {
            assert!(
                !rds_block_is_valid(block ^ (1 << bit), RDS_OFFSET_A),
                "single-bit error {bit} slipped through the RDS CRC"
            );
        }
    }

    #[test]
    fn rds_correction_recovers_single_bit_errors() {
        for offset in [RDS_OFFSET_A, RDS_OFFSET_B, RDS_OFFSET_C, RDS_OFFSET_D] {
            let block = rds_codeword(0xBEEF, offset);
            for bit in 0..26 {
                assert_eq!(
                    rds_block_data_corrected(block ^ (1 << bit), offset),
                    Some(0xBEEF),
                    "one-bit error {bit} with offset {offset:#05X}"
                );
            }
        }
    }

    #[test]
    fn rds_assembler_recovers_ps_radio_text_and_pty() {
        let mut assembler = RdsAssembler::default();
        let ps = b"GLOBETUN";
        for segment in 0..4u16 {
            let high = u16::from(ps[segment as usize * 2]) << 8;
            let low = u16::from(ps[segment as usize * 2 + 1]);
            let block_b = (10 << 5) | segment;
            assembler.apply_group([0x1234, block_b, 0x0000, high | low]);
        }
        assert_eq!(assembler.snapshot().ps, "GLOBETUN");

        let text = b"HELLO RDS   ";
        for segment in 0..3u16 {
            let mut block_c = 0u16;
            let mut block_d = 0u16;
            for index in 0..4usize {
                let byte = u16::from(text[segment as usize * 4 + index]);
                match index {
                    0 => block_c |= byte << 8,
                    1 => block_c |= byte,
                    2 => block_d |= byte << 8,
                    _ => block_d |= byte,
                }
            }
            let block_b = (2 << 12) | (10 << 5) | segment;
            assembler.apply_group([0x1234, block_b, block_c, block_d]);
        }

        let state = assembler.snapshot();
        assert_eq!(state.radio_text, "HELLO RDS");
        assert_eq!(state.pi, "1234");
        assert_eq!(state.pty, Some(10));
        assert_eq!(state.pty_name, "Pop Music");
        assert!(state.available);
    }

    #[test]
    fn rds_baseband_decoder_recovers_pi_and_ps() {
        let ps = b"GLOBETUN";
        let mut bits = Vec::new();
        for _ in 0..8 {
            for segment in 0..4u16 {
                let block_d = (u16::from(ps[segment as usize * 2]) << 8)
                    | u16::from(ps[segment as usize * 2 + 1]);
                let block_b = (10 << 5) | segment;
                bits.extend(rds_group_bits([0x4321, block_b, 0x0000, block_d]));
            }
        }

        let mut decoder = RdsDecoder::new(250_000);
        for sample in biphase_baseband(&bits) {
            decoder.push_baseband(sample);
        }

        let state = decoder.text_state();
        assert_eq!(state.pi, "4321");
        assert_eq!(state.ps, "GLOBETUN");
        assert_eq!(state.pty, Some(10));
        assert!(state.available);
    }

    #[test]
    fn rds_full_pipeline_recovers_ps_from_modulated_mpx() {
        let ps = b"RDS TEST";
        let mut bits = Vec::new();
        for _ in 0..8 {
            for segment in 0..4u16 {
                let block_d = (u16::from(ps[segment as usize * 2]) << 8)
                    | u16::from(ps[segment as usize * 2 + 1]);
                let block_b = (10 << 5) | segment;
                bits.extend(rds_group_bits([0x1234, block_b, 0x0000, block_d]));
            }
        }

        let mut encoded = Vec::with_capacity(bits.len());
        let mut previous = false;
        for bit in bits {
            let symbol = bit ^ previous;
            encoded.push(symbol);
            previous = symbol;
        }

        let input_rate = 250_000.0f32;
        let bit_rate = 1187.5f32;
        let lead_in_seconds = 0.3f32;
        let duration = lead_in_seconds + encoded.len() as f32 / bit_rate;
        let sample_count = (duration * input_rate) as usize;
        let mut phase = 0.0f32;
        let mut bytes = Vec::with_capacity(sample_count * 2);
        for index in 0..sample_count {
            let time = index as f32 / input_rate;
            let data_time = time - lead_in_seconds;
            let symbol = if data_time >= 0.0 {
                let position = data_time * bit_rate;
                let bit_index = position.floor() as usize;
                if bit_index < encoded.len() {
                    let first_half = position - (bit_index as f32) < 0.5;
                    match (encoded[bit_index], first_half) {
                        (true, true) | (false, false) => 1.0,
                        _ => -1.0,
                    }
                } else {
                    0.0
                }
            } else {
                0.0
            };

            let pilot = (2.0 * PI * 19_000.0 * time).sin();
            let rds_carrier = (2.0 * PI * 57_000.0 * time).cos();
            let mpx = 0.1 * pilot + 0.08 * symbol * rds_carrier;
            phase += 2.0 * PI * 75_000.0 / input_rate * mpx;
            let i = (128.0 + 100.0 * phase.cos()).clamp(0.0, 255.0) as u8;
            let q = (128.0 + 100.0 * phase.sin()).clamp(0.0, 255.0) as u8;
            bytes.push(i);
            bytes.push(q);
        }

        let mut pipeline = StereoFmPipeline::new(250_000, 48_000);
        let mut audio = Vec::new();
        for chunk in bytes.as_chunks::<4096>().0 {
            pipeline.process_iq_chunk(chunk, &mut audio);
            audio.clear();
        }

        let status = pipeline.signal_status();
        assert_eq!(status.rds_pi, "1234");
        assert_eq!(status.rds_ps, "RDS TEST");
        assert!(status.rds_available, "full RDS pipeline did not lock");
    }

    /// Writes a 20 s stereo FM + RDS capture (PI 1234, PS "RDS TEST") that can
    /// be served by tools/synthetic_rtl_tcp.py for an end-to-end device test.
    #[test]
    #[ignore = "writes a synthetic 250 kHz IQ capture for rtl-tcp emulation"]
    fn generate_synthetic_rds_iq_capture() {
        let output_path = std::env::var("SYNTHETIC_IQ_OUT")
            .unwrap_or_else(|_| "synthetic-rds-250k.iq".to_string());
        let ps = b"RDS TEST";
        let mut bits = Vec::new();
        for segment in 0..4u16 {
            let block_d = (u16::from(ps[segment as usize * 2]) << 8)
                | u16::from(ps[segment as usize * 2 + 1]);
            let block_b = (10 << 5) | segment;
            bits.extend(rds_group_bits([0x1234, block_b, 0x0000, block_d]));
        }

        let input_rate = 250_000.0f32;
        let bit_rate = 1187.5f32;
        let duration_seconds = 20.0f32;
        let lead_in_seconds = 0.3f32;
        let data_bits = ((duration_seconds - lead_in_seconds) * bit_rate) as usize;
        let repeats = data_bits.div_ceil(bits.len());
        let mut bitstream = Vec::with_capacity(repeats * bits.len());
        for _ in 0..repeats {
            bitstream.extend_from_slice(&bits);
        }

        let mut encoded = Vec::with_capacity(bitstream.len());
        let mut previous = false;
        for bit in bitstream {
            let symbol = bit ^ previous;
            encoded.push(symbol);
            previous = symbol;
        }

        let sample_count = (duration_seconds * input_rate) as usize;
        let mut phase = 0.0f32;
        let mut bytes = Vec::with_capacity(sample_count * 2);
        for index in 0..sample_count {
            let time = index as f32 / input_rate;
            let data_time = time - lead_in_seconds;
            let symbol = if data_time >= 0.0 {
                let position = data_time * bit_rate;
                let bit_index = position.floor() as usize;
                if bit_index < encoded.len() {
                    let first_half = position - (bit_index as f32) < 0.5;
                    match (encoded[bit_index], first_half) {
                        (true, true) | (false, false) => 1.0,
                        _ => -1.0,
                    }
                } else {
                    0.0
                }
            } else {
                0.0
            };

            let pilot_phase = 2.0 * PI * 19_000.0 * time;
            let left = (2.0 * PI * 440.0 * time).sin() * 0.2;
            let right = (2.0 * PI * 880.0 * time).sin() * 0.2;
            let mpx = 0.5 * (left + right)
                + 0.5 * (left - right) * (2.0 * pilot_phase).sin()
                + 0.1 * pilot_phase.sin()
                + 0.08 * symbol * (2.0 * PI * 57_000.0 * time).cos();
            phase += 2.0 * PI * 75_000.0 / input_rate * mpx;
            let i = (128.0 + 100.0 * phase.cos()).clamp(0.0, 255.0) as u8;
            let q = (128.0 + 100.0 * phase.sin()).clamp(0.0, 255.0) as u8;
            bytes.push(i);
            bytes.push(q);
        }

        std::fs::write(&output_path, &bytes).expect("write synthetic IQ capture");
        println!("wrote {} bytes to {output_path}", bytes.len());

        let mut pipeline = StereoFmPipeline::new(250_000, 48_000);
        let mut audio = Vec::new();
        for chunk in bytes.as_chunks::<4096>().0 {
            pipeline.process_iq_chunk(chunk, &mut audio);
            audio.clear();
        }
        let status = pipeline.signal_status();
        assert_eq!(status.rds_pi, "1234");
        assert_eq!(status.rds_ps, "RDS TEST");
        assert!(status.rds_available, "synthetic capture did not lock RDS");
        assert!(
            status.stereo,
            "synthetic capture did not detect stereo pilot"
        );
    }

    #[test]
    #[ignore = "needs RDS_CAPTURE pointing at a raw 250 kHz IQ recording"]
    fn probe_real_iq_capture() {
        let path = std::env::var("RDS_CAPTURE").expect("set RDS_CAPTURE to an IQ file");
        let capture = std::fs::read(path).expect("capture file should be readable");
        let mut pipeline = StereoFmPipeline::new(250_000, 48_000);
        let mut output = Vec::new();
        for chunk in capture.as_chunks::<4096>().0 {
            pipeline.process_iq_chunk(chunk, &mut output);
            output.clear();
        }
        let status = pipeline.signal_status();
        println!("{status:#?}");
    }
}
