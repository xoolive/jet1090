//! Receiver and demodulator statistics for IQ sources.
//!
//! [`DemodStatsTracker`] accumulates per-chunk observations and emits a
//! [`DemodStats`] snapshot for every second of *signal* (counted in samples,
//! not wall-clock time), so that IQ file replays at any speed produce the same
//! figures as a live receiver.
//!
//! All levels are in dBFS: `10 log10(I² + Q²)` with full scale at 1.0, the
//! same scale as the `rssi` of decoded messages.

use std::time::{Duration, Instant};

use num_complex::Complex;
use serde::{Deserialize, Serialize};

/// One sample in `NOISE_STRIDE` is kept to estimate the noise floor
const NOISE_STRIDE: u64 = 64;

/// I or Q at or above this fraction of full scale counts as clipped
const CLIP_THRESHOLD: f32 = 0.98;

/// Accepted messages above this level (dBFS) count as strong signals
const STRONG_SIGNAL_DBFS: f32 = -3.;

/// Preamble funnel counters filled by the demodulators.
///
/// Demodulators test every sample position, so one physical preamble is
/// usually seen at several adjacent positions. Detections closer than
/// `spacing` samples to the previous one are counted once.
#[derive(Debug, Clone, Copy)]
pub struct DemodCounters {
    /// Positions whose shape or correlation looks like a preamble
    pub detected: u64,
    /// Detections that also passed the signal-to-noise and pulse checks,
    /// and were therefore decoded and validated
    pub retained: u64,
    spacing: u64,
    last_detected: Option<u64>,
    last_retained: Option<u64>,
}

impl DemodCounters {
    pub fn new(spacing: u64) -> Self {
        Self {
            detected: 0,
            retained: 0,
            spacing,
            last_detected: None,
            last_retained: None,
        }
    }

    pub(crate) fn detect(&mut self, position: u64) {
        if Self::is_new(&mut self.last_detected, position, self.spacing) {
            self.detected += 1;
        }
    }

    pub(crate) fn retain(&mut self, position: u64) {
        if Self::is_new(&mut self.last_retained, position, self.spacing) {
            self.retained += 1;
        }
    }

    fn is_new(last: &mut Option<u64>, position: u64, spacing: u64) -> bool {
        let new = last.is_none_or(|last| position >= last + spacing);
        if new {
            *last = Some(position);
        }
        new
    }

    /// Return the counts and reset them, keeping the deduplication state
    pub fn take(&mut self) -> (u64, u64) {
        let counts = (self.detected, self.retained);
        self.detected = 0;
        self.retained = 0;
        counts
    }
}

/// Level percentiles of accepted messages, in dBFS
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SignalLevels {
    pub p10: f32,
    pub p50: f32,
    pub p90: f32,
    pub max: f32,
}

/// Statistics over about one second of signal from an IQ source
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DemodStats {
    /// End of the window, in seconds since the epoch (system time for live
    /// receivers, capture time for files)
    pub timestamp: f64,
    /// Duration of signal in the window, in seconds (samples / sample rate,
    /// to the millisecond)
    pub duration: f64,
    /// Nominal sample rate, in samples per second
    pub sample_rate: f64,
    /// Median sample power, in dBFS
    pub noise_floor: f32,
    /// Fraction of samples with I or Q at or above 98% of full scale (to
    /// 10⁻⁶)
    pub clipped: f64,
    /// Level of accepted messages, `None` without messages
    pub signal: Option<SignalLevels>,
    /// Median level of accepted messages above the noise floor, in dB
    pub snr: Option<f32>,
    /// Accepted messages above -3 dBFS, a sign of excessive gain
    pub strong_signals: u64,
    /// Preambles detected (shape or correlation)
    pub preambles_detected: u64,
    /// Preambles that passed the signal-to-noise and pulse checks
    pub preambles_retained: u64,
    /// Messages that passed CRC and address validation
    pub messages: u64,
    /// Accepted messages per second of signal (to 0.1)
    pub message_rate: f64,
    /// Demodulation time over signal duration (to 10⁻⁴); above 1, the
    /// receiver cannot keep up in real time
    pub cpu_load: f64,
    /// Live receivers only: samples missing since the start of the stream,
    /// estimated from the wall clock (one buffer of tolerance)
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub sample_deficit: Option<u64>,
}

#[derive(Default)]
struct Window {
    samples: u64,
    noise: Vec<f32>,
    clipped: u64,
    levels: Vec<f32>,
    detected: u64,
    retained: u64,
    busy: Duration,
}

/// Accumulates chunk observations into one [`DemodStats`] per second of
/// signal.
pub struct DemodStatsTracker {
    sample_rate: f64,
    total_samples: u64,
    /// Live receivers: arrival of the first chunk, and samples up to it
    clock: Option<(Instant, u64)>,
    window: Window,
    noise_floor: Option<f32>,
}

impl DemodStatsTracker {
    pub fn new(sample_rate: f64) -> Self {
        Self {
            sample_rate,
            total_samples: 0,
            clock: None,
            window: Window::default(),
            noise_floor: None,
        }
    }

    /// Signal-to-noise ratio of a message level (dBFS) against the noise
    /// floor of the last snapshot (`None` during the first second of signal)
    pub fn snr(&self, level: f32) -> Option<f32> {
        self.noise_floor.map(|noise_floor| level - noise_floor)
    }

    /// Record one chunk of IQ samples and what was demodulated from it.
    ///
    /// - `counters` are the preamble counts since the previous chunk;
    /// - `levels` are the signal levels of accepted messages, in dBFS;
    /// - `busy` is the time spent demodulating;
    /// - `timestamp` is the time at the end of the chunk, in seconds;
    /// - `arrival` is the wall-clock arrival of a live chunk, `None` for
    ///   files.
    ///
    /// Returns a snapshot when the window reaches one second of signal.
    pub fn record(
        &mut self,
        chunk: &[Complex<f32>],
        counters: (u64, u64),
        levels: impl IntoIterator<Item = f32>,
        busy: Duration,
        timestamp: f64,
        arrival: Option<Instant>,
    ) -> Option<DemodStats> {
        let window = &mut self.window;
        let first =
            (NOISE_STRIDE - self.total_samples % NOISE_STRIDE) % NOISE_STRIDE;
        for sample in chunk
            .iter()
            .skip(first as usize)
            .step_by(NOISE_STRIDE as usize)
        {
            window.noise.push(sample.norm_sqr());
            if sample.re.abs() >= CLIP_THRESHOLD
                || sample.im.abs() >= CLIP_THRESHOLD
            {
                window.clipped += 1;
            }
        }
        window.samples += chunk.len() as u64;
        window.detected += counters.0;
        window.retained += counters.1;
        window.levels.extend(levels);
        window.busy += busy;
        self.total_samples += chunk.len() as u64;

        let sample_deficit = arrival.map(|now| {
            let (start, base) =
                *self.clock.get_or_insert((now, self.total_samples));
            let expected =
                now.duration_since(start).as_secs_f64() * self.sample_rate;
            let received = (self.total_samples - base) as f64;
            (expected - received - chunk.len() as f64).max(0.) as u64
        });

        if (window.samples as f64) < self.sample_rate {
            return None;
        }
        let window = std::mem::take(&mut self.window);
        let stats =
            snapshot(window, self.sample_rate, timestamp, sample_deficit);
        self.noise_floor = Some(stats.noise_floor);
        Some(stats)
    }
}

fn median(values: &mut [f32]) -> Option<f32> {
    if values.is_empty() {
        return None;
    }
    let middle = values.len() / 2;
    Some(*values.select_nth_unstable_by(middle, f32::total_cmp).1)
}

/// Round to a resolution of `1 / scale`, to keep JSON output short
fn round(value: f64, scale: f64) -> f64 {
    (value * scale).round() / scale
}

fn dbfs(power: f32) -> f32 {
    10. * power.max(1e-12).log10()
}

fn snapshot(
    mut window: Window,
    sample_rate: f64,
    timestamp: f64,
    sample_deficit: Option<u64>,
) -> DemodStats {
    let duration = window.samples as f64 / sample_rate;
    let noise_floor = dbfs(median(&mut window.noise).unwrap_or(0.));
    let clipped = if window.noise.is_empty() {
        0.
    } else {
        window.clipped as f64 / window.noise.len() as f64
    };
    window.levels.sort_unstable_by(f32::total_cmp);
    let levels = &window.levels;
    let percentile =
        |p: f64| levels[((levels.len() - 1) as f64 * p).round() as usize];
    let signal = (!levels.is_empty()).then(|| SignalLevels {
        p10: percentile(0.1),
        p50: percentile(0.5),
        p90: percentile(0.9),
        max: levels[levels.len() - 1],
    });
    let messages = levels.len() as u64;
    DemodStats {
        timestamp,
        duration: round(duration, 1e3),
        sample_rate,
        noise_floor,
        clipped: round(clipped, 1e6),
        snr: signal.map(|s| s.p50 - noise_floor),
        signal,
        strong_signals: levels
            .iter()
            .filter(|&&level| level > STRONG_SIGNAL_DBFS)
            .count() as u64,
        preambles_detected: window.detected,
        preambles_retained: window.retained,
        messages,
        message_rate: round(messages as f64 / duration, 1e1),
        cpu_load: round(window.busy.as_secs_f64() / duration, 1e4),
        sample_deficit,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adjacent_detections_count_once() {
        let mut counters = DemodCounters::new(20);
        for position in [100, 101, 102, 119, 120, 121, 500] {
            counters.detect(position);
        }
        counters.retain(101);
        assert_eq!(counters.take(), (3, 1));
        // Deduplication survives a reset across chunk boundaries
        counters.detect(130);
        assert_eq!(counters.take(), (0, 0));
    }

    #[test]
    fn one_snapshot_per_second_of_signal() {
        let rate = 2.4e6;
        let mut tracker = DemodStatsTracker::new(rate);
        // Constant amplitude 0.1 → -20 dBFS; one sample in 1000 clipped
        let chunk: Vec<_> = (0..240_000)
            .map(|i| {
                if i % 1000 == 0 {
                    Complex::new(1.0, 0.)
                } else {
                    Complex::new(0.1, 0.)
                }
            })
            .collect();
        let mut snapshots = vec![];
        for i in 0..25 {
            let levels = if i == 0 {
                vec![-30., -10., -2.]
            } else {
                vec![]
            };
            snapshots.extend(tracker.record(
                &chunk,
                (5, 2),
                levels,
                Duration::from_millis(10),
                i as f64 * 0.1,
                None,
            ));
        }
        assert_eq!(snapshots.len(), 2);
        let first = &snapshots[0];
        assert_eq!(first.duration, 1.);
        assert!((first.noise_floor + 20.).abs() < 1e-3);
        assert!(first.clipped > 0. && first.clipped < 0.01);
        assert_eq!(first.messages, 3);
        assert_eq!(first.strong_signals, 1);
        assert_eq!(first.preambles_detected, 50);
        assert_eq!(first.preambles_retained, 20);
        let signal = first.signal.unwrap();
        assert_eq!((signal.p10, signal.p50, signal.max), (-30., -10., -2.));
        assert!((first.snr.unwrap() - 10.).abs() < 1e-3);
        assert!((first.cpu_load - 0.1).abs() < 1e-9);
        assert_eq!(first.sample_deficit, None);
        assert!(snapshots[1].signal.is_none() && snapshots[1].snr.is_none());
    }

    #[test]
    fn live_deficit_is_measured_against_the_wall_clock() {
        let rate = 1000.;
        let mut tracker = DemodStatsTracker::new(rate);
        let chunk = vec![Complex::new(0.1, 0.); 100];
        let start = Instant::now();
        // Chunks arrive every 100 ms, but the third one is 400 ms late
        let mut last = None;
        for (i, delay) in [0, 100, 600, 700, 800, 900, 1000, 1100, 1200, 1300]
            .into_iter()
            .enumerate()
        {
            last = tracker
                .record(
                    &chunk,
                    (0, 0),
                    [],
                    Duration::ZERO,
                    i as f64,
                    Some(start + Duration::from_millis(delay)),
                )
                .or(last);
        }
        assert_eq!(last.unwrap().sample_deficit, Some(300));
    }
}
