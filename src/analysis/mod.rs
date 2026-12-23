//! Measuring a mic. Everything here works on original audio only, never on optimised audio, or
//! clean-up could hide a bad mic.

pub mod levels;
pub mod noise;

use std::f32::consts::FRAC_1_SQRT_2;

use crate::dsp::biquad::Biquad;
use crate::dsp::finite;

/// A copy without anything below 80 Hz, so that desk rumble does not dominate noise and speech
/// levels.
pub fn without_rumble(x: &[f32], rate: u32) -> Vec<f32> {
    let mut y: Vec<f32> = x.iter().map(|s| finite(*s) as f32).collect();
    Biquad::high_pass(rate as f32, 80.0, FRAC_1_SQRT_2).process(&mut y);
    y
}
