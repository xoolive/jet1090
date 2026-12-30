use super::stats::DemodCounters;
use super::{
    validate_modes_message, ModeSMessage, MODES_LONG_MSG_BITS,
    MODES_LONG_MSG_BYTES, MODES_SHORT_MSG_BITS,
};

// Minimum trailing samples needed to decode a full long message
// This matches the TRAILING_SAMPLES from the original dump1090 implementation
// which accounts for all phase variations and safety margin
const MIN_TRAILING_SAMPLES: usize = 326;

/// One preamble lasts 8 µs, about 20 samples at 2.4 MS/s
pub const PREAMBLE_SPACING: u64 = 20;

/// Incremental magnitude demodulation. Retain exactly the unscanned lookahead;
/// every candidate position is visited once, regardless of input chunk sizes.
#[cfg(any(feature = "sdr", test))]
pub(crate) struct Demodulator2400 {
    samples: Vec<u16>,
    sample_offset: u64,
    pub(crate) counters: DemodCounters,
}

#[cfg(any(feature = "sdr", test))]
impl Default for Demodulator2400 {
    fn default() -> Self {
        Self {
            samples: Vec::new(),
            sample_offset: 0,
            counters: DemodCounters::new(PREAMBLE_SPACING),
        }
    }
}

#[cfg(any(feature = "sdr", test))]
impl Demodulator2400 {
    pub(crate) fn push(&mut self, samples: &[u16]) -> Vec<(u64, ModeSMessage)> {
        self.samples.extend_from_slice(samples);
        let messages =
            scan(&self.samples, self.sample_offset, &mut self.counters)
                .into_iter()
                .map(|message| {
                    (
                        self.sample_offset + message.sample_position as u64,
                        message,
                    )
                })
                .collect();
        let scanned = self.samples.len().saturating_sub(MIN_TRAILING_SAMPLES);
        self.samples.drain(..scanned);
        debug_assert!(self.samples.len() <= MIN_TRAILING_SAMPLES);
        self.sample_offset += scanned as u64;
        messages
    }

    pub(crate) fn finish(&mut self) -> Vec<(u64, ModeSMessage)> {
        // The remaining positions lack the existing decoder's real lookahead.
        // Do not invent zero samples to force a decode at EOF.
        self.sample_offset += self.samples.len() as u64;
        self.samples.clear();
        Vec::new()
    }
}

pub fn demodulate2400(samples: &[u16]) -> Vec<ModeSMessage> {
    demodulate2400_counted(
        samples,
        0,
        &mut DemodCounters::new(PREAMBLE_SPACING),
    )
}

/// Same as [`demodulate2400`], also counting preambles into `counters`.
///
/// `offset` is the absolute sample position of the first sample, so that
/// detections are deduplicated across consecutive buffers.
pub fn demodulate2400_counted(
    samples: &[u16],
    offset: u64,
    counters: &mut DemodCounters,
) -> Vec<ModeSMessage> {
    scan(samples, offset, counters)
}

/// `offset` is the absolute position of `samples[0]`, for counting
fn scan(
    samples: &[u16],
    offset: u64,
    counters: &mut DemodCounters,
) -> Vec<ModeSMessage> {
    let mut results = vec![];

    // Ensure we have enough samples to process
    if samples.len() < MIN_TRAILING_SAMPLES {
        return results;
    }

    let mut skip_count: usize = 0;
    'jloop: for j in 0..(samples.len() - MIN_TRAILING_SAMPLES) {
        if skip_count > 0 {
            skip_count -= 1;
            continue 'jloop;
        }

        if let Some((high, base_signal, base_noise)) =
            check_preamble(&samples[j..j + 14])
        {
            counters.detect(offset + j as u64);
            // Check for enough signal
            if base_signal * 2 < 3 * base_noise {
                // about 3.5dB SNR
                continue 'jloop;
            }

            // Check that the "quiet" bits 6,7,15,16,17 are actually quiet
            if i32::from(samples[j + 5]) >= high
                || i32::from(samples[j + 6]) >= high
                || i32::from(samples[j + 7]) >= high
                || i32::from(samples[j + 8]) >= high
                || i32::from(samples[j + 14]) >= high
                || i32::from(samples[j + 15]) >= high
                || i32::from(samples[j + 16]) >= high
                || i32::from(samples[j + 17]) >= high
                || i32::from(samples[j + 18]) >= high
            {
                continue 'jloop;
            }
            counters.retain(offset + j as u64);

            // Try all phases
            let mut bestmsg = ModeSMessage {
                msg: [0_u8; MODES_LONG_MSG_BYTES],
                signal_level: 0.,
                score: -2,
                sample_position: j,
            };

            let mut msg: [u8; MODES_LONG_MSG_BYTES] =
                [0_u8; MODES_LONG_MSG_BYTES];

            for try_phase in 4..9 {
                let mut slice_loc: usize = j + 19 + (try_phase / 5);
                let mut phase = Phase::from(try_phase);

                for msg in msg.iter_mut().take(MODES_LONG_MSG_BYTES) {
                    let slice_this_byte: &[u16] = &samples[slice_loc..];

                    let starting_phase = phase;
                    let mut the_byte = 0x00;
                    let mut index = 0;
                    // for each phase-bit
                    for i in 0..8 {
                        // find if phase distance denotes a high bit
                        if phase
                            .calculate_bit(&slice_this_byte[index..index + 4])
                            > 0
                        {
                            the_byte |= 1 << (7 - i);
                        }
                        // increment to next phase, increase index
                        index = phase.increment_index(index);
                        phase = phase.next();
                    }
                    // save bytes and move the next starting phase
                    *msg = the_byte;
                    slice_loc += index;
                    phase = starting_phase.next_start();
                }

                let score = validate_modes_message(&msg);

                if score > bestmsg.score {
                    bestmsg.msg.clone_from_slice(&msg);
                    bestmsg.score = score;

                    let mut scaled_signal_power = 0_u64;
                    // Mean power over the message bits (2.4 samples
                    // per bit), as in readsb
                    let msgbits = if msg[0] & 0x80 != 0 {
                        MODES_LONG_MSG_BITS
                    } else {
                        MODES_SHORT_MSG_BITS
                    };
                    let signal_len = msgbits * 12 / 5;
                    for k in 0..signal_len {
                        let mag = samples[j + 19 + k] as u64;
                        scaled_signal_power += mag * mag;
                    }
                    let signal_power =
                        scaled_signal_power as f64 / 65535.0 / 65535.0;
                    bestmsg.signal_level = signal_power / signal_len as f64;
                }
            }

            // Do we have a candidate?
            if bestmsg.score < 0 {
                continue 'jloop;
            }

            results.push(bestmsg);
        }
    }

    results
}

fn check_preamble(preamble: &[u16]) -> Option<(i32, u32, u32)> {
    // This gets rid of the 3 core::panicking::panic_bounds_check calls,
    // but doesn't look to improve performance
    assert!(preamble.len() == 14);

    // quick check: we must have a rising edge 0->1 and a falling edge 12->13
    if !(preamble[0] < preamble[1] && preamble[12] > preamble[13]) {
        return None;
    }

    // check the rising and falling edges of signal
    if preamble[1] > preamble[2] &&                                       // 1
       preamble[2] < preamble[3] && preamble[3] > preamble[4] &&          // 3
       preamble[8] < preamble[9] && preamble[9] > preamble[10] &&         // 9
       preamble[10] < preamble[11]
    {
        // 11-12
        // peaks at 1,3,9,11-12: phase 3
        let high = (i32::from(preamble[1])
            + i32::from(preamble[3])
            + i32::from(preamble[9])
            + i32::from(preamble[11])
            + i32::from(preamble[12]))
            / 4;
        let base_signal = u32::from(preamble[1])
            + u32::from(preamble[3])
            + u32::from(preamble[9]);
        let base_noise = u32::from(preamble[5])
            + u32::from(preamble[6])
            + u32::from(preamble[7]);
        Some((high, base_signal, base_noise))
    } else if preamble[1] > preamble[2] &&                                // 1
              preamble[2] < preamble[3] && preamble[3] > preamble[4] &&   // 3
              preamble[8] < preamble[9] && preamble[9] > preamble[10] &&  // 9
              preamble[11] < preamble[12]
    {
        // 12
        // peaks at 1,3,9,12: phase 4
        let high = (i32::from(preamble[1])
            + i32::from(preamble[3])
            + i32::from(preamble[9])
            + i32::from(preamble[12]))
            / 4;
        let base_signal = u32::from(preamble[1])
            + u32::from(preamble[3])
            + u32::from(preamble[9])
            + u32::from(preamble[12]);
        let base_noise = u32::from(preamble[5])
            + u32::from(preamble[6])
            + u32::from(preamble[7])
            + u32::from(preamble[8]);
        Some((high, base_signal, base_noise))
    } else if preamble[1] > preamble[2] &&                                // 1
              preamble[2] < preamble[3] && preamble[4] > preamble[5] &&   // 3-4
              preamble[8] < preamble[9] && preamble[10] > preamble[11] && // 9-10
              preamble[11] < preamble[12]
    {
        // 12
        // peaks at 1,3-4,9-10,12: phase 5
        let high = (i32::from(preamble[1])
            + i32::from(preamble[3])
            + i32::from(preamble[4])
            + i32::from(preamble[9])
            + i32::from(preamble[10])
            + i32::from(preamble[12]))
            / 4;
        let base_signal = u32::from(preamble[1]) + u32::from(preamble[12]);
        let base_noise = u32::from(preamble[6]) + u32::from(preamble[7]);
        Some((high, base_signal, base_noise))
    } else if preamble[1] > preamble[2] &&                                 // 1
              preamble[3] < preamble[4] && preamble[4] > preamble[5] &&    // 4
              preamble[9] < preamble[10] && preamble[10] > preamble[11] && // 10
              preamble[11] < preamble[12]
    {
        // 12
        // peaks at 1,4,10,12: phase 6
        let high = (i32::from(preamble[1])
            + i32::from(preamble[4])
            + i32::from(preamble[10])
            + i32::from(preamble[12]))
            / 4;
        let base_signal = u32::from(preamble[1])
            + u32::from(preamble[4])
            + u32::from(preamble[10])
            + u32::from(preamble[12]);
        let base_noise = u32::from(preamble[5])
            + u32::from(preamble[6])
            + u32::from(preamble[7])
            + u32::from(preamble[8]);
        Some((high, base_signal, base_noise))
    } else if preamble[2] > preamble[3] &&                                 // 1-2
              preamble[3] < preamble[4] && preamble[4] > preamble[5] &&    // 4
              preamble[9] < preamble[10] && preamble[10] > preamble[11] && // 10
              preamble[11] < preamble[12]
    {
        // 12
        // peaks at 1-2,4,10,12: phase 7
        let high = (i32::from(preamble[1])
            + i32::from(preamble[2])
            + i32::from(preamble[4])
            + i32::from(preamble[10])
            + i32::from(preamble[12]))
            / 4;
        let base_signal = u32::from(preamble[4])
            + u32::from(preamble[10])
            + u32::from(preamble[12]);
        let base_noise = u32::from(preamble[6])
            + u32::from(preamble[7])
            + u32::from(preamble[8]);
        Some((high, base_signal, base_noise))
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug)]
enum Phase {
    /// 0|2|4|1|3|0|2|4 -> One
    Zero,
    /// 1|3|0|2|4|1|3|0 -> Two
    One,
    /// 2|4|1|3|0|2|4|1 -> Three
    Two,
    /// 3|0|2|4|1|3|0|2 -> Four
    Three,
    /// 4|1|3|0|2|4|1|3 -> Zero
    Four,
}

impl From<usize> for Phase {
    fn from(num: usize) -> Self {
        match num % 5 {
            0 => Self::Zero,
            1 => Self::One,
            2 => Self::Two,
            3 => Self::Three,
            4 => Self::Four,
            _ => unimplemented!(),
        }
    }
}

impl Phase {
    /// Increment from 0..4 for incrementing the starting phase
    fn next_start(self) -> Self {
        match self {
            Self::Zero => Self::One,
            Self::One => Self::Two,
            Self::Two => Self::Three,
            Self::Three => Self::Four,
            Self::Four => Self::Zero,
        }
    }

    /// Increment by expected next phase transition for bit denoting
    fn next(self) -> Self {
        match self {
            Self::Zero => Self::Two,
            Self::Two => Self::Four,
            Self::Four => Self::One,
            Self::One => Self::Three,
            Self::Three => Self::Zero,
        }
    }

    /// Amount of mag indexs used, for adding to the next start index
    fn increment_index(self, index: usize) -> usize {
        index
            + match self {
                Self::Zero | Self::Two | Self::One => 2,
                Self::Four | Self::Three => 3,
            }
    }

    /// Calculate the PPM bit
    #[inline(always)]
    fn calculate_bit(self, m: &[u16]) -> i32 {
        let m0 = i32::from(m[0]);
        let m1 = i32::from(m[1]);
        let m2 = i32::from(m[2]);
        match self {
            Self::Zero => 5 * m0 - 3 * m1 - 2 * m2,
            Self::One => 4 * m0 - m1 - 3 * m2,
            Self::Two => 3 * m0 + m1 - 4 * m2,
            Self::Three => 2 * m0 + 3 * m1 - 5 * m2,
            Self::Four => m0 + 5 * m1 - 5 * m2 - i32::from(m[3]),
        }
    }
}
