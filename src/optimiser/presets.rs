//! How strongly to clean up, and how to fit that to one mic.

use crate::dsp::{db_to_power, power_to_db};
use crate::types::{MicMetrics, MicTuning, Preset, Spectrum};

#[derive(Clone, Debug, PartialEq)]
pub struct PresetParams {
    pub denoise_mix: f32,
    pub low_mid_db: f32,
    pub presence_db: f32,
    pub air_db: f32,
    pub threshold_db: f32,
    pub ratio: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    pub target_lufs: f32,
    pub max_boost_db: f32,
    pub max_cut_db: f32,
    pub ceiling_db: f32,
}

pub fn params(preset: Preset) -> PresetParams {
    match preset {
        Preset::Natural => PresetParams {
            denoise_mix: 0.60,
            low_mid_db: 0.0,
            presence_db: 1.0,
            air_db: 0.0,
            threshold_db: -20.0,
            ratio: 2.0,
            attack_ms: 15.0,
            release_ms: 200.0,
            target_lufs: -18.0,
            max_boost_db: 6.0,
            max_cut_db: 6.0,
            ceiling_db: -1.0,
        },
        Preset::ClearVoice => PresetParams {
            denoise_mix: 0.85,
            low_mid_db: -1.5,
            presence_db: 2.5,
            air_db: 1.5,
            threshold_db: -24.0,
            ratio: 3.0,
            attack_ms: 8.0,
            release_ms: 150.0,
            target_lufs: -16.0,
            max_boost_db: 9.0,
            max_cut_db: 9.0,
            ceiling_db: -1.0,
        },
        Preset::NoisyRoom => PresetParams {
            denoise_mix: 1.0,
            low_mid_db: -2.5,
            presence_db: 3.0,
            air_db: 0.0,
            threshold_db: -26.0,
            ratio: 4.0,
            attack_ms: 5.0,
            release_ms: 120.0,
            target_lufs: -16.0,
            // Compression this strong takes 11 dB off speech, which has to come back.
            max_boost_db: 12.0,
            max_cut_db: 12.0,
            ceiling_db: -1.0,
        },
    }
}

/// Where the presets expect speech to be.
const SPEECH_DB: f32 = -20.0;
const RUMBLE_DB: f32 = 10.0;
/// Typical speech over a long time: how far 200 to 400 Hz lies above 500 to 1250 Hz, and 2 to
/// 5 kHz above 250 to 630 Hz.
const LOW_MID_ABOVE_DB: f32 = 3.5;
const PRESENCE_ABOVE_DB: f32 = -14.0;
/// Voices differ too, so only part of a difference is put down to the mic.
const TONE_SHARE: f32 = 0.5;

/// Fits the settings to a mic, measured on original audio.
pub fn tune(m: &MicMetrics) -> MicTuning {
    let mut tuning = MicTuning {
        hum_base_hz: m.hum.present.then_some(m.hum.base_hz),
        ..MicTuning::default()
    };
    let rumble = band_power_db(&m.noise_spectrum, 0.0, 99.0);
    if rumble > band_power_db(&m.noise_spectrum, 200.0, 2_000.0) + RUMBLE_DB {
        tuning.low_cut_hz = 100.0;
    }
    let Some(speech_db) = m.speech_db else {
        return tuning;
    };
    tuning.gain_db = (SPEECH_DB - speech_db).clamp(-12.0, 24.0);
    let missing = |typical: f32, low: (f32, f32), high: (f32, f32)| {
        let mean = |(from, to)| mean_level_db(&m.speech_spectrum, from, to);
        // A mic with a very low rate has no bands up there.
        let found = mean(low).zip(mean(high)).map(|(a, b)| a - b);
        found.map_or(0.0, |found| TONE_SHARE * (typical - found))
    };
    tuning.low_mid_db =
        missing(LOW_MID_ABOVE_DB, (200.0, 400.0), (500.0, 1_250.0)).clamp(-4.0, 2.0);
    tuning.presence_db =
        missing(PRESENCE_ABOVE_DB, (2_000.0, 5_000.0), (250.0, 630.0)).clamp(-3.0, 4.0);
    if m.high_hz.is_some_and(|hz| hz < 9_000.0) {
        // No voice up there: cancel the air of Clear Voice, which would only lift hiss.
        tuning.air_db = -1.5;
    }
    tuning
}

/// Levels of the bands with centres in `from..=to`.
fn levels(s: &Spectrum, from: f32, to: f32) -> impl Iterator<Item = f32> {
    let bands = s.centers_hz.iter().zip(&s.levels_db);
    let inside = bands.filter(move |(hz, _)| (from..=to).contains(*hz));
    inside.map(|(_, db)| *db)
}

fn band_power_db(s: &Spectrum, from: f32, to: f32) -> f32 {
    power_to_db(levels(s, from, to).map(db_to_power).sum())
}

fn mean_level_db(s: &Spectrum, from: f32, to: f32) -> Option<f32> {
    let (sum, n) = levels(s, from, to).fold((0.0, 0), |(sum, n), db| (sum + db, n + 1));
    (n > 0).then(|| sum / n as f32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::analyse_mic;
    use crate::dsp::DB_FLOOR;
    use crate::dsp::spectrum::centers;
    use crate::synth::{mix, sine, speech_like, white_noise};
    use crate::types::HumReport;

    fn spectrum(rate: u32, level: impl Fn(f32) -> f32) -> Spectrum {
        let centers_hz = centers(rate);
        Spectrum {
            levels_db: centers_hz.iter().map(|hz| level(*hz)).collect(),
            centers_hz,
        }
    }

    /// The bands the tuning looks at, as it expects them from a neutral mic.
    fn typical(hz: f32) -> f32 {
        match hz {
            // The two groups of low bands overlap at 250 to 400 Hz, and 500 and 630 Hz.
            200.0..=400.0 => -30.0,
            500.0..=1_250.0 => -33.5,
            // The mean of 250 to 630 Hz is -31.4.
            2_000.0..=5_000.0 => -45.4,
            _ => -40.0,
        }
    }

    fn mic() -> MicMetrics {
        MicMetrics {
            noise_db: -60.0,
            speech_db: Some(-20.0),
            snr_db: Some(40.0),
            peak_db: -6.0,
            clip_events: 0,
            clip_pct: 0.0,
            hum: HumReport {
                base_hz: 60.0,
                level_db: -120.0,
                present: false,
            },
            low_hz: Some(100.0),
            high_hz: Some(16_000.0),
            speech_spectrum: spectrum(48_000, typical),
            noise_spectrum: spectrum(48_000, |_| -70.0),
            all_zero: false,
            dropped_frames: 0,
            zero_pct: 0.0,
        }
    }

    #[test]
    fn a_good_mic_is_left_alone() {
        let t = tune(&mic());
        assert!(
            t.low_mid_db.abs() < 0.01 && t.presence_db.abs() < 0.01,
            "{t:?}"
        );
        let rest = MicTuning {
            low_mid_db: 0.0,
            presence_db: 0.0,
            ..t
        };
        assert_eq!(rest, MicTuning::default());
    }

    #[test]
    fn gain_brings_speech_to_the_working_level() {
        for (speech, gain) in [(-35.0, 15.0), (-12.0, -8.0), (-60.0, 24.0), (-3.0, -12.0)] {
            let m = MicMetrics {
                speech_db: Some(speech),
                ..mic()
            };
            assert_eq!(tune(&m).gain_db, gain);
        }
    }

    #[test]
    fn hum_and_rumble_switch_their_filters() {
        let mut m = mic();
        m.hum.present = true;
        assert_eq!(tune(&m).hum_base_hz, Some(60.0));
        assert_eq!(tune(&m).low_cut_hz, 80.0);
        // Three low bands against eleven: 5.6 dB less in total at the same band level.
        let rumble =
            |db: f32| spectrum(48_000, move |hz| if hz < 99.0 { -70.0 + db } else { -70.0 });
        m.noise_spectrum = rumble(15.0);
        assert_eq!(tune(&m).low_cut_hz, 80.0);
        m.noise_spectrum = rumble(16.5);
        assert_eq!(tune(&m).low_cut_hz, 100.0);
    }

    #[test]
    fn half_of_a_tone_difference_is_corrected() {
        let tilted = |low: f32, high: f32| {
            let mut m = mic();
            m.speech_spectrum = spectrum(48_000, |hz| {
                typical(hz)
                    + if hz <= 400.0 { low } else { 0.0 }
                    + if hz >= 2_000.0 { high } else { 0.0 }
            });
            tune(&m)
        };
        let dull = tilted(0.0, -6.0);
        assert!((dull.presence_db - 3.0).abs() < 0.01 && dull.low_mid_db.abs() < 0.01);
        assert!((tilted(0.0, 4.0).presence_db + 2.0).abs() < 0.01);
        assert!((tilted(4.0, 0.0).low_mid_db + 2.0).abs() < 0.01);
        // Far off, the limits hold.
        assert_eq!(
            (
                tilted(0.0, -30.0).presence_db,
                tilted(0.0, 30.0).presence_db
            ),
            (4.0, -3.0)
        );
        assert_eq!(
            (tilted(-30.0, 0.0).low_mid_db, tilted(30.0, 0.0).low_mid_db),
            (2.0, -4.0)
        );
    }

    #[test]
    fn a_narrow_band_mic_gets_no_air() {
        let mut m = mic();
        m.speech_spectrum = spectrum(8_000, typical);
        m.noise_spectrum = spectrum(8_000, |_| -70.0);
        m.high_hz = Some(3_150.0);
        let t = tune(&m);
        assert_eq!(t.air_db, -1.5);
        assert!(t.presence_db.abs() < 0.01, "{t:?}");
        // So low a rate that whole groups are missing.
        m.speech_spectrum = spectrum(1_000, typical);
        assert_eq!((tune(&m).low_mid_db, tune(&m).presence_db), (0.0, 0.0));
    }

    #[test]
    fn without_speech_only_the_noise_is_treated() {
        let m = MicMetrics {
            speech_db: None,
            snr_db: None,
            high_hz: None,
            speech_spectrum: spectrum(48_000, |_| DB_FLOOR),
            ..mic()
        };
        assert_eq!(tune(&m), MicTuning::default());
    }

    #[test]
    fn measured_mics_stay_within_limits() {
        for rate in [8_000, 16_000, 48_000] {
            for level in [-60.0, -20.0, -3.0] {
                let room = |secs, seed| {
                    mix(&[
                        &white_noise(-65.0, rate, secs, seed),
                        &sine(50.0, -50.0, rate, secs),
                    ])
                };
                let speech = mix(&[&room(5.0, 2), &speech_like(level, rate, 5.0, 3)]);
                let t = tune(&analyse_mic(&room(5.0, 1), &speech, rate, 0));
                assert_eq!(t.hum_base_hz, Some(50.0));
                assert!((-12.0..=24.0).contains(&t.gain_db));
                assert!((-4.0..=2.0).contains(&t.low_mid_db));
                assert!((-3.0..=4.0).contains(&t.presence_db));
                assert!(t.air_db == 0.0 || t.air_db == -1.5);
                assert!(t.low_cut_hz == 80.0 || t.low_cut_hz == 100.0);
            }
        }
    }
}
