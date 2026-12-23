//! Low cut, hum notches, tone and plain gain.

use crate::dsp::biquad::Biquad;
use crate::dsp::db_to_amp;
use crate::optimiser::{CHAIN_RATE, Stage};

const RATE: f32 = CHAIN_RATE as f32;
/// Together these make a 4th-order Butterworth.
const BUTTERWORTH_Q: [f32; 2] = [0.541, 1.307];
const NOTCH_Q: f32 = 30.0;
const NOTCHES: usize = 4;

/// Filters in a row.
pub struct Filters(Vec<Biquad>);

impl Filters {
    pub fn low_cut(hz: f32) -> Self {
        Filters(BUTTERWORTH_Q.map(|q| Biquad::high_pass(RATE, hz, q)).into())
    }

    /// Takes out the mains frequency and its first harmonics.
    pub fn hum(base_hz: f32) -> Self {
        let notch = |n| Biquad::notch(RATE, base_hz * n as f32, NOTCH_Q);
        Filters((1..=NOTCHES).map(notch).collect())
    }

    /// Low mids make a voice boomy, presence makes it clear, air makes it bright.
    pub fn tone(low_mid_db: f32, presence_db: f32, air_db: f32) -> Self {
        Filters(vec![
            Biquad::peaking(RATE, 300.0, 0.9, low_mid_db),
            Biquad::peaking(RATE, 3_500.0, 0.8, presence_db),
            Biquad::high_shelf(RATE, 9_000.0, air_db),
        ])
    }

    #[cfg(test)]
    fn gain_db_at(&self, hz: f32) -> f32 {
        self.0.iter().map(|f| f.gain_db_at(RATE, hz)).sum()
    }
}

impl Stage for Filters {
    fn process(&mut self, x: &mut [f32]) {
        self.0.iter_mut().for_each(|f| f.process(x));
    }
}

pub struct Gain(f32);

impl Gain {
    pub fn new(db: f32) -> Self {
        Gain(db_to_amp(db))
    }
}

impl Stage for Gain {
    fn process(&mut self, x: &mut [f32]) {
        x.iter_mut().for_each(|s| *s *= self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::rms_db;
    use crate::optimiser::tests::{assert_any_block_size, run};
    use crate::synth::{sine, white_noise};

    /// Measured with a sine, after the filters have settled.
    fn measured_db(stage: &mut dyn Stage, hz: f32) -> f32 {
        let y = run(stage, &sine(hz, -20.0, CHAIN_RATE, 2.0), 480);
        rms_db(&y[y.len() / 2..]) + 20.0
    }

    #[test]
    fn low_cut_removes_rumble() {
        for hz in [80.0, 100.0] {
            let at = |ratio| measured_db(&mut Filters::low_cut(hz), hz * ratio);
            assert!((at(1.0) + 3.0).abs() < 0.1, "{}", at(1.0));
            assert!(at(0.5) < -20.0, "{}", at(0.5));
            assert!(at(2.0).abs() < 0.1, "{}", at(2.0));
        }
    }

    #[test]
    fn notches_take_out_hum_and_little_else() {
        for base in [50.0, 60.0] {
            for harmonic in 1..=4 {
                let hz = base * harmonic as f32;
                let at = |hz| measured_db(&mut Filters::hum(base), hz);
                assert!(at(hz) < -20.0, "{hz} Hz: {}", at(hz));
                for near in [0.9 * hz, 1.1 * hz] {
                    assert!(at(near) > -1.0, "{near} Hz: {}", at(near));
                }
            }
            assert!(Filters::hum(base).gain_db_at(1000.0) > -0.1);
        }
    }

    #[test]
    fn tone_controls_act_where_they_should() {
        let gain = |tone: [f32; 3], hz| Filters::tone(tone[0], tone[1], tone[2]).gain_db_at(hz);
        assert!((gain([-4.0, 0.0, 0.0], 300.0) + 4.0).abs() < 0.1);
        assert!((gain([0.0, 3.0, 0.0], 3_500.0) - 3.0).abs() < 0.1);
        assert!((gain([0.0, 0.0, 1.5], 20_000.0) - 1.5).abs() < 0.1);
        assert!(gain([0.0, 0.0, 1.5], 1_000.0).abs() < 0.1);
        let x = white_noise(-20.0, CHAIN_RATE, 0.1, 1);
        let y = run(&mut Filters::tone(0.0, 0.0, 0.0), &x, 480);
        assert!(x.iter().zip(&y).all(|(a, b)| (a - b).abs() < 1e-6));
    }

    #[test]
    fn gain_is_in_db() {
        assert!((measured_db(&mut Gain::new(-6.5), 1000.0) + 6.5).abs() < 0.01);
    }

    #[test]
    fn block_size_does_not_matter() {
        let x = white_noise(-20.0, CHAIN_RATE, 0.3, 1);
        assert_any_block_size(|| Filters::low_cut(80.0), &x);
        assert_any_block_size(|| Filters::hum(50.0), &x);
        assert_any_block_size(|| Filters::tone(-2.0, 3.0, 1.0), &x);
        assert_any_block_size(|| Gain::new(3.0), &x);
    }
}
