//! Reading and writing micky's WAV files: mono, 32-bit float, so samples are stored exactly.

use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use hound::{SampleFormat, WavReader, WavSpec, WavWriter};

use crate::error::{MickyError, Result};

fn spec(rate: u32) -> WavSpec {
    WavSpec {
        channels: 1,
        sample_rate: rate,
        bits_per_sample: 32,
        sample_format: SampleFormat::Float,
    }
}

pub fn write_wav(path: &Path, samples: &[f32], rate: u32) -> Result<()> {
    let mut stream = WavStream::create(path, rate)?;
    stream.write(samples)?;
    stream.finalize()
}

/// Reads a file written by micky and returns its samples and rate.
pub fn read_wav(path: &Path) -> Result<(Vec<f32>, u32)> {
    let reader = WavReader::open(path)?;
    let found = reader.spec();
    if found != spec(found.sample_rate) {
        return Err(MickyError::Other(format!(
            "{}: only mono 32-bit float WAV files are supported",
            path.display()
        )));
    }
    let samples = reader.into_samples().collect::<hound::Result<_>>()?;
    Ok((samples, found.sample_rate))
}

/// A WAV file written while recording. The header is brought up to date every second of audio, so
/// if micky is killed the file still plays up to that point.
pub struct WavStream {
    writer: WavWriter<BufWriter<File>>,
    rate: u32,
    unflushed: usize,
}

impl WavStream {
    /// Replaces an existing file.
    pub fn create(path: &Path, rate: u32) -> Result<Self> {
        Ok(WavStream {
            writer: WavWriter::create(path, spec(rate))?,
            rate,
            unflushed: 0,
        })
    }

    pub fn write(&mut self, samples: &[f32]) -> Result<()> {
        for s in samples {
            self.writer.write_sample(*s)?;
        }
        self.unflushed += samples.len();
        if self.unflushed >= self.rate as usize {
            self.writer.flush()?;
            self.unflushed = 0;
        }
        Ok(())
    }

    /// Writes to an existing file that is open for reading only, so it fails at the first full
    /// second of audio.
    #[cfg(test)]
    pub fn broken(any_file: &Path, rate: u32) -> Self {
        let file = BufWriter::new(File::open(any_file).unwrap());
        WavStream {
            writer: WavWriter::new(file, spec(rate)).unwrap(),
            rate,
            unflushed: 0,
        }
    }

    /// Dropping the stream also completes the file, but hides any error.
    pub fn finalize(self) -> Result<()> {
        Ok(self.writer.finalize()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth::white_noise;
    use crate::testing::TempDir;

    #[test]
    fn round_trip_is_exact() {
        let dir = TempDir::new();
        let mut samples = white_noise(-20.0, 44_100, 0.5, 1);
        samples.extend([0.0, -0.0, 1.0, -1.0, 2.5, 1e-30, f32::MIN_POSITIVE]);
        for rate in [8_000, 44_100, 96_000] {
            let path = dir.path().join("a.wav");
            write_wav(&path, &samples, rate).unwrap();
            let (back, back_rate) = read_wav(&path).unwrap();
            assert_eq!(back_rate, rate);
            assert!(
                back.iter()
                    .map(|s| s.to_bits())
                    .eq(samples.iter().map(|s| s.to_bits()))
            );
        }
        let path = dir.path().join("empty.wav");
        write_wav(&path, &[], 48_000).unwrap();
        assert_eq!(read_wav(&path).unwrap(), (vec![], 48_000));
    }

    #[test]
    fn a_stream_is_readable_before_finalize() {
        let dir = TempDir::new();
        let path = dir.path().join("live.wav");
        let samples = white_noise(-20.0, 8_000, 2.5, 1);
        let mut stream = WavStream::create(&path, 8_000).unwrap();
        for block in samples.chunks(160) {
            stream.write(block).unwrap();
        }
        // 2.5 s written: the two whole seconds are there, the rest is still buffered.
        assert_eq!(read_wav(&path).unwrap().0, samples[..16_000]);
        stream.finalize().unwrap();
        assert_eq!(read_wav(&path).unwrap().0, samples);
    }

    #[test]
    fn other_formats_and_missing_files_are_errors() {
        let dir = TempDir::new();
        let path = dir.path().join("int.wav");
        let int = WavSpec {
            bits_per_sample: 16,
            sample_format: SampleFormat::Int,
            ..spec(48_000)
        };
        WavWriter::create(&path, int).unwrap().finalize().unwrap();
        assert!(matches!(read_wav(&path), Err(MickyError::Other(_))));
        assert!(read_wav(&dir.path().join("none.wav")).is_err());
        assert!(write_wav(&dir.path().join("no/dir.wav"), &[], 48_000).is_err());
    }
}
