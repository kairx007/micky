//! Loudness as people hear it, in LUFS, after ITU-R BS.1770-4. Mono only.

use std::f64::consts::PI;

use crate::dsp::biquad::Biquad;
use crate::dsp::{finite, power_to_db};

/// Makes a 997 Hz sine at full scale read -3.01 LUFS.
const OFFSET_DB: f32 = -0.691;
const ABSOLUTE_GATE: f32 = -70.0;
const RELATIVE_GATE_DB: f32 = -10.0;
/// Loudness is read over 400 ms, which moves on in steps of 100 ms.
const STEPS_PER_SEC: u32 = 10;
const WINDOW_STEPS: usize = 4;

/// The standard's two filters: a shelf for the effect of the head, then a high-pass.
fn k_weighting(rate: u32) -> [Biquad; 2] {
    // The standard lists coefficients for 48 kHz only. These are the analogue values behind them.
    let warped = |hz: f64| (PI * hz / f64::from(rate)).tan();
    let poles = |k: f64, q: f64| {
        [
            1.0 + k / q + k * k,
            2.0 * (k * k - 1.0),
            1.0 - k / q + k * k,
        ]
    };

    let (k, q) = (warped(1_681.974_450_955_533), 0.707_175_236_955_419_6);
    let high = 10f64.powf(3.999_843_853_973_347 / 20.0);
    let middle = high.powf(0.499_666_774_154_541_6);
    let shelf = [
        high + middle * k / q + k * k,
        2.0 * (k * k - high),
        high - middle * k / q + k * k,
    ];
    let shelf = Biquad::from_coeffs(shelf, poles(k, q));

    let (k, q) = (warped(38.135_470_876_024_44), 0.500_327_037_323_877_3);
    let [a0, a1, a2] = poles(k, q);
    // The standard leaves the numerator as it is.
    let high_pass = Biquad::from_coeffs([1.0, -2.0, 1.0], [1.0, a1 / a0, a2 / a0]);
    [shelf, high_pass]
}

fn lufs(power: f64) -> f32 {
    power_to_db(power) + OFFSET_DB
}

/// Weighted power of each 100 ms, whatever the size of the blocks it arrives in.
struct Steps {
    filters: [Biquad; 2],
    len: usize,
    filled: usize,
    energy: f64,
}

impl Steps {
    fn new(rate: u32) -> Self {
        Steps {
            filters: k_weighting(rate),
            len: (rate / STEPS_PER_SEC).max(1) as usize,
            filled: 0,
            energy: 0.0,
        }
    }

    fn push(&mut self, x: &[f32], on_step: &mut dyn FnMut(f64)) {
        const CHUNK: usize = 256;
        for x in x.chunks(CHUNK) {
            let mut weighted = [0.0; CHUNK];
            for (w, s) in weighted.iter_mut().zip(x) {
                *w = finite(*s) as f32;
            }
            let weighted = &mut weighted[..x.len()];
            self.filters.iter_mut().for_each(|f| f.process(weighted));
            for s in weighted {
                self.energy += f64::from(*s).powi(2);
                self.filled += 1;
                if self.filled == self.len {
                    on_step(self.energy / self.len as f64);
                    (self.filled, self.energy) = (0, 0.0);
                }
            }
        }
    }
}

/// Loudness of what is playing now.
pub struct LoudnessMeter {
    steps: Steps,
    /// The last four, as a ring.
    powers: [f64; WINDOW_STEPS],
    count: usize,
}

impl LoudnessMeter {
    pub fn new(rate: u32) -> Self {
        LoudnessMeter {
            steps: Steps::new(rate),
            powers: [0.0; WINDOW_STEPS],
            count: 0,
        }
    }

    pub fn push(&mut self, x: &[f32]) {
        let (powers, count) = (&mut self.powers, &mut self.count);
        self.steps.push(x, &mut |power| {
            powers[*count % WINDOW_STEPS] = power;
            *count += 1;
        });
    }

    /// Over the last 400 ms, updated every 100 ms. In the first 400 ms, over what there is.
    pub fn momentary_lufs(&self) -> f32 {
        let filled = self.count.clamp(1, WINDOW_STEPS);
        lufs(self.powers[..filled].iter().sum::<f64>() / filled as f64)
    }

    /// Over the last full 100 ms only.
    pub fn newest_lufs(&self) -> f32 {
        lufs(self.powers[(self.count + WINDOW_STEPS - 1) % WINDOW_STEPS])
    }
}

/// Loudness of a whole clip without its pauses. `None` for silence and for less than 400 ms.
pub fn integrated_lufs(x: &[f32], rate: u32) -> Option<f32> {
    let mut steps = Vec::new();
    Steps::new(rate).push(x, &mut |power| steps.push(power));
    let blocks = steps.windows(WINDOW_STEPS);
    let blocks: Vec<f64> = blocks
        .map(|w| w.iter().sum::<f64>() / WINDOW_STEPS as f64)
        .collect();
    let gated = |gate: f32| {
        let loud = blocks.iter().filter(|p| lufs(**p) > gate);
        let (sum, n) = loud.fold((0.0, 0u32), |(sum, n), p| (sum + p, n + 1));
        (n > 0).then(|| lufs(sum / f64::from(n)))
    };
    let gate = gated(ABSOLUTE_GATE)? + RELATIVE_GATE_DB;
    gated(gate.max(ABSOLUTE_GATE))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth::{silence, sine, white_noise};

    const RATES: [u32; 5] = [8_000, 16_000, 44_100, 48_000, 96_000];

    #[track_caller]
    fn assert_lufs(x: &[f32], rate: u32, want: f32) {
        let got = integrated_lufs(x, rate).unwrap();
        assert!((got - want).abs() < 0.1, "{rate} Hz: {got}, want {want}");
    }

    #[test]
    fn a_full_scale_sine_reads_minus_3() {
        for rate in RATES {
            assert_lufs(&sine(997.0, -3.0103, rate, 3.0), rate, -3.0);
            assert_lufs(&sine(997.0, -23.0103, rate, 3.0), rate, -23.0);
        }
    }

    #[test]
    fn filters_match_the_standard_at_48_khz() {
        // ITU-R BS.1770-4, tables 1 and 2.
        let published = [
            Biquad::from_coeffs(
                [1.53512485958697, -2.69169618940638, 1.19839281085285],
                [1.0, -1.69065929318241, 0.73248077421585],
            ),
            Biquad::from_coeffs([1.0, -2.0, 1.0], [1.0, -1.99004745483398, 0.99007225036621]),
        ];
        for (ours, theirs) in k_weighting(48_000).iter().zip(&published) {
            for hz in [20.0, 50.0, 100.0, 500.0, 1000.0, 2000.0, 5000.0, 20_000.0] {
                let (a, b) = (
                    ours.gain_db_at(48_000.0, hz),
                    theirs.gain_db_at(48_000.0, hz),
                );
                assert!((a - b).abs() < 0.001, "{hz} Hz: {a} and {b}");
            }
        }
    }

    #[test]
    fn pauses_do_not_count() {
        let tone = |db, secs| sine(997.0, db, 48_000, secs);
        // Exact silence falls to the absolute gate, quiet sound to the relative one. The blocks
        // that straddle an edge stay in, which costs a little.
        for pause in [silence(48_000, 20.0), tone(-50.0, 20.0)] {
            let x = [tone(-23.0, 20.0), pause].concat();
            assert_lufs(&x, 48_000, -23.0);
        }
        // 9 dB down is above the relative gate and counts.
        let x = [tone(-23.0, 20.0), tone(-32.0, 20.0)].concat();
        assert_lufs(&x, 48_000, -25.5);
    }

    #[test]
    fn nothing_to_measure() {
        assert_eq!(integrated_lufs(&[], 48_000), None);
        assert_eq!(integrated_lufs(&silence(48_000, 3.0), 48_000), None);
        assert_eq!(
            integrated_lufs(&sine(997.0, -75.0, 48_000, 3.0), 48_000),
            None
        );
        assert_eq!(
            integrated_lufs(&sine(997.0, -20.0, 48_000, 0.39), 48_000),
            None
        );
        assert_eq!(integrated_lufs(&[f32::NAN; 48_000], 48_000), None);
    }

    #[test]
    fn the_meter_follows_the_last_400_ms() {
        let mut meter = LoudnessMeter::new(48_000);
        assert!(meter.momentary_lufs() < -100.0);
        let x = [
            sine(997.0, -20.0, 48_000, 1.0),
            sine(997.0, -40.0, 48_000, 0.4),
        ]
        .concat();
        for block in x[..48_000].chunks(777) {
            meter.push(block);
        }
        assert!((meter.momentary_lufs() + 20.0).abs() < 0.1);
        meter.push(&x[48_000..52_800]);
        // Three quarters of the power are left.
        assert!((meter.momentary_lufs() + 21.2).abs() < 0.1);
        assert!((meter.newest_lufs() + 40.0).abs() < 0.5);
        meter.push(&x[52_800..]);
        assert!((meter.momentary_lufs() + 40.0).abs() < 0.5);
    }

    #[test]
    fn block_size_does_not_matter() {
        let x = white_noise(-20.0, 44_100, 1.0, 1);
        let read = |size| {
            let mut meter = LoudnessMeter::new(44_100);
            x.chunks(size).for_each(|b| meter.push(b));
            meter.momentary_lufs()
        };
        assert_eq!(read(1), read(44_100));
        assert_eq!(read(480), read(1000));
    }
}
