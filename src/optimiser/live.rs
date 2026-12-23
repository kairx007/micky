//! Cleaning up while recording.

use std::path::Path;

use crate::error::Result;
use crate::optimiser::resample::StreamResampler;
use crate::optimiser::{CHAIN_RATE, Chain, Stage};
use crate::types::{MicTuning, Preset};
use crate::wav::WavStream;

/// Writes a cleaned-up file from audio that arrives in blocks. The result is that of `optimise`.
pub struct LiveOptimiser {
    resampler: StreamResampler,
    chain: Chain,
    file: WavStream,
    /// Output still to throw away, because it comes before the first input.
    skip: usize,
    block: Vec<f32>,
}

impl LiveOptimiser {
    /// Replaces an existing file.
    pub fn new(rate: u32, preset: Preset, tuning: &MicTuning, path: &Path) -> Result<Self> {
        let chain = Chain::new(preset, tuning);
        Ok(LiveOptimiser {
            resampler: StreamResampler::new(rate, CHAIN_RATE)?,
            skip: chain.latency(),
            chain,
            file: WavStream::create(path, CHAIN_RATE)?,
            block: Vec::new(),
        })
    }

    pub fn push(&mut self, x: &[f32]) -> Result<()> {
        self.resampler.push(x, &mut self.block)?;
        self.write_block()
    }

    /// Brings out what is still on its way, so the file ends where the original does.
    pub fn finish(mut self) -> Result<()> {
        self.resampler.finish(&mut self.block)?;
        let rest = self.block.len() + self.chain.latency();
        self.block.resize(rest, 0.0);
        self.write_block()?;
        self.file.finalize()
    }

    fn write_block(&mut self) -> Result<()> {
        self.chain.process(&mut self.block);
        let skipped = self.skip.min(self.block.len());
        self.skip -= skipped;
        self.file.write(&self.block[skipped..])?;
        self.block.clear();
        Ok(())
    }

    /// Fails at the first full second of audio.
    #[cfg(test)]
    pub fn break_file(&mut self, any_file: &Path) {
        self.file = WavStream::broken(any_file, CHAIN_RATE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::rms_db;
    use crate::optimiser::optimise;
    use crate::synth::{mix, voice_like, white_noise};
    use crate::testing::TempDir;
    use crate::wav::read_wav;

    #[test]
    fn live_and_offline_give_the_same() {
        let dir = TempDir::new();
        let path = dir.path().join("live.wav");
        let tuning = MicTuning {
            gain_db: 4.0,
            hum_base_hz: Some(50.0),
            ..MicTuning::default()
        };
        for rate in [16_000, 44_100, 48_000] {
            let x = mix(&[
                &voice_like(-24.0, rate, 2.3),
                &white_noise(-50.0, rate, 2.3, 1),
            ]);
            let mut live = LiveOptimiser::new(rate, Preset::ClearVoice, &tuning, &path).unwrap();
            let mut rest = &x[..];
            for size in [1, 7, 480, 512, 0, 1_999, 961].into_iter().cycle() {
                let (now, later) = rest.split_at(size.min(rest.len()));
                live.push(now).unwrap();
                rest = later;
                if rest.is_empty() {
                    break;
                }
            }
            live.finish().unwrap();
            let (got, got_rate) = read_wav(&path).unwrap();
            let want = optimise(&x, rate, Preset::ClearVoice, &tuning).unwrap();
            assert_eq!((got_rate, got.len()), (CHAIN_RATE, want.len()));
            let error: Vec<f32> = got.iter().zip(&want).map(|(a, b)| a - b).collect();
            assert!(rms_db(&error) < -80.0, "{rate} Hz: {} dB", rms_db(&error));
        }
    }

    #[test]
    fn very_short_takes_have_the_right_length() {
        let dir = TempDir::new();
        let path = dir.path().join("short.wav");
        for len in [0, 1, 441, 3_000] {
            let tuning = MicTuning::default();
            let mut live = LiveOptimiser::new(44_100, Preset::Natural, &tuning, &path).unwrap();
            live.push(&white_noise(-30.0, 44_100, 1.0, 1)[..len])
                .unwrap();
            live.finish().unwrap();
            let want = (len as f64 * 48_000.0 / 44_100.0).round() as usize;
            assert_eq!(read_wav(&path).unwrap().0.len(), want);
        }
    }
}
