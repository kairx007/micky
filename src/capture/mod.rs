//! Getting audio out of microphones.

pub mod clock;
pub mod fake;
pub mod multi;
pub mod ring;

use std::any::Any;

use crate::types::MicInfo;
use ring::CaptureSource;

/// One open, running mic. Dropping it stops the mic.
pub struct MicCapture {
    /// With the rate and channels the stream was really opened with.
    pub mic: MicInfo,
    pub source: CaptureSource,
    _guard: Box<dyn Any + Send>,
}

impl MicCapture {
    /// `guard` is whatever keeps the audio coming: a `cpal::Stream`, or a fake in tests.
    pub fn new(mic: MicInfo, source: CaptureSource, guard: impl Any + Send) -> Self {
        MicCapture {
            mic,
            source,
            _guard: Box::new(guard),
        }
    }
}

/// True for at least 1 s of nothing but exact zeros. A working mic always has some noise, so this
/// means it is blocked, muted or idle.
pub fn is_all_zero(samples: &[f32], rate: u32) -> bool {
    samples.len() >= rate as usize && samples.iter().all(|s| *s == 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_zero_needs_a_full_second_of_exact_zeros() {
        assert!(is_all_zero(&[0.0; 8_000], 8_000));
        assert!(is_all_zero(&[-0.0; 8_000], 8_000));
        assert!(!is_all_zero(&[0.0; 7_999], 8_000));
        let mut x = vec![0.0; 16_000];
        x[15_999] = 1e-9;
        assert!(!is_all_zero(&x, 8_000));
    }
}
