//! Noise removal with RNNoise, a small neural network trained on speech.

use nnnoiseless::DenoiseState;

use crate::optimiser::Stage;

const FRAME: usize = DenoiseState::FRAME_SIZE;
/// The model expects samples in the range of 16-bit integers.
const SCALE: f32 = 32_768.0;
/// One frame to collect input, one that the model itself is late.
const LATENCY: usize = 2 * FRAME;

pub struct Denoiser {
    model: Box<DenoiseState<'static>>,
    mix: f32,
    /// Position in `input` and `output`.
    at: usize,
    input: [f32; FRAME],
    output: [f32; FRAME],
    /// The original, as late as the cleaned audio. Mixing them out of step would sound hollow.
    dry: [f32; LATENCY],
    dry_at: usize,
    started: bool,
}

impl Denoiser {
    /// `mix` 0 leaves the audio as it is, 1 gives the cleaned audio only.
    pub fn new(mix: f32) -> Self {
        Denoiser {
            model: DenoiseState::new(),
            mix: mix.clamp(0.0, 1.0),
            at: 0,
            input: [0.0; FRAME],
            output: [0.0; FRAME],
            dry: [0.0; LATENCY],
            dry_at: 0,
            started: false,
        }
    }

    fn next_frame(&mut self) {
        self.model.process_frame(&mut self.output, &self.input);
        if !self.started {
            // Holds nothing but the model's fade-in.
            self.output.fill(0.0);
            self.started = true;
        }
    }
}

impl Stage for Denoiser {
    fn process(&mut self, x: &mut [f32]) {
        for s in x {
            let dry = std::mem::replace(&mut self.dry[self.dry_at], *s);
            self.dry_at = (self.dry_at + 1) % LATENCY;
            let clean = self.output[self.at] / SCALE;
            self.input[self.at] = *s * SCALE;
            *s = self.mix * clean + (1.0 - self.mix) * dry;
            self.at += 1;
            if self.at == FRAME {
                self.at = 0;
                self.next_frame();
            }
        }
    }

    fn latency(&self) -> usize {
        LATENCY
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::rms_db;
    use crate::optimiser::CHAIN_RATE;
    use crate::optimiser::tests::{assert_any_block_size, run};
    use crate::synth::{is_voiced, mix, silence, voice_like, white_noise};

    fn voice() -> Vec<f32> {
        voice_like(-20.0, CHAIN_RATE, 6.0)
    }

    /// Runs a denoiser and takes out its delay.
    fn clean(amount: f32, x: &[f32]) -> Vec<f32> {
        let padded = [x, &[0.0; LATENCY]].concat();
        run(&mut Denoiser::new(amount), &padded, 480).split_off(LATENCY)
    }

    /// Level of either the bursts or the pauses, without the first 2 s, in which the model gets
    /// to know the noise. 30 ms after each change are left out: the model works in 10 ms frames
    /// that overlap.
    fn level_db(x: &[f32], voiced: bool) -> f32 {
        let same = |i: usize| is_voiced(i, CHAIN_RATE) == voiced;
        let part = (2 * CHAIN_RATE as usize..x.len())
            .filter(|i| same(*i) && same(i - 1_440) && same(i + 1_440))
            .map(|i| x[i]);
        rms_db(&part.collect::<Vec<_>>())
    }

    #[test]
    fn noise_goes_and_the_voice_stays() {
        let x = mix(&[&voice(), &white_noise(-50.0, CHAIN_RATE, 6.0, 1)]);
        let y = clean(1.0, &x);
        let change = |voiced| level_db(&y, voiced) - level_db(&x, voiced);
        assert!(change(false) < -10.0, "pauses: {}", change(false));
        assert!(change(true).abs() < 3.0, "voice: {}", change(true));

        // Half and half still leaves half the noise.
        let half = clean(0.5, &x);
        let pauses = level_db(&half, false) - level_db(&x, false);
        assert!((-7.0..-4.0).contains(&pauses), "{pauses}");
    }

    #[test]
    fn no_mix_is_an_exact_delayed_copy() {
        let x = white_noise(-20.0, CHAIN_RATE, 0.5, 1);
        let y = run(&mut Denoiser::new(0.0), &x, 480);
        assert_eq!(y[..LATENCY], [0.0; LATENCY]);
        assert_eq!(y[LATENCY..], x[..x.len() - LATENCY]);
    }

    #[test]
    fn the_cleaned_audio_is_as_late_as_it_says() {
        // The voice alone repeats every pitch period, so noise under it marks the place.
        let x = mix(&[&voice(), &white_noise(-30.0, CHAIN_RATE, 6.0, 1)]);
        let mut denoiser = Denoiser::new(1.0);
        let y = run(&mut denoiser, &x, 480);
        let part = 2 * CHAIN_RATE as usize..5 * CHAIN_RATE as usize;
        let match_at = |delay: usize| -> f64 {
            // Steps from sample to sample, not samples: the model has a high-pass whose phase
            // moves the lowest harmonics, and steps are mostly made of the higher ones.
            let step = |x: &[f32], i: usize| f64::from(x[i] - x[i - 1]);
            part.clone()
                .map(|i| step(&y, i) * step(&x, i - delay))
                .sum()
        };
        let best = (0..2_000).max_by(|a, b| match_at(*a).total_cmp(&match_at(*b)));
        assert_eq!(best, Some(denoiser.latency()));
    }

    #[test]
    fn silence_stays_silent() {
        for amount in [0.5, 1.0] {
            let y = run(&mut Denoiser::new(amount), &silence(CHAIN_RATE, 1.0), 480);
            assert!(y.iter().all(|s| *s == 0.0));
        }
    }

    #[test]
    fn block_size_does_not_matter() {
        assert_any_block_size(|| Denoiser::new(0.85), &voice()[..CHAIN_RATE as usize]);
    }
}
