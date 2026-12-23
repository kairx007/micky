//! Mains hum, and the range of the voice that reached the recording.

use crate::dsp::power_to_db;
use crate::dsp::spectrum::{PowerSpectrum, next_power_of_two, power_spectrum};
use crate::types::{HumReport, Spectrum};

const MAINS_HZ: [f32; 2] = [50.0, 60.0];
const HARMONICS: usize = 6;
/// Bins to either side that belong to a harmonic.
const HALF_WIDTH: usize = 3;
/// Where the surrounding noise is measured, to either side of a harmonic.
const AROUND_HZ: (f32, f32) = (6.0, 15.0);
const PROMINENT_DB: f32 = 10.0;
/// A fundamental this prominent is hum even without harmonics.
const ALONE_DB: f32 = 15.0;

/// Looks for 50 and 60 Hz hum in unfiltered silence.
pub fn detect_hum(silence: &[f32], rate: u32) -> HumReport {
    // Bins of at most 1.5 Hz, to tell a harmonic from its surroundings.
    let ps = power_spectrum(silence, rate, next_power_of_two(rate, 0.68));
    let [fifty, sixty] = MAINS_HZ.map(|hz| Mains::measure(&ps, hz));
    let hum = if sixty.prominence > fifty.prominence {
        sixty
    } else {
        fifty
    };
    HumReport {
        base_hz: hum.base_hz,
        level_db: power_to_db(hum.power),
        present: hum.counted >= 2 || hum.fundamental_db > ALONE_DB,
    }
}

/// What was found at one mains frequency. Only prominent harmonics count.
struct Mains {
    base_hz: f32,
    counted: usize,
    prominence: f32,
    fundamental_db: f32,
    power: f64,
}

impl Mains {
    fn measure(ps: &PowerSpectrum, base_hz: f32) -> Self {
        let mut mains = Mains {
            base_hz,
            counted: 0,
            prominence: 0.0,
            fundamental_db: 0.0,
            power: 0.0,
        };
        for n in 1..=HARMONICS {
            let (power, prominence) = harmonic(ps, base_hz * n as f32);
            if n == 1 {
                mains.fundamental_db = prominence;
            }
            if prominence > PROMINENT_DB {
                mains.counted += 1;
                mains.prominence += prominence;
                mains.power += power;
            }
        }
        mains
    }
}

/// Power at `hz`, and how far in dB it stands out from the noise around it.
fn harmonic(ps: &PowerSpectrum, hz: f32) -> (f64, f32) {
    let bin = |hz: f32| (hz / ps.bin_hz).round() as usize;
    let bins = |from: usize, to: usize| {
        let end = (to + 1).min(ps.power.len());
        &ps.power[from.min(end)..end]
    };
    let center = bin(hz);
    let peak = bins(center.saturating_sub(HALF_WIDTH), center + HALF_WIDTH);
    let power: f64 = peak.iter().sum();
    let (near, far) = AROUND_HZ;
    let mut around = [
        bins(bin(hz - far), bin(hz - near)),
        bins(bin(hz + near), bin(hz + far)),
    ]
    .concat();
    if power <= 0.0 || around.is_empty() {
        return (power, 0.0);
    }
    // The median, because the other mains frequency or a tone may be close by.
    around.sort_by(f64::total_cmp);
    let noise = around[around.len() / 2] * peak.len() as f64;
    (power, power_to_db(power / noise.max(f64::MIN_POSITIVE)))
}

/// A band carries voice when it is this far above the noise in it...
const ABOVE_NOISE_DB: f32 = 6.0;
/// ...and within this of the loudest band.
const BELOW_LOUDEST_DB: f32 = 50.0;

/// Centres of the lowest and highest band carrying voice. This is what reached the recording, not
/// the capsule's response in a lab: show it as "voice range heard".
pub fn frequency_range(speech: &Spectrum, noise: &Spectrum) -> (Option<f32>, Option<f32>) {
    let loudest = speech.levels_db.iter().copied().fold(f32::MIN, f32::max);
    let levels = speech.levels_db.iter().zip(&noise.levels_db);
    let mut heard = speech
        .centers_hz
        .iter()
        .zip(levels)
        .filter(|(_, (s, n))| **s >= *n + ABOVE_NOISE_DB && **s >= loudest - BELOW_LOUDEST_DB)
        .map(|(hz, _)| *hz);
    let low = heard.next();
    (low, heard.next_back().or(low))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::biquad::Biquad;
    use crate::dsp::spectrum::{band_nfft, third_octave_bands};
    use crate::synth::{mix, sine, speech_like, white_noise};

    const RATES: [u32; 5] = [8_000, 16_000, 44_100, 48_000, 96_000];

    /// Hum of -60 dBFS in all, spread over some harmonics, under noise.
    fn hum(base: f32, harmonics: &[u8], noise_db: f32, rate: u32) -> Vec<f32> {
        let each = -60.0 - 10.0 * (harmonics.len() as f32).log10();
        let tones: Vec<Vec<f32>> = harmonics
            .iter()
            .map(|n| sine(base * f32::from(*n), each, rate, 4.0))
            .collect();
        let noise = white_noise(noise_db, rate, 4.0, 9);
        let mut parts: Vec<&[f32]> = tones.iter().map(Vec::as_slice).collect();
        parts.push(&noise);
        mix(&parts)
    }

    #[test]
    fn hum_is_found_at_the_right_frequency() {
        for rate in RATES {
            for base in MAINS_HZ {
                for harmonics in [&[1, 2, 3, 4][..], &[1], &[2, 4], &[1, 3, 5], &[2, 6]] {
                    let report = detect_hum(&hum(base, harmonics, -70.0, rate), rate);
                    let what = format!("{rate}, {base}, {harmonics:?}: {report:?}");
                    assert!(report.present, "{what}");
                    assert_eq!(report.base_hz, base, "{what}");
                    assert!((report.level_db + 60.0).abs() < 1.0, "{what}");
                }
            }
        }
    }

    #[test]
    fn hum_off_by_mains_drift_is_still_found() {
        for drift in [0.996, 1.004] {
            let report = detect_hum(&hum(50.0 * drift, &[1, 2, 3], -70.0, 48_000), 48_000);
            assert!(report.present && report.base_hz == 50.0, "{report:?}");
            assert!((report.level_db + 60.0).abs() < 1.0, "{report:?}");
        }
    }

    #[test]
    fn noise_and_other_tones_are_not_hum() {
        for rate in RATES {
            for seed in 0..5 {
                let report = detect_hum(&white_noise(-50.0, rate, 4.0, seed), rate);
                assert!(!report.present, "{rate}, seed {seed}: {report:?}");
            }
            let tone = mix(&[
                &sine(440.0, -40.0, rate, 4.0),
                &white_noise(-70.0, rate, 4.0, 1),
            ]);
            assert!(!detect_hum(&tone, rate).present);
        }
    }

    #[test]
    fn a_lone_300_hz_tone_decides_nothing() {
        // The 6th harmonic of 50 Hz and the 5th of 60 Hz.
        let report = detect_hum(&hum(300.0, &[1], -70.0, 48_000), 48_000);
        assert!(!report.present, "{report:?}");
    }

    /// Speech in a quiet room, with everything above `cutoff` steeply removed.
    fn range(rate: u32, cutoff: Option<f32>) -> (Option<f32>, Option<f32>) {
        let mut speech = speech_like(-20.0, rate, 6.0, 1);
        if let Some(hz) = cutoff {
            for _ in 0..8 {
                Biquad::low_pass(rate as f32, hz, 0.707).process(&mut speech);
            }
        }
        let talk = mix(&[&speech, &white_noise(-70.0, rate, 6.0, 2)]);
        let bands = |x: &[f32]| third_octave_bands(&power_spectrum(x, rate, band_nfft(rate)), rate);
        frequency_range(&bands(&talk), &bands(&white_noise(-70.0, rate, 4.0, 3)))
    }

    #[test]
    fn voice_range_ends_where_the_mic_does() {
        for rate in [16_000, 44_100, 48_000] {
            let high = range(rate, Some(4000.0)).1.unwrap();
            assert!((3150.0..=5000.0).contains(&high), "{rate}: {high}");
        }
        assert!(range(48_000, None).1.unwrap() >= 8000.0);
        // Limited by the rate itself.
        assert_eq!(range(8_000, None).1, Some(3150.0));
    }

    #[test]
    fn range_rules() {
        let s = |levels: [f32; 4]| Spectrum {
            centers_hz: vec![100.0, 1000.0, 4000.0, 8000.0],
            levels_db: levels.into(),
        };
        let quiet = s([-90.0; 4]);
        let speech = s([-84.0, -30.0, -80.0, -80.1]);
        assert_eq!(
            frequency_range(&speech, &quiet),
            (Some(1000.0), Some(4000.0))
        );
        let one = s([-90.0, -30.0, -90.0, -90.0]);
        assert_eq!(frequency_range(&one, &quiet), (Some(1000.0), Some(1000.0)));
        assert_eq!(frequency_range(&quiet, &quiet), (None, None));
        let noisy = s([-35.9, -36.0, -36.0, -20.0]);
        let speech = s([-30.0; 4]);
        assert_eq!(
            frequency_range(&speech, &noisy),
            (Some(1000.0), Some(4000.0))
        );
    }

    #[test]
    fn odd_inputs_are_safe() {
        for x in [
            vec![],
            vec![0.0; 48_000],
            vec![0.1; 10],
            vec![f32::NAN; 100],
        ] {
            let report = detect_hum(&x, 48_000);
            assert!(!report.present && report.level_db.is_finite(), "{report:?}");
        }
        let none = Spectrum {
            centers_hz: vec![],
            levels_db: vec![],
        };
        assert_eq!(frequency_range(&none, &none), (None, None));
    }
}
