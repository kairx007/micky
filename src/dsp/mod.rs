//! Signal processing building blocks.
//!
//! Levels are RMS dB relative to 1.0 with a floor of -120. Nothing here returns NaN or infinity,
//! whatever the input: samples that are not finite count as silence.

pub mod biquad;
pub mod loudness;
pub mod spectrum;

pub const DB_FLOOR: f32 = -120.0;

/// 10 log10, floored.
pub fn power_to_db(p: f64) -> f32 {
    if p.is_nan() {
        return DB_FLOOR;
    }
    (10.0 * p.clamp(1e-12, f64::MAX).log10()) as f32
}

/// 20 log10 of the magnitude, floored.
pub fn amp_to_db(a: f32) -> f32 {
    power_to_db(f64::from(a).powi(2))
}

pub fn db_to_amp(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

pub fn db_to_power(db: f32) -> f64 {
    10f64.powf(f64::from(db) / 10.0)
}

pub fn rms_db(x: &[f32]) -> f32 {
    power_to_db(mean_power(x))
}

/// 0 for an empty slice.
pub fn mean_power(x: &[f32]) -> f64 {
    let sum: f64 = x.iter().map(|s| finite(*s).powi(2)).sum();
    sum / x.len().max(1) as f64
}

/// The sample as `f64`, with NaN and infinities turned into silence.
pub(crate) fn finite(s: f32) -> f64 {
    if s.is_finite() { f64::from(s) } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth::sine;

    #[test]
    fn conversions() {
        assert_eq!(power_to_db(1.0), 0.0);
        assert!((power_to_db(0.5) + 3.0103).abs() < 1e-3);
        assert!((amp_to_db(-0.5) + 6.0206).abs() < 1e-3);
        assert!((db_to_amp(-20.0) - 0.1).abs() < 1e-6);
        assert!((db_to_power(-20.0) - 0.01).abs() < 1e-9);
        assert!((rms_db(&sine(1000.0, -20.0, 48_000, 1.0)) + 20.0).abs() < 0.01);
    }

    #[test]
    fn every_input_gives_a_finite_level() {
        for p in [0.0, -1.0, 1e-300, f64::NAN, f64::INFINITY, f64::MAX] {
            assert!(power_to_db(p).is_finite(), "{p}");
        }
        assert_eq!(power_to_db(0.0), DB_FLOOR);
        assert_eq!(power_to_db(f64::NAN), DB_FLOOR);
        assert_eq!(amp_to_db(0.0), DB_FLOOR);
        assert_eq!(rms_db(&[]), DB_FLOOR);
        assert_eq!(rms_db(&[0.0; 10]), DB_FLOOR);
        assert_eq!(rms_db(&[f32::NAN, f32::INFINITY]), DB_FLOOR);
        assert!(rms_db(&[f32::MAX; 4]).is_finite());
    }
}
