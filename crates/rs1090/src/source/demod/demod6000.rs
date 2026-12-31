//! 6 MS/s ADS-B Demodulator
//!
//! Native 6.0 MS/s energy/correlation-based demodulator designed for non RTL-SDR
//! SDRs capable of providing 6 MS/s IQ samples (e.g., Airspy, SDRplay, HackRF).
//! Provides superior weak-signal recovery and collision tolerance compared to 2.4 MS/s.
//!
//! # Performance Targets
//!
//! - CPU: <1 core @ 6 MS/s
//! - Latency: <2 ms
//! - Throughput: ≥1000 msg/s
//! - Message gain vs 2.4 MS/s: +15-30%
//!
//! # Signal Processing Pipeline
//!
//! ```text
//! IQ (i16) → sum of 3 samples (matched to a 0.5 µs pulse) → energy
//!          → preamble pulses against the gaps between them
//!          → bit decoding → CRC validation
//! ```
//!
//! Decisions only compare energies with each other, never with an absolute
//! level: messages are decoded the same way whatever the gain of the receiver.
//!
//! # References
//!
//! - ICAO Annex 10 Vol IV (Mode S specifications)

use super::stats::DemodCounters;
use super::{
    validate_modes_message, ModeSMessage, MODES_LONG_MSG_BITS,
    MODES_LONG_MSG_BYTES, MODES_SHORT_MSG_BITS, MODES_SHORT_MSG_BYTES,
};

/// Demodulator configuration
const SAMPLE_RATE: u32 = 6_000_000; // 6 MS/s
const SYMBOL_RATE: u32 = 1_000_000; // 1 Mbps (Mode S)
const SAMPLES_PER_BIT: usize = (SAMPLE_RATE / SYMBOL_RATE) as usize; // 6 samples/bit

/// Preamble timing (in microseconds) per DO-260B
/// Mode S preamble has 4 pulses at 0.0, 1.0, 3.5, 4.5 µs (each 0.5 µs wide)
/// Data bits start at 8.0 µs
/// Preamble pulse positions in samples @ 6 MS/s
/// 0.0µs=0, 1.0µs=6, 3.5µs=21, 4.5µs=27
/// Each pulse is 0.5µs = 3 samples wide
const PREAMBLE_PULSES: [usize; 4] = [0, 6, 21, 27];
/// Positions without any pulse in a preamble
const PREAMBLE_GAPS: [usize; 10] = [3, 9, 12, 15, 18, 24, 30, 33, 36, 39];

/// Preamble length in samples (from start of preamble to start of data)
/// Data starts at 8.0 µs = 48 samples
const PREAMBLE_LENGTH_SAMPLES: usize = 48;

/// Detections closer than one preamble are counted once
pub const PREAMBLE_SPACING: u64 = PREAMBLE_LENGTH_SAMPLES as u64;

/// Samples in a pulse (0.5 µs)
const SAMPLES_PER_PULSE: usize = 3;

/// Samples needed after the start of a candidate: the longest message, plus the
/// search for its exact position
const LOOKAHEAD: usize = PREAMBLE_LENGTH_SAMPLES
    + MODES_LONG_MSG_BITS * SAMPLES_PER_BIT
    + SAMPLES_PER_PULSE
    - 1;

/// Minimum ratio between the mean energy of the pulses and that of the gaps
const MIN_PULSE_RATIO: f32 = 5.;

/// Minimum ratio between the energy of each pulse and the mean of the gaps
const MIN_WEAKEST_PULSE_RATIO: f32 = 1.5;

/// Energy of the pulse that would start at each sample.
///
/// The samples of a pulse are summed before taking the power: they add up in
/// phase, unlike noise. A carrier offset of 500 kHz only costs 1 dB.
#[derive(Default)]
struct PulseFilter {
    /// Last two samples received
    previous: [[f32; 2]; SAMPLES_PER_PULSE - 1],
    received: usize,
}

impl PulseFilter {
    /// Appends the raw power of the sample, and the energy of the pulse
    /// starting two samples before.
    fn push(
        &mut self,
        [i, q]: [i16; 2],
        energy: &mut Vec<f32>,
        power: &mut Vec<f32>,
    ) {
        let (i, q) = (f32::from(i), f32::from(q));
        power.push(i * i + q * q);
        let [a, b] = self.previous;
        if self.received == self.previous.len() {
            let (i, q) = (a[0] + b[0] + i, a[1] + b[1] + q);
            energy.push(i * i + q * q);
        } else {
            self.received += 1;
        }
        self.previous = [b, [i, q]];
    }
}

/// Look for a preamble starting at `pos`: four pulses above the gaps.
///
/// `offset` is the absolute position of `energy[0]`, for counting.
fn detect_preamble(
    energy: &[f32],
    pos: usize,
    offset: u64,
    counters: &mut DemodCounters,
) -> bool {
    let Some(window) = energy.get(pos..pos + PREAMBLE_LENGTH_SAMPLES) else {
        return false;
    };
    let pulses = PREAMBLE_PULSES.map(|tap| window[tap]);
    let gaps = PREAMBLE_GAPS.iter().map(|&tap| window[tap]).sum::<f32>()
        / PREAMBLE_GAPS.len() as f32;
    let mean = pulses.iter().sum::<f32>() / pulses.len() as f32;
    if mean <= MIN_PULSE_RATIO * gaps {
        return false;
    }
    counters.detect(offset + pos as u64);
    if pulses.iter().any(|&p| p <= MIN_WEAKEST_PULSE_RATIO * gaps) {
        return false;
    }
    counters.retain(offset + pos as u64);
    true
}

/// Decode bits from the energy of their two halves: 1 if the pulse is in the
/// first one, 0 if it is in the second one (PPM).
///
/// Returns None if the message is not complete.
fn decode_bits<const BYTES: usize>(
    energy: &[f32],
    start: usize,
) -> Option<[u8; BYTES]> {
    let last = start + (BYTES * 8 - 1) * SAMPLES_PER_BIT + SAMPLES_PER_PULSE;
    if last >= energy.len() {
        return None;
    }
    let mut message = [0; BYTES];
    for (index, bit) in energy[start..=last].chunks(SAMPLES_PER_BIT).enumerate()
    {
        if bit[0] > bit[SAMPLES_PER_PULSE] {
            message[index / 8] |= 0x80 >> (index % 8);
        }
    }
    Some(message)
}

/// Demodulate IQ samples at 6 MS/s and extract Mode S messages
///
/// # Arguments
/// * `iq_samples` - Interleaved I/Q samples as i16 pairs [I0, Q0, I1, Q1, ...]
///
/// # Returns
/// Vector of successfully decoded Mode S messages with CRC validation
pub fn demodulate6000(iq_samples: &[i16]) -> Vec<ModeSMessage> {
    demodulate6000_counted(
        iq_samples,
        0,
        &mut DemodCounters::new(PREAMBLE_SPACING),
    )
}

/// Same as [`demodulate6000`], also counting preambles into `counters`.
///
/// `offset` is the absolute sample position of the first sample, so that
/// detections are deduplicated across consecutive buffers.
pub fn demodulate6000_counted(
    iq_samples: &[i16],
    offset: u64,
    counters: &mut DemodCounters,
) -> Vec<ModeSMessage> {
    let mut filter = PulseFilter::default();
    let mut energy = Vec::with_capacity(iq_samples.len() / 2);
    let mut power = Vec::with_capacity(iq_samples.len() / 2);
    for &sample in iq_samples.as_chunks::<2>().0 {
        filter.push(sample, &mut energy, &mut power);
    }
    scan_energy(&energy, &power, &mut 0, true, offset, counters)
}

/// Continuous filtering/detection with bounded undecided lookahead. Each raw
/// sample and candidate position is processed once; detection and validation
/// are the same as the one-shot decoder.
#[cfg(any(feature = "sdr", test))]
pub(crate) struct Demodulator6000 {
    filter: PulseFilter,
    energy: Vec<f32>,
    /// Raw magnitude², from the same sample as `energy` (two more values)
    power: Vec<f32>,
    cursor: usize,
    sample_offset: u64,
    pub(crate) counters: DemodCounters,
}

#[cfg(any(feature = "sdr", test))]
impl Default for Demodulator6000 {
    fn default() -> Self {
        Self {
            filter: PulseFilter::default(),
            energy: Vec::new(),
            power: Vec::new(),
            cursor: 0,
            sample_offset: 0,
            counters: DemodCounters::new(PREAMBLE_SPACING),
        }
    }
}

#[cfg(any(feature = "sdr", test))]
impl Demodulator6000 {
    pub(crate) fn push(&mut self, iq: &[[i16; 2]]) -> Vec<(u64, ModeSMessage)> {
        for &sample in iq {
            self.filter.push(sample, &mut self.energy, &mut self.power);
        }
        self.scan(false)
    }

    pub(crate) fn finish(&mut self) -> Vec<(u64, ModeSMessage)> {
        // Only actually received samples: short frames in the final tail can
        // still validate, while incomplete payloads fail normal bounds checks.
        self.scan(true)
    }

    fn scan(&mut self, final_input: bool) -> Vec<(u64, ModeSMessage)> {
        let messages = scan_energy(
            &self.energy,
            &self.power,
            &mut self.cursor,
            final_input,
            self.sample_offset,
            &mut self.counters,
        )
        .into_iter()
        .map(|message| {
            (self.sample_offset + message.sample_position as u64, message)
        })
        .collect();
        // The last message ends with the samples, after the last energy
        let consumed = self.cursor.min(self.energy.len());
        self.energy.drain(..consumed);
        self.power.drain(..consumed);
        self.sample_offset += consumed as u64;
        self.cursor = 0;
        debug_assert!(self.energy.len() < LOOKAHEAD);
        messages
    }
}

/// Mean raw power over the message bits, as a fraction of full scale
/// (the same scale as the 2.4 MS/s demodulator)
fn signal_level(power: &[f32], start: usize, bits: usize) -> f64 {
    let samples = &power[start..start + bits * SAMPLES_PER_BIT];
    let sum: f64 = samples.iter().map(|&p| f64::from(p)).sum();
    sum / samples.len() as f64 / (32767.0 * 32767.0)
}

fn scan_energy(
    energy: &[f32],
    power: &[f32],
    cursor: &mut usize,
    final_input: bool,
    offset: u64,
    counters: &mut DemodCounters,
) -> Vec<ModeSMessage> {
    let mut results = Vec::new();
    let mut pos = *cursor;
    while pos < energy.len() {
        // Defer the decision until both existing short/long alternatives are
        // available. EOF uses the actual-sample bounds instead.
        if !final_input && energy.len() - pos < LOOKAHEAD {
            break;
        }
        // A failed cue may precede a genuine preamble by only one sample: try
        // all positions, the CRC/DF checks tell which one is right.
        if !detect_preamble(energy, pos, offset, counters) {
            pos += 1;
            continue;
        }
        let start = pos + PREAMBLE_LENGTH_SAMPLES;
        let Some(short) = decode_bits::<MODES_SHORT_MSG_BYTES>(energy, start)
        else {
            pos += 1;
            continue;
        };
        // Short messages are padded with zeros
        let mut msg = [0; MODES_LONG_MSG_BYTES];
        let (score, bits) = if short[0] & 0x80 == 0 {
            msg[..MODES_SHORT_MSG_BYTES].copy_from_slice(&short);
            (validate_modes_message(&short), MODES_SHORT_MSG_BITS)
        } else if let Some(long) = decode_bits(energy, start) {
            msg = long;
            (validate_modes_message(&msg), MODES_LONG_MSG_BITS)
        } else {
            (-2, MODES_LONG_MSG_BITS)
        };
        if score < 0 {
            pos += 1;
            continue;
        }
        // Strong pulses are detected before they are complete: the message
        // starts where they are the strongest
        let pulses = |pos: usize| -> f32 {
            let energy = |tap| energy.get(pos + tap).copied().unwrap_or(0.);
            PREAMBLE_PULSES.into_iter().map(energy).sum()
        };
        let length = PREAMBLE_LENGTH_SAMPLES + bits * SAMPLES_PER_BIT;
        for _ in 1..SAMPLES_PER_PULSE {
            if pos + length < power.len() && pulses(pos + 1) > pulses(pos) {
                pos += 1;
            }
        }
        let start = pos + PREAMBLE_LENGTH_SAMPLES;
        results.push(ModeSMessage {
            msg,
            signal_level: signal_level(power, start, bits),
            score,
            sample_position: pos,
        });
        // Skip ahead to avoid re-detecting same message
        pos += length;
    }

    *cursor = pos;
    results
}
