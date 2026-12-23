//! Changes the sample rate, for mics that do not run at the rate of the chain.

use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Indexing, Resampler};

use crate::error::{MickyError, Result};

const CHUNK: usize = 1024;

fn failed(e: impl std::fmt::Display) -> MickyError {
    MickyError::Other(format!("changing the sample rate failed: {e}"))
}

fn converter(from: u32, to: u32) -> Result<Fft<f32>> {
    Fft::new(from as usize, to as usize, CHUNK, 1, FixedSync::Input).map_err(failed)
}

fn converted_len(frames: u64, from: u32, to: u32) -> u64 {
    let (from, to) = (u64::from(from), u64::from(to));
    (frames * to + from / 2) / from
}

/// Converts audio as it arrives. The converter's delay is already taken out.
pub struct StreamResampler {
    from: u32,
    to: u32,
    /// `None` when the rates are equal.
    converter: Option<Fft<f32>>,
    /// Input that does not fill a chunk yet.
    waiting: Vec<f32>,
    converted: Vec<f32>,
    /// Output still to throw away, because it comes before the first input.
    skip: usize,
    received: u64,
    sent: u64,
}

impl StreamResampler {
    pub fn new(from: u32, to: u32) -> Result<Self> {
        let converter = (from != to).then(|| converter(from, to)).transpose()?;
        let output_max = converter.as_ref().map_or(0, |c| c.output_frames_max());
        Ok(StreamResampler {
            from,
            to,
            skip: converter.as_ref().map_or(0, |c| c.output_delay()),
            waiting: Vec::with_capacity(2 * CHUNK),
            converted: vec![0.0; output_max],
            converter,
            received: 0,
            sent: 0,
        })
    }

    /// Appends what is ready to `out`.
    pub fn push(&mut self, x: &[f32], out: &mut Vec<f32>) -> Result<()> {
        self.received += x.len() as u64;
        if self.converter.is_none() {
            out.extend_from_slice(x);
            return Ok(());
        }
        self.waiting.extend_from_slice(x);
        let mut start = 0;
        while self.waiting.len() - start >= CHUNK {
            self.convert(start..start + CHUNK, None, u64::MAX, out)?;
            start += CHUNK;
        }
        self.waiting.drain(..start);
        Ok(())
    }

    /// Appends the rest. In total that makes exactly as long a clip as went in. Call it once, at
    /// the end.
    pub fn finish(&mut self, out: &mut Vec<f32>) -> Result<()> {
        if self.converter.is_none() {
            return Ok(());
        }
        let total = converted_len(self.received, self.from, self.to);
        let mut left = self.waiting.len();
        self.waiting.resize(CHUNK, 0.0);
        while self.sent < total {
            self.convert(0..CHUNK, Some(left), total, out)?;
            left = 0;
        }
        self.waiting.clear();
        Ok(())
    }

    /// Converts one chunk of `waiting`, of which only `partial` frames may be real.
    fn convert(
        &mut self,
        chunk: std::ops::Range<usize>,
        partial: Option<usize>,
        total: u64,
        out: &mut Vec<f32>,
    ) -> Result<()> {
        let Some(converter) = &mut self.converter else {
            return Ok(());
        };
        let room = self.converted.len();
        let input = InterleavedSlice::new(&self.waiting[chunk], 1, CHUNK).map_err(failed)?;
        let mut output = InterleavedSlice::new_mut(&mut self.converted, 1, room).map_err(failed)?;
        let indexing = partial.map(|frames| Indexing::new().partial_len(frames));
        let (_, made) = converter
            .process_into_buffer(&input, &mut output, indexing.as_ref())
            .map_err(failed)?;

        let skipped = self.skip.min(made);
        self.skip -= skipped;
        let wanted = usize::try_from(total - self.sent).unwrap_or(usize::MAX);
        let new = &self.converted[skipped..made];
        let new = &new[..new.len().min(wanted)];
        out.extend_from_slice(new);
        self.sent += new.len() as u64;
        Ok(())
    }
}

/// Converts a whole clip.
pub fn resample_all(x: &[f32], from: u32, to: u32) -> Result<Vec<f32>> {
    if from == to || x.is_empty() {
        return Ok(x.to_vec());
    }
    let input = InterleavedSlice::new(x, 1, x.len()).map_err(failed)?;
    let output = converter(from, to)?.process_all(&input, x.len(), None);
    let mut output = output.map_err(failed)?.take_data();
    // The library rounds the length up.
    output.truncate(converted_len(x.len() as u64, from, to) as usize);
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::rms_db;
    use crate::synth::{sine, speech_like, white_noise};

    fn stream(x: &[f32], from: u32, to: u32, block: usize) -> Vec<f32> {
        let mut resampler = StreamResampler::new(from, to).unwrap();
        let mut out = Vec::new();
        for block in x.chunks(block) {
            resampler.push(block, &mut out).unwrap();
        }
        resampler.finish(&mut out).unwrap();
        out
    }

    fn difference_db(a: &[f32], b: &[f32]) -> f32 {
        assert_eq!(a.len(), b.len());
        rms_db(&a.iter().zip(b).map(|(a, b)| a - b).collect::<Vec<_>>())
    }

    #[test]
    fn a_sine_keeps_pitch_level_place_and_length() {
        for from in [8_000, 16_000, 24_000, 44_100, 96_000] {
            let x = sine(1000.0, -20.0, from, 1.0);
            // What a mic at 48 kHz would have recorded: this checks pitch, level and timing.
            let want = sine(1000.0, -20.0, 48_000, 1.0);
            for y in [
                resample_all(&x, from, 48_000).unwrap(),
                stream(&x, from, 48_000, 480),
            ] {
                assert_eq!(y.len(), 48_000);
                let inside = 4_800..43_200;
                assert!((rms_db(&y[inside.clone()]) + 20.0).abs() < 0.1);
                let error = difference_db(&y[inside.clone()], &want[inside]);
                assert!(error < -80.0, "{from} Hz: {error} dB");
            }
        }
    }

    #[test]
    fn streaming_gives_the_same_as_all_at_once() {
        for from in [16_000, 44_100, 96_000] {
            let x = speech_like(-20.0, from, 1.3, 1);
            let whole = resample_all(&x, from, 48_000).unwrap();
            for block in [1, 480, 1000, x.len()] {
                let error = difference_db(&stream(&x, from, 48_000, block), &whole);
                assert!(error < -80.0, "{from} Hz in blocks of {block}: {error} dB");
            }
        }
    }

    #[test]
    fn every_length_comes_out_exact() {
        for from in [16_000, 44_100, 96_000] {
            for len in [0, 1, 2, 100, 1_023, 1_024, 1_025, 2_048, 5_000, 44_099] {
                let x = white_noise(-20.0, 48_000, 1.0, 1)[..len].to_vec();
                let want = (len as f64 * 48_000.0 / f64::from(from)).round() as usize;
                assert_eq!(resample_all(&x, from, 48_000).unwrap().len(), want);
                assert_eq!(stream(&x, from, 48_000, 480).len(), want, "{len} at {from}");
            }
        }
    }

    #[test]
    fn equal_rates_and_silence_pass_unchanged() {
        let x = white_noise(-20.0, 48_000, 0.1, 1);
        assert_eq!(resample_all(&x, 48_000, 48_000).unwrap(), x);
        assert_eq!(stream(&x, 48_000, 48_000, 100), x);
        let y = stream(&[0.0; 44_100], 44_100, 48_000, 480);
        assert!(y.len() == 48_000 && y.iter().all(|s| *s == 0.0));
    }
}
