//! Deterministic test signals with known levels. The same arguments always give the same samples.
//!
//! Levels are RMS dB relative to 1.0, so a sine at -3.01 dB peaks at full scale.

use std::f64::consts::{SQRT_2, TAU};

const BURST_SECS: f64 = 0.300;
const PAUSE_SECS: f64 = 0.150;
const SPEECH_LOW_HZ: f64 = 100.0;
const SPEECH_HIGH_HZ: f64 = 8_000.0;
const PITCH_HZ: f64 = 120.0;
const HARMONICS: u32 = 20;

/// A sine starting at phase 0. The level is that of whole cycles.
pub fn sine(freq: f32, rms_db: f32, rate: u32, secs: f32) -> Vec<f32> {
    let amp = amplitude(rms_db) * SQRT_2;
    let step = TAU * f64::from(freq) / f64::from(rate);
    (0..frames(rate, f64::from(secs)))
        .map(|i| (amp * (step * i as f64).sin()) as f32)
        .collect()
}

/// Uniform white noise, scaled so the whole clip has exactly the requested level.
pub fn white_noise(rms_db: f32, rate: u32, secs: f32, seed: u64) -> Vec<f32> {
    let mut x = raw_noise(frames(rate, f64::from(secs)), seed);
    let gain = gain_to(rms_db, x.iter().copied());
    x.iter_mut().for_each(|s| *s *= gain);
    to_f32(&x)
}

pub fn silence(rate: u32, secs: f32) -> Vec<f32> {
    vec![0.0; frames(rate, f64::from(secs))]
}

/// Sums signals. The result is as long as the longest one.
pub fn mix(signals: &[&[f32]]) -> Vec<f32> {
    let len = signals.iter().map(|s| s.len()).max().unwrap_or(0);
    let mut out = vec![0.0; len];
    for signal in signals {
        for (o, s) in out.iter_mut().zip(*signal) {
            *o += s;
        }
    }
    out
}

/// Noise limited to 100 Hz to 8 kHz, 300 ms on and 150 ms of exact zeros, starting with a burst.
/// `rms_db` is the level over the bursts only.
pub fn speech_like(rms_db: f32, rate: u32, secs: f32, seed: u64) -> Vec<f32> {
    let mut x = raw_noise(frames(rate, f64::from(secs)), seed);
    band_limit(&mut x, f64::from(rate));

    into_bursts(&mut x, rms_db, rate);
    to_f32(&x)
}

/// Vowel-like: a tone at 120 Hz with harmonics that grow weaker, in the same bursts as
/// `speech_like`. Noise removal takes `speech_like` for noise, but not this.
pub fn voice_like(rms_db: f32, rate: u32, secs: f32) -> Vec<f32> {
    let step = TAU * PITCH_HZ / f64::from(rate);
    let harmonics = (1..=HARMONICS).filter(|n| PITCH_HZ * f64::from(*n) < 0.45 * f64::from(rate));
    let mut x: Vec<f64> = (0..frames(rate, f64::from(secs)))
        .map(|i| {
            let tones = harmonics.clone().map(f64::from);
            tones.map(|n| (step * n * i as f64).sin() / n).sum()
        })
        .collect();
    into_bursts(&mut x, rms_db, rate);
    to_f32(&x)
}

/// Whether sample `i` of `speech_like` and `voice_like` lies in a burst.
pub fn is_voiced(i: usize, rate: u32) -> bool {
    let burst = frames(rate, BURST_SECS);
    i % (burst + frames(rate, PAUSE_SECS)) < burst
}

/// Silences the pauses and brings the bursts to `rms_db`.
fn into_bursts(x: &mut [f64], rms_db: f32, rate: u32) {
    let bursts = x.iter().enumerate().filter(|(i, _)| is_voiced(*i, rate));
    let gain = gain_to(rms_db, bursts.map(|(_, s)| *s));
    for (i, s) in x.iter_mut().enumerate() {
        *s = if is_voiced(i, rate) { *s * gain } else { 0.0 };
    }
}

fn frames(rate: u32, secs: f64) -> usize {
    (f64::from(rate) * secs).round() as usize
}

fn amplitude(db: f32) -> f64 {
    10f64.powf(f64::from(db) / 20.0)
}

fn to_f32(x: &[f64]) -> Vec<f32> {
    x.iter().map(|s| *s as f32).collect()
}

/// Gain that brings `x` to `rms_db`; 0 when there is nothing to scale.
fn gain_to(rms_db: f32, x: impl Iterator<Item = f64>) -> f64 {
    let (sum, n) = x.fold((0.0, 0u64), |(sum, n), s| (sum + s * s, n + 1));
    if sum > 0.0 {
        amplitude(rms_db) / (sum / n as f64).sqrt()
    } else {
        0.0
    }
}

/// Uniform noise in -1..1 from xorshift64*.
fn raw_noise(len: usize, seed: u64) -> Vec<f64> {
    // Spread the seed's bits so that nearby seeds differ from the first sample; the state must
    // not be 0.
    let mut state = seed
        .wrapping_add(1)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .max(1);
    (0..len)
        .map(|_| {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            let bits = state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11;
            bits as f64 / (1u64 << 52) as f64 - 1.0
        })
        .collect()
}

/// 4th-order Butterworth high-pass and low-pass. At low rates, where the upper limit nears
/// Nyquist, the rate itself is the limit and the low-pass is skipped.
fn band_limit(x: &mut [f64], rate: f64) {
    const BUTTERWORTH_Q: [f64; 2] = [0.541_196_1, 1.306_563];
    for q in BUTTERWORTH_Q {
        second_order(x, rate, SPEECH_LOW_HZ, q, true);
        if SPEECH_HIGH_HZ < 0.45 * rate {
            second_order(x, rate, SPEECH_HIGH_HZ, q, false);
        }
    }
}

/// One RBJ high-pass or low-pass, kept private so test signals do not depend on the filters they
/// are used to test.
fn second_order(x: &mut [f64], rate: f64, hz: f64, q: f64, high_pass: bool) {
    let (sin, cos) = (TAU * hz / rate).sin_cos();
    let alpha = sin / (2.0 * q);
    let a0 = 1.0 + alpha;
    let (a1, a2) = (-2.0 * cos / a0, (1.0 - alpha) / a0);
    let b1 = if high_pass { -(1.0 + cos) } else { 1.0 - cos } / a0;
    let b0 = b1.abs() / 2.0;
    let (mut z1, mut z2) = (0.0, 0.0);
    for s in x {
        let y = b0 * *s + z1;
        z1 = b1 * *s - a1 * y + z2;
        z2 = b0 * *s - a2 * y;
        *s = y;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATES: [u32; 5] = [8_000, 16_000, 44_100, 48_000, 96_000];

    fn rms_db(x: &[f32]) -> f32 {
        let power = x.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / x.len() as f64;
        (10.0 * power.log10()) as f32
    }

    fn assert_level(x: &[f32], expected: f32) {
        let got = rms_db(x);
        assert!((got - expected).abs() < 0.1, "got {got}, want {expected}");
    }

    /// Level of one frequency, by correlating with a sine and cosine.
    fn tone_db(x: &[f32], rate: u32, hz: f64) -> f64 {
        let (mut re, mut im) = (0.0, 0.0);
        for (i, s) in x.iter().enumerate() {
            let (sin, cos) = (TAU * hz * i as f64 / f64::from(rate)).sin_cos();
            re += f64::from(*s) * cos;
            im += f64::from(*s) * sin;
        }
        10.0 * (2.0 * (re * re + im * im) / (x.len() as f64).powi(2)).log10()
    }

    #[test]
    fn sine_has_the_requested_level_and_frequency() {
        for rate in RATES {
            let x = sine(1000.0, -20.0, rate, 1.0);
            assert_eq!(x.len(), rate as usize);
            assert_level(&x, -20.0);
            assert!((tone_db(&x, rate, 1000.0) + 20.0).abs() < 0.1);
        }
    }

    #[test]
    fn full_scale_sine_is_minus_3_db_and_peaks_at_one() {
        let x = sine(1000.0, -3.0103, 48_000, 1.0);
        let peak = x.iter().fold(0f32, |m, s| m.max(s.abs()));
        assert!((peak - 1.0).abs() < 1e-4, "{peak}");
    }

    #[test]
    fn white_noise_has_the_requested_level() {
        for rate in RATES {
            for db in [-10.0, -60.0] {
                assert_level(&white_noise(db, rate, 1.0, 7), db);
            }
        }
        assert_level(&white_noise(-20.0, 48_000, 0.01, 7), -20.0);
    }

    #[test]
    fn white_noise_is_uncorrelated_and_centred() {
        let x = white_noise(-20.0, 48_000, 2.0, 3);
        let power: f64 = x.iter().map(|s| f64::from(*s).powi(2)).sum();
        let mean = x.iter().map(|s| f64::from(*s)).sum::<f64>() / x.len() as f64;
        assert!(mean.abs() < 0.002, "{mean}");
        for lag in [1, 2, 5, 100] {
            let c: f64 = x
                .iter()
                .zip(&x[lag..])
                .map(|(a, b)| f64::from(*a) * f64::from(*b))
                .sum();
            assert!((c / power).abs() < 0.02, "lag {lag}: {}", c / power);
        }
    }

    #[test]
    fn speech_like_level_is_measured_over_the_bursts() {
        for rate in RATES {
            let x = speech_like(-20.0, rate, 3.0, 11);
            assert_eq!(x.len(), 3 * rate as usize);
            let (burst, period) = (frames(rate, 0.3), frames(rate, 0.3) + frames(rate, 0.15));
            let mut loud = Vec::new();
            for block in x.chunks(period) {
                let (on, off) = block.split_at(burst.min(block.len()));
                loud.extend_from_slice(on);
                assert!(off.iter().all(|s| *s == 0.0));
            }
            assert_level(&loud, -20.0);
        }
    }

    #[test]
    fn voice_like_has_harmonics_and_the_same_bursts() {
        for rate in RATES {
            let x = voice_like(-20.0, rate, 3.6);
            let part = |voiced| -> Vec<f32> {
                let kept = (0..x.len()).filter(|i| is_voiced(*i, rate) == voiced);
                kept.map(|i| x[i]).collect()
            };
            assert_level(&part(true), -20.0);
            assert!(part(false).iter().all(|s| *s == 0.0));
            let burst = &x[..frames(rate, 0.3)];
            let step = tone_db(burst, rate, 120.0) - tone_db(burst, rate, 240.0);
            assert!((step - 6.02).abs() < 0.1, "{step}");
            assert!(tone_db(burst, rate, 180.0) < -60.0);
        }
    }

    #[test]
    fn speech_band_is_100_hz_to_8_khz() {
        let gain_db = |hz: f32, rate: u32| {
            let mut x: Vec<f64> = sine(hz, -20.0, rate, 1.0)
                .into_iter()
                .map(f64::from)
                .collect();
            band_limit(&mut x, f64::from(rate));
            // Skip the filters' start-up.
            rms_db(&to_f32(&x[x.len() / 2..])) + 20.0
        };
        for rate in [44_100, 48_000, 96_000] {
            assert!(gain_db(1000.0, rate).abs() < 0.1);
            assert!((gain_db(100.0, rate) + 3.0).abs() < 0.1);
            assert!((gain_db(8000.0, rate) + 3.0).abs() < 0.1);
            assert!(gain_db(50.0, rate) < -23.0);
            assert!(gain_db(16_000.0, rate) < -23.0);
        }
        assert!(gain_db(3000.0, 8_000).abs() < 0.1);
    }

    #[test]
    fn one_seed_repeats_exactly_and_seeds_differ() {
        for make in [white_noise, speech_like] {
            let a = make(-20.0, 48_000, 0.5, 42);
            assert_eq!(a, make(-20.0, 48_000, 0.5, 42));
            for other in [0, 41, 43, u64::MAX] {
                assert_ne!(a, make(-20.0, 48_000, 0.5, other));
            }
        }
        assert_eq!(
            sine(440.0, -20.0, 48_000, 0.5),
            sine(440.0, -20.0, 48_000, 0.5)
        );
    }

    #[test]
    fn mix_adds_and_keeps_the_longest_length() {
        assert_eq!(mix(&[&[1.0, 2.0, 3.0], &[0.5]]), [1.5, 2.0, 3.0]);
        assert!(mix(&[]).is_empty());
        let noisy = mix(&[
            &sine(1000.0, -20.0, 48_000, 1.0),
            &white_noise(-20.0, 48_000, 1.0, 1),
        ]);
        assert_level(&noisy, -20.0 + 3.0103);
    }

    #[test]
    fn silence_and_empty_clips_are_safe() {
        assert_eq!(silence(8_000, 0.5), vec![0.0; 4_000]);
        assert!(white_noise(-20.0, 48_000, 0.0, 1).is_empty());
        assert!(speech_like(-20.0, 48_000, 0.0, 1).is_empty());
    }
}
