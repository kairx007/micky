//! Measuring a mic. Everything here works on original audio only, never on optimised audio, or
//! clean-up could hide a bad mic.

pub mod hum;
pub mod levels;
pub mod noise;
pub mod score;

use std::f32::consts::FRAC_1_SQRT_2;

use crate::dsp::biquad::Biquad;
use crate::dsp::spectrum::{band_nfft, centers, power_spectrum, third_octave_bands};
use crate::dsp::{DB_FLOOR, amp_to_db, finite};
use crate::types::{HumReport, MicMetrics, Spectrum};

/// Cut from both ends of the silence, for key clicks and settling, when enough is left.
const EDGE_SECS: f32 = 0.5;
const MIN_SILENCE_SECS: f32 = 2.0;

/// Measures one mic. `silence` and `speech` are the raw slices from the guided test.
pub fn analyse_mic(silence: &[f32], speech: &[f32], rate: u32, dropped_frames: u64) -> MicMetrics {
    if silence.iter().chain(speech).all(|s| *s == 0.0) {
        return all_zero_metrics(rate, dropped_frames);
    }
    let peak = silence
        .iter()
        .chain(speech)
        .fold(0.0, |peak, s| finite(*s).abs().max(peak));
    let clips = [silence, speech].map(levels::detect_clipping);
    let clipped: u64 = clips.iter().map(|c| c.clipped_samples).sum();
    let samples = silence.len() + speech.len();

    let silence = trim_edges(silence, rate);
    let noise_db = noise::noise_floor_db(&without_rumble(silence, rate), rate);
    let speech_db = noise::speech_level_db(&without_rumble(speech, rate), rate, noise_db);
    let bands = |x| third_octave_bands(&power_spectrum(x, rate, band_nfft(rate)), rate);
    let (speech_spectrum, noise_spectrum) = (bands(speech), bands(silence));
    // Without speech, whatever stands out from the noise is not a voice.
    let (low_hz, high_hz) = match speech_db {
        Some(_) => hum::frequency_range(&speech_spectrum, &noise_spectrum),
        None => (None, None),
    };
    MicMetrics {
        noise_db,
        speech_db,
        snr_db: speech_db.map(|s| noise::snr_db(s, noise_db)),
        peak_db: amp_to_db(peak as f32),
        clip_events: clips.iter().map(|c| c.events).sum(),
        clip_pct: (clipped as f64 / samples as f64 * 100.0) as f32,
        hum: hum::detect_hum(silence, rate),
        low_hz,
        high_hz,
        speech_spectrum,
        noise_spectrum,
        all_zero: false,
        dropped_frames,
        zero_pct: zero_pct(silence),
    }
}

fn zero_pct(x: &[f32]) -> f32 {
    let zeros = x.iter().filter(|s| **s == 0.0).count();
    (zeros as f64 / x.len().max(1) as f64 * 100.0) as f32
}

fn all_zero_metrics(rate: u32, dropped_frames: u64) -> MicMetrics {
    let centers_hz = centers(rate);
    let floor = Spectrum {
        levels_db: vec![DB_FLOOR; centers_hz.len()],
        centers_hz,
    };
    MicMetrics {
        noise_db: DB_FLOOR,
        speech_db: None,
        snr_db: None,
        peak_db: DB_FLOOR,
        clip_events: 0,
        clip_pct: 0.0,
        hum: HumReport {
            base_hz: 50.0,
            level_db: DB_FLOOR,
            present: false,
        },
        low_hz: None,
        high_hz: None,
        speech_spectrum: floor.clone(),
        noise_spectrum: floor,
        all_zero: true,
        dropped_frames,
        zero_pct: 100.0,
    }
}

fn trim_edges(silence: &[f32], rate: u32) -> &[f32] {
    let samples = |secs: f32| (secs * rate as f32) as usize;
    let edge = samples(EDGE_SECS);
    if silence.len() >= 2 * edge + samples(MIN_SILENCE_SECS) {
        &silence[edge..silence.len() - edge]
    } else {
        silence
    }
}

/// A copy without anything below 80 Hz, so that desk rumble does not dominate noise and speech
/// levels.
pub fn without_rumble(x: &[f32], rate: u32) -> Vec<f32> {
    let mut y: Vec<f32> = x.iter().map(|s| finite(*s) as f32).collect();
    Biquad::high_pass(rate as f32, 80.0, FRAC_1_SQRT_2).process(&mut y);
    y
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth::{mix, sine, speech_like, white_noise};

    /// Voice at -20, room noise at -60, hum at -50 dBFS.
    fn room(rate: u32) -> [Vec<f32>; 2] {
        [(5.0, 1), (10.0, 2)].map(|(secs, seed)| {
            let noise = white_noise(-60.0, rate, secs, seed);
            let hum = [
                sine(100.0, -53.0, rate, secs),
                sine(150.0, -53.0, rate, secs),
            ];
            let voice = match seed {
                1 => vec![],
                _ => speech_like(-20.0, rate, secs, 3),
            };
            mix(&[&noise, &hum[0], &hum[1], &voice])
        })
    }

    #[test]
    fn a_whole_mic() {
        for rate in [16_000, 48_000] {
            let [mut silence, speech] = room(rate);
            // A click within the first half second.
            silence[1_000..1_005].fill(1.0);
            let m = analyse_mic(&silence, &speech, rate, 7);
            assert!(!m.all_zero);
            assert_eq!(m.dropped_frames, 7);
            // The click counts as clipping and peak, but not as noise.
            assert_eq!((m.clip_events, m.peak_db), (1, 0.0));
            assert!((m.clip_pct - 5.0 / (15.0 * rate as f32) * 100.0).abs() < 1e-6);
            // Noise includes the hum, of which the 80 Hz high-pass takes 1.49 dB at 100 Hz and
            // 0.34 dB at 150 Hz. With the noise at -60 that makes -50.4.
            assert!((m.noise_db + 50.4).abs() < 0.5, "{}", m.noise_db);
            assert!((m.speech_db.unwrap() + 20.0).abs() < 0.5);
            assert!((m.snr_db.unwrap() - 30.4).abs() < 1.5);
            assert!(m.hum.present && m.hum.base_hz == 50.0);
            assert!((m.hum.level_db + 50.0).abs() < 0.5);
            assert!(m.low_hz.unwrap() <= 200.0);
            assert!(m.high_hz.unwrap() >= 6300.0);
        }
    }

    #[test]
    fn a_noise_gate_shows_as_exact_zeros() {
        let [silence, speech] = room(48_000);
        let gate = |x: &[f32]| analyse_mic(x, &speech, 48_000, 0);
        assert_eq!(gate(&silence).zero_pct, 0.0);
        // Half the time shut, in the way the gate of a real mic flickers.
        let flicker = silence.iter().enumerate();
        let flicker: Vec<f32> = flicker
            .map(|(i, s)| if i % 500 < 250 { 0.0 } else { *s })
            .collect();
        let m = gate(&flicker);
        assert!((m.zero_pct - 50.0).abs() < 0.5 && m.has_noise_gate());

        // The quietest 16-bit mics have some zeros without any gate.
        let step = 1.0 / 32_768.0;
        let sixteen_bit = |db| {
            let x = white_noise(db, 48_000, 5.0, 1);
            x.iter()
                .map(|s| (s / step).round() * step)
                .collect::<Vec<_>>()
        };
        assert!(!gate(&sixteen_bit(-80.0)).has_noise_gate());
    }

    #[test]
    fn rumble_does_not_count_as_noise() {
        let quiet = white_noise(-60.0, 48_000, 5.0, 1);
        let rumbling = mix(&[&quiet, &sine(10.0, -40.0, 48_000, 5.0)]);
        let noise = |x: &[f32]| analyse_mic(x, &[], 48_000, 0).noise_db;
        assert!((noise(&rumbling) - noise(&quiet)).abs() < 0.5);
    }

    #[test]
    fn edges_are_cut_only_when_enough_is_left() {
        let x = vec![0.0; 24_000];
        assert_eq!(trim_edges(&x, 8_000).len(), 16_000);
        assert_eq!(trim_edges(&x[1..], 8_000).len(), 23_999);
    }

    #[test]
    fn without_speech_there_is_no_voice_to_describe() {
        let [silence, _] = room(48_000);
        let m = analyse_mic(&silence, &white_noise(-60.0, 48_000, 10.0, 5), 48_000, 0);
        assert_eq!((m.speech_db, m.snr_db), (None, None));
        assert_eq!((m.low_hz, m.high_hz), (None, None));
    }

    #[test]
    fn every_input_gives_finite_numbers() {
        let zeros = vec![0.0; 48_000];
        for silence in [&zeros[..], &[]] {
            let m = analyse_mic(silence, &zeros, 48_000, 0);
            assert!(m.all_zero);
            assert_eq!((m.noise_db, m.peak_db), (DB_FLOOR, DB_FLOOR));
            assert_eq!(m.speech_spectrum.levels_db.len(), 27);
        }
        for bad in [f32::NAN, f32::INFINITY, f32::MAX, 1e-40, 0.5] {
            for (a, b) in [(0, 1), (1, 0), (10, 10), (200_000, 100)] {
                let m = analyse_mic(&vec![bad; a], &vec![bad; b], 48_000, 0);
                // JSON turns NaN and infinity into null, which cannot be read back.
                let json = serde_json::to_string(&m).unwrap();
                assert_eq!(serde_json::from_str::<MicMetrics>(&json).unwrap(), m);
            }
        }
    }
}
