//! Cleans up a voice. Works on copies: originals are never changed.

pub mod denoise;
pub mod dynamics;
pub mod filters;
pub mod live;
pub mod presets;
pub mod resample;

use crate::error::Result;
use crate::types::{MicTuning, Preset};
use denoise::Denoiser;
use dynamics::{Compressor, Leveller, Limiter};
use filters::{Filters, Gain};
use resample::resample_all;

/// Every stage runs at this rate, in mono.
pub const CHAIN_RATE: u32 = 48_000;

/// One step of the clean-up. The result never depends on how the audio is cut into blocks.
pub trait Stage: Send {
    /// Changes `x` in place.
    fn process(&mut self, x: &mut [f32]);

    /// How many samples later the audio comes out.
    fn latency(&self) -> usize {
        0
    }
}

/// All stages for one mic and preset, at `CHAIN_RATE`.
pub struct Chain(Vec<Box<dyn Stage>>);

impl Chain {
    pub fn new(preset: Preset, tuning: &MicTuning) -> Self {
        let p = presets::params(preset);
        let tone = Filters::tone(
            p.low_mid_db + tuning.low_mid_db,
            p.presence_db + tuning.presence_db,
            p.air_db + tuning.air_db,
        );
        let mut stages: Vec<Box<dyn Stage>> = vec![Box::new(Filters::low_cut(tuning.low_cut_hz))];
        if let Some(hz) = tuning.hum_base_hz {
            stages.push(Box::new(Filters::hum(hz)));
        }
        stages.extend([
            // Before noise removal, which works best on speech at a normal level.
            Box::new(Gain::new(tuning.gain_db)) as Box<dyn Stage>,
            Box::new(Denoiser::new(p.denoise_mix)),
            Box::new(tone),
            Box::new(Compressor::new(
                p.threshold_db,
                p.ratio,
                p.attack_ms,
                p.release_ms,
            )),
            Box::new(Leveller::new(p.target_lufs, p.max_boost_db, p.max_cut_db)),
            Box::new(Limiter::new(p.ceiling_db)),
        ]);
        Chain(stages)
    }
}

impl Stage for Chain {
    fn process(&mut self, x: &mut [f32]) {
        /// Far above anything a mic delivers, and low enough that no stage overflows.
        const LIMIT: f32 = 1_000.0;
        for s in x.iter_mut() {
            *s = if s.is_finite() {
                s.clamp(-LIMIT, LIMIT)
            } else {
                0.0
            };
        }
        self.0.iter_mut().for_each(|stage| stage.process(x));
    }

    fn latency(&self) -> usize {
        self.0.iter().map(|stage| stage.latency()).sum()
    }
}

/// Cleans up a whole clip. The result is at `CHAIN_RATE` and starts and ends with the original.
pub fn optimise(x: &[f32], rate: u32, preset: Preset, tuning: &MicTuning) -> Result<Vec<f32>> {
    let mut chain = Chain::new(preset, tuning);
    let mut y = resample_all(x, rate, CHAIN_RATE)?;
    y.resize(y.len() + chain.latency(), 0.0);
    chain.process(&mut y);
    y.drain(..chain.latency());
    Ok(y)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::analysis::analyse_mic;
    use crate::dsp::loudness::integrated_lufs;
    use crate::dsp::spectrum::{band_nfft, power_spectrum, third_octave_bands};
    use crate::dsp::{amp_to_db, db_to_amp, rms_db};
    use crate::synth::{is_voiced, mix, silence, sine, voice_like, white_noise};
    use presets::{params, tune};

    const PRESETS: [Preset; 3] = [Preset::Natural, Preset::ClearVoice, Preset::NoisyRoom];

    /// A voice in a noisy, humming room, and the tuning measured from it.
    fn recording(voice_db: f32, noise_db: f32, rate: u32) -> (Vec<f32>, MicTuning) {
        let room = |secs, seed| {
            mix(&[
                &white_noise(noise_db, rate, secs, seed),
                &sine(50.0, noise_db, rate, secs),
            ])
        };
        let speech = mix(&[&room(12.0, 2), &voice_like(voice_db, rate, 12.0)]);
        let tuning = tune(&analyse_mic(&room(5.0, 1), &speech, rate, 0));
        (speech, tuning)
    }

    /// Voice against pauses, after 3 s, away from the edges between them.
    fn snr_db(x: &[f32], rate: u32) -> f32 {
        let edge = rate as usize / 33;
        let level = |voiced| {
            let same = |i: usize| is_voiced(i, rate) == voiced;
            let part = (3 * rate as usize..x.len())
                .filter(|i| same(*i) && same(i - edge) && same(i + edge))
                .map(|i| x[i]);
            rms_db(&part.collect::<Vec<_>>())
        };
        level(true) - level(false)
    }

    #[test]
    fn presets_reach_their_targets() {
        for preset in PRESETS {
            for (voice, noise, rate) in [(-32.0, -62.0, 48_000), (-14.0, -40.0, 44_100)] {
                let (x, tuning) = recording(voice, noise, rate);
                let y = optimise(&x, rate, preset, &tuning).unwrap();
                let p = params(preset);
                let loudness = integrated_lufs(&y, CHAIN_RATE).unwrap();
                assert!(
                    (loudness - p.target_lufs).abs() < 2.0,
                    "{preset:?}: {loudness} LUFS"
                );
                let peak = y.iter().fold(0f32, |p, s| p.max(s.abs()));
                assert!(peak <= db_to_amp(-1.0), "{preset:?}: {}", amp_to_db(peak));
                let (before, after) = (snr_db(&x, rate), snr_db(&y, CHAIN_RATE));
                assert!(after > before + 3.0, "{preset:?}: {before} to {after}");
            }
        }
    }

    #[test]
    fn length_and_timing_stay() {
        for (rate, len) in [(48_000, 144_001), (44_100, 132_299), (16_000, 48_000)] {
            let (x, tuning) = recording(-20.0, -50.0, rate);
            let x = &x[..len];
            let y = optimise(x, rate, Preset::ClearVoice, &tuning).unwrap();
            let same_rate = resample_all(x, rate, CHAIN_RATE).unwrap();
            assert_eq!(y.len(), same_rate.len());
            // Steps between samples, for the reason given in the test of the denoiser.
            let step = |x: &[f32], i: usize| f64::from(x[i] - x[i - 1]);
            let match_at = |shift: usize| -> f64 {
                let part = 48_000..140_000;
                part.map(|i| step(&y, i + shift) * step(&same_rate, i + 500))
                    .sum()
            };
            let best = (0..1_000).max_by(|a, b| match_at(*a).total_cmp(&match_at(*b)));
            assert!(best.unwrap().abs_diff(500) <= 48, "{rate} Hz: {best:?}");
        }
    }

    #[test]
    fn natural_stays_natural() {
        // Already where Natural wants it, in a quiet room.
        let x = voice_like(-20.0, CHAIN_RATE, 10.0);
        let gain = db_to_amp(-18.0 - integrated_lufs(&x, CHAIN_RATE).unwrap());
        let voice: Vec<f32> = x.iter().map(|s| s * gain).collect();
        let x = mix(&[&voice, &white_noise(-70.0, CHAIN_RATE, 10.0, 1)]);
        let y = optimise(&x, CHAIN_RATE, Preset::Natural, &MicTuning::default()).unwrap();
        let bands = |x: &[f32]| {
            let spectrum = power_spectrum(&x[96_000..], CHAIN_RATE, band_nfft(CHAIN_RATE));
            third_octave_bands(&spectrum, CHAIN_RATE)
        };
        let (before, after) = (bands(&x), bands(&y));
        let mut compared = 0;
        for (i, hz) in before.centers_hz.iter().enumerate() {
            // Bands with voice in them, above the low cut.
            if *hz >= 100.0 && before.levels_db[i] > -50.0 {
                let change = after.levels_db[i] - before.levels_db[i];
                assert!(change.abs() < 4.0, "{hz} Hz: {change} dB");
                compared += 1;
            }
        }
        assert!(compared >= 10, "{compared}");
    }

    #[test]
    fn the_chain_does_not_depend_on_block_size() {
        let (x, tuning) = recording(-20.0, -50.0, CHAIN_RATE);
        for preset in PRESETS {
            assert_any_block_size(|| Chain::new(preset, &tuning), &x[..CHAIN_RATE as usize]);
        }
    }

    #[test]
    fn bad_input_does_no_harm() {
        let tuning = MicTuning {
            gain_db: 24.0,
            hum_base_hz: Some(50.0),
            ..MicTuning::default()
        };
        let mut x = voice_like(-20.0, CHAIN_RATE, 4.0);
        x[1_000] = f32::NAN;
        x[2_000] = f32::INFINITY;
        x[3_000] = f32::MAX;
        for preset in PRESETS {
            let y = optimise(&x, CHAIN_RATE, preset, &tuning).unwrap();
            assert!(y.iter().all(|s| s.is_finite() && s.abs() <= 0.9));
            // It recovers.
            assert!(rms_db(&y[144_000..]) > -30.0);
            let quiet = silence(CHAIN_RATE, 0.5);
            assert_eq!(
                optimise(&quiet, CHAIN_RATE, preset, &tuning).unwrap(),
                quiet
            );
            let empty = optimise(&[], 44_100, preset, &tuning).unwrap();
            assert!(empty.is_empty());
        }
    }

    pub fn run(stage: &mut dyn Stage, x: &[f32], block: usize) -> Vec<f32> {
        let mut y = x.to_vec();
        y.chunks_mut(block).for_each(|b| stage.process(b));
        y
    }

    #[track_caller]
    pub fn assert_any_block_size<S: Stage>(make: impl Fn() -> S, x: &[f32]) {
        let whole = run(&mut make(), x, x.len());
        for block in [1, 480, 1000] {
            assert!(run(&mut make(), x, block) == whole, "blocks of {block}");
        }
    }
}
