//! Background noise, speech level and speech-to-noise.
//!
//! `analyse_mic` calls these with audio that went through `without_rumble`.

use crate::dsp::{DB_FLOOR, db_to_power, mean_power, power_to_db, rms_db};

/// Share of the frames, quietest first, that the noise figure is made from.
const QUIET_SHARE: f64 = 0.8;
/// A frame holds speech when it is this far above the noise...
const ABOVE_NOISE_DB: f32 = 6.0;
/// ...and no further than this below the loudest frames.
const BELOW_LOUD_DB: f32 = 25.0;
const LOUD_PERCENTILE: f64 = 0.95;
/// 1 s of speech.
const MIN_ACTIVE_FRAMES: usize = 20;
const MAX_SNR_DB: f64 = 90.0;

/// Levels of 50 ms frames without overlap. An incomplete last frame is left out.
pub fn frame_levels_db(x: &[f32], rate: u32) -> Vec<f32> {
    frame_powers(x, rate).into_iter().map(power_to_db).collect()
}

fn frame_powers(x: &[f32], rate: u32) -> Vec<f64> {
    let len = (rate as usize / 20).max(1);
    x.chunks_exact(len).map(mean_power).collect()
}

/// Mean power of the quietest 80% of frames, so one cough or bump does not spoil it.
pub fn noise_floor_db(silence: &[f32], rate: u32) -> f32 {
    let mut powers = frame_powers(silence, rate);
    if powers.is_empty() {
        return rms_db(silence);
    }
    powers.sort_by(f64::total_cmp);
    let quiet = &powers[..share(powers.len(), QUIET_SHARE)];
    power_to_db(quiet.iter().sum::<f64>() / quiet.len() as f64)
}

/// Mean power of the frames that hold speech, or `None` when there is less than 1 s of it.
pub fn speech_level_db(speech: &[f32], rate: u32, noise_db: f32) -> Option<f32> {
    let powers = frame_powers(speech, rate);
    let mut sorted = powers.clone();
    sorted.sort_by(f64::total_cmp);
    let loud = match sorted.len() {
        0 => return None,
        n => power_to_db(sorted[share(n, LOUD_PERCENTILE) - 1]),
    };
    let threshold = (noise_db + ABOVE_NOISE_DB).max(loud - BELOW_LOUD_DB);
    let active: Vec<f64> = powers
        .into_iter()
        .filter(|p| power_to_db(*p) > threshold)
        .collect();
    (active.len() >= MIN_ACTIVE_FRAMES)
        .then(|| power_to_db(active.iter().sum::<f64>() / active.len() as f64))
}

/// Speech frames hold noise too, so the noise is taken out of them first. Within 0..=90 dB.
pub fn snr_db(speech_db: f32, noise_db: f32) -> f32 {
    let speech = db_to_power(speech_db.max(DB_FLOOR));
    let noise = db_to_power(noise_db.max(DB_FLOOR));
    let ratio = (speech - noise).max(0.0) / noise;
    f64::from(power_to_db(ratio)).clamp(0.0, MAX_SNR_DB) as f32
}

/// `share` of `n` items, rounded up: at least 1 and at most `n` when `n` is not 0.
fn share(n: usize, share: f64) -> usize {
    ((n as f64 * share).ceil() as usize).clamp(1, n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::without_rumble;
    use crate::dsp::biquad::Biquad;
    use crate::synth::{mix, silence, speech_like, white_noise};

    const RATES: [u32; 5] = [8_000, 16_000, 44_100, 48_000, 96_000];

    /// How much of white noise the 80 Hz high-pass leaves, from its frequency response.
    fn high_pass_loss_db(rate: u32) -> f32 {
        let rate = rate as f32;
        let f = Biquad::high_pass(rate, 80.0, std::f32::consts::FRAC_1_SQRT_2);
        let steps = 20_000;
        let power: f64 = (0..steps)
            .map(|i| (i as f32 + 0.5) / steps as f32 * rate / 2.0)
            .map(|hz| db_to_power(f.gain_db_at(rate, hz)))
            .sum();
        power_to_db(power / f64::from(steps))
    }

    #[test]
    fn white_noise_reads_its_level() {
        for rate in RATES {
            let x = without_rumble(&white_noise(-60.0, rate, 4.0, 1), rate);
            let want = -60.0 + high_pass_loss_db(rate);
            let got = noise_floor_db(&x, rate);
            assert!((got - want).abs() < 0.5, "{rate}: {got}, want {want}");
        }
    }

    #[test]
    fn a_bump_barely_moves_the_noise_figure() {
        let quiet = white_noise(-60.0, 48_000, 4.0, 1);
        let mut bumped = quiet.clone();
        // Not lined up with the frames, so it touches 7 of the 80.
        let bump = white_noise(-10.0, 48_000, 0.3, 2);
        bumped[60_100..60_100 + bump.len()].copy_from_slice(&bump);
        let level = |x: &[f32]| noise_floor_db(&without_rumble(x, 48_000), 48_000);
        let moved = level(&bumped) - level(&quiet);
        assert!(moved.abs() < 0.5, "{moved}");
    }

    #[test]
    fn speech_to_noise_is_recovered() {
        for rate in RATES {
            for want in [10.0, 30.0, 45.0] {
                let noise_db = -20.0 - want;
                let room = without_rumble(&white_noise(noise_db, rate, 4.0, 1), rate);
                let talk = mix(&[
                    &speech_like(-20.0, rate, 10.0, 2),
                    &white_noise(noise_db, rate, 10.0, 3),
                ]);
                let talk = without_rumble(&talk, rate);
                let noise = noise_floor_db(&room, rate);
                let speech = speech_level_db(&talk, rate, noise).unwrap();
                let got = snr_db(speech, noise);
                assert!((got - want).abs() < 1.5, "{rate}: {got}, want {want}");
            }
        }
    }

    #[test]
    fn noise_alone_is_not_speech() {
        for rate in RATES {
            let noise = noise_floor_db(&white_noise(-50.0, rate, 4.0, 1), rate);
            let talk = white_noise(-50.0, rate, 10.0, 2);
            assert_eq!(speech_level_db(&talk, rate, noise), None);
        }
    }

    #[test]
    fn a_second_of_speech_is_needed() {
        // Bursts of 6 frames in every 9, so these hold 19 and 20.
        let talk = |secs| speech_like(-20.0, 48_000, secs, 1);
        assert_eq!(speech_level_db(&talk(1.4), 48_000, -60.0), None);
        assert!(speech_level_db(&talk(1.45), 48_000, -60.0).is_some());
    }

    #[test]
    fn frames_far_below_the_loud_ones_do_not_count() {
        let mut talk = speech_like(-20.0, 48_000, 3.0, 1);
        let loud = speech_level_db(&talk, 48_000, -90.0).unwrap();
        // Quiet breathing, well above the noise but 40 dB below the voice.
        talk.extend(white_noise(-60.0, 48_000, 1.0, 2));
        assert_eq!(speech_level_db(&talk, 48_000, -90.0), Some(loud));
    }

    #[test]
    fn frames_are_50_ms() {
        let x = [vec![0.1; 2_400], vec![0.01; 2_400], vec![1.0; 2_399]].concat();
        let levels = frame_levels_db(&x, 48_000);
        assert_eq!(levels.len(), 2);
        assert!((levels[0] + 20.0).abs() < 0.01 && (levels[1] + 40.0).abs() < 0.01);
    }

    #[test]
    fn snr_takes_the_noise_out_of_the_speech_and_stays_in_range() {
        // Equal parts of speech and noise.
        assert!(snr_db(-20.0 + 3.0103, -20.0).abs() < 0.01);
        assert!((snr_db(-20.0, -50.0) - 29.9957).abs() < 0.01);
        assert_eq!(snr_db(-50.0, -20.0), 0.0);
        assert_eq!(snr_db(0.0, -120.0), 90.0);
        assert_eq!(snr_db(-120.0, -120.0), 0.0);
    }

    #[test]
    fn odd_inputs_are_safe() {
        for x in [
            vec![],
            vec![0.1; 10],
            silence(48_000, 2.0),
            vec![f32::NAN; 48_000],
        ] {
            let x = without_rumble(&x, 48_000);
            let noise = noise_floor_db(&x, 48_000);
            assert!(noise.is_finite() && noise >= DB_FLOOR);
            assert_eq!(speech_level_db(&x, 48_000, noise), None);
            assert!(frame_levels_db(&x, 48_000).iter().all(|l| l.is_finite()));
        }
        assert_eq!(noise_floor_db(&silence(48_000, 1.0), 48_000), DB_FLOOR);
    }
}
