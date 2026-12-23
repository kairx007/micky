//! Second-order filters from the RBJ Audio EQ Cookbook, in transposed direct form II.

use std::f64::consts::{SQRT_2, TAU};

use crate::dsp::power_to_db;

#[derive(Clone, Debug)]
pub struct Biquad {
    b: [f64; 3],
    /// a1 and a2; a0 is normalised to 1.
    a: [f64; 2],
    z: [f64; 2],
}

/// Values the cookbook formulas share.
struct Design {
    cos: f64,
    sin: f64,
}

impl Biquad {
    pub fn high_pass(rate: f32, hz: f32, q: f32) -> Self {
        Self::design(rate, hz, |d| {
            let (alpha, k) = (d.alpha(q), 1.0 + d.cos);
            ([k / 2.0, -k, k / 2.0], d.poles(alpha))
        })
    }

    pub fn low_pass(rate: f32, hz: f32, q: f32) -> Self {
        Self::design(rate, hz, |d| {
            let (alpha, k) = (d.alpha(q), 1.0 - d.cos);
            ([k / 2.0, k, k / 2.0], d.poles(alpha))
        })
    }

    pub fn notch(rate: f32, hz: f32, q: f32) -> Self {
        Self::design(rate, hz, |d| {
            let alpha = d.alpha(q);
            ([1.0, -2.0 * d.cos, 1.0], d.poles(alpha))
        })
    }

    pub fn peaking(rate: f32, hz: f32, q: f32, gain_db: f32) -> Self {
        let g = shelf_gain(gain_db);
        Self::design(rate, hz, |d| {
            let alpha = d.alpha(q);
            (
                [1.0 + alpha * g, -2.0 * d.cos, 1.0 - alpha * g],
                d.poles(alpha / g),
            )
        })
    }

    /// Slope 1: as steep as a shelf can be without a bump.
    pub fn low_shelf(rate: f32, hz: f32, gain_db: f32) -> Self {
        Self::shelf(rate, hz, gain_db, 1.0)
    }

    /// Slope 1: as steep as a shelf can be without a bump.
    pub fn high_shelf(rate: f32, hz: f32, gain_db: f32) -> Self {
        Self::shelf(rate, hz, gain_db, -1.0)
    }

    /// The two shelves differ only in the sign of the cosine and of the middle coefficients.
    fn shelf(rate: f32, hz: f32, gain_db: f32, side: f64) -> Self {
        let g = shelf_gain(gain_db);
        Self::design(rate, hz, |d| {
            let cos = side * d.cos;
            // 2 sqrt(A) alpha, where alpha is sin / sqrt(2) at slope 1.
            let slope = SQRT_2 * g.sqrt() * d.sin;
            let (up, down) = (g + 1.0, g - 1.0);
            (
                [
                    g * (up - down * cos + slope),
                    side * 2.0 * g * (down - up * cos),
                    g * (up - down * cos - slope),
                ],
                [
                    up + down * cos + slope,
                    side * -2.0 * (down + up * cos),
                    up + down * cos - slope,
                ],
            )
        })
    }

    /// Normalises by `a[0]`.
    pub fn from_coeffs(b: [f64; 3], a: [f64; 3]) -> Self {
        Biquad {
            b: b.map(|c| c / a[0]),
            a: [a[1] / a[0], a[2] / a[0]],
            z: [0.0; 2],
        }
    }

    /// A frequency the rate cannot carry properly gives a filter that changes nothing.
    fn design(rate: f32, hz: f32, coeffs: impl Fn(&Design) -> ([f64; 3], [f64; 3])) -> Self {
        if hz >= 0.45 * rate {
            return Self::from_coeffs([1.0, 0.0, 0.0], [1.0, 0.0, 0.0]);
        }
        let (sin, cos) = (TAU * f64::from(hz) / f64::from(rate)).sin_cos();
        let (b, a) = coeffs(&Design { cos, sin });
        Self::from_coeffs(b, a)
    }

    pub fn process(&mut self, x: &mut [f32]) {
        let ([b0, b1, b2], [a1, a2]) = (self.b, self.a);
        let [mut z1, mut z2] = self.z;
        for s in x {
            let input = f64::from(*s);
            let y = b0 * input + z1;
            z1 = b1 * input - a1 * y + z2;
            z2 = b2 * input - a2 * y;
            *s = y as f32;
        }
        self.z = [z1, z2];
    }

    /// Forgets past input.
    pub fn reset(&mut self) {
        self.z = [0.0; 2];
    }

    /// Gain at `hz` when running at `rate`, floored at -120 dB.
    pub fn gain_db_at(&self, rate: f32, hz: f32) -> f32 {
        let w = TAU * f64::from(hz) / f64::from(rate);
        let power = |c0: f64, c1: f64, c2: f64| {
            let re = c0 + c1 * w.cos() + c2 * (2.0 * w).cos();
            let im = c1 * w.sin() + c2 * (2.0 * w).sin();
            re * re + im * im
        };
        let [b0, b1, b2] = self.b;
        power_to_db(power(b0, b1, b2) / power(1.0, self.a[0], self.a[1]))
    }
}

impl Design {
    fn alpha(&self, q: f32) -> f64 {
        self.sin / (2.0 * f64::from(q))
    }

    fn poles(&self, alpha: f64) -> [f64; 3] {
        [1.0 + alpha, -2.0 * self.cos, 1.0 - alpha]
    }
}

/// The cookbook's `A`: the square root of the gain, as an amplitude.
fn shelf_gain(gain_db: f32) -> f64 {
    10f64.powf(f64::from(gain_db) / 40.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::rms_db;
    use crate::synth::{sine, white_noise};

    const Q: f32 = std::f32::consts::FRAC_1_SQRT_2;

    #[track_caller]
    fn assert_gain(f: &Biquad, rate: f32, hz: f32, want: f32) {
        let got = f.gain_db_at(rate, hz);
        assert!((got - want).abs() < 0.1, "{hz} Hz: {got} dB, want {want}");
    }

    #[test]
    fn high_and_low_pass() {
        for rate in [16_000.0, 44_100.0, 48_000.0, 96_000.0] {
            let hp = Biquad::high_pass(rate, 1000.0, Q);
            assert_gain(&hp, rate, 1000.0, -3.01);
            assert_gain(&hp, rate, 6000.0, 0.0);
            // Butterworth, with the frequency axis bent by the bilinear transform.
            let bent = |hz: f32| (std::f32::consts::PI * hz / rate).tan();
            let want = |ratio: f32| -10.0 * (1.0 + ratio.powi(4)).log10();
            assert_gain(&hp, rate, 100.0, want(bent(1000.0) / bent(100.0)));
            assert_eq!(hp.gain_db_at(rate, 0.0), -120.0);

            let lp = Biquad::low_pass(rate, 1000.0, Q);
            assert_gain(&lp, rate, 1000.0, -3.01);
            assert_gain(&lp, rate, 100.0, 0.0);
            assert_gain(&lp, rate, 7000.0, want(bent(7000.0) / bent(1000.0)));
        }
        // Q sets the gain at the corner.
        assert_gain(
            &Biquad::high_pass(48_000.0, 100.0, 2.0),
            48_000.0,
            100.0,
            6.02,
        );
    }

    #[test]
    fn notch() {
        let f = Biquad::notch(48_000.0, 50.0, 30.0);
        assert!(f.gain_db_at(48_000.0, 50.0) < -80.0);
        assert_gain(&f, 48_000.0, 25.0, 0.0);
        assert_gain(&f, 48_000.0, 100.0, 0.0);
    }

    #[test]
    fn peaking() {
        for gain in [-12.0, 6.0] {
            let f = Biquad::peaking(48_000.0, 1000.0, 1.0, gain);
            assert_gain(&f, 48_000.0, 1000.0, gain);
            assert_gain(&f, 48_000.0, 20.0, 0.0);
            assert_gain(&f, 48_000.0, 20_000.0, 0.0);
        }
    }

    #[test]
    fn shelves() {
        for gain in [-9.0, 4.0] {
            let low = Biquad::low_shelf(48_000.0, 500.0, gain);
            assert_gain(&low, 48_000.0, 20.0, gain);
            assert_gain(&low, 48_000.0, 500.0, gain / 2.0);
            assert_gain(&low, 48_000.0, 15_000.0, 0.0);

            let high = Biquad::high_shelf(48_000.0, 2000.0, gain);
            assert_gain(&high, 48_000.0, 100.0, 0.0);
            assert_gain(&high, 48_000.0, 2000.0, gain / 2.0);
            assert_gain(&high, 48_000.0, 20_000.0, gain);
        }
    }

    #[test]
    fn processing_matches_the_calculated_gain() {
        let filters = [
            Biquad::high_pass(48_000.0, 300.0, Q),
            Biquad::low_pass(48_000.0, 300.0, Q),
            Biquad::peaking(48_000.0, 400.0, 1.0, 9.0),
            Biquad::low_shelf(48_000.0, 200.0, 6.0),
            Biquad::high_shelf(48_000.0, 200.0, -6.0),
        ];
        for mut f in filters {
            let mut x = sine(200.0, -20.0, 48_000, 1.0);
            f.process(&mut x);
            let measured = rms_db(&x[24_000..]) + 20.0;
            assert_gain(&f, 48_000.0, 200.0, measured);
        }
    }

    #[test]
    fn frequencies_out_of_reach_pass_through() {
        for mut f in [
            Biquad::low_pass(8_000.0, 3_600.0, Q),
            Biquad::high_pass(8_000.0, 9_000.0, Q),
            Biquad::notch(8_000.0, 4_000.0, Q),
            Biquad::peaking(16_000.0, 9_000.0, 1.0, 6.0),
            Biquad::high_shelf(16_000.0, 9_000.0, 6.0),
        ] {
            let x = white_noise(-20.0, 8_000, 0.1, 1);
            let mut y = x.clone();
            f.process(&mut y);
            assert_eq!(x, y);
        }
    }

    #[test]
    fn block_size_and_reset_do_not_change_the_output() {
        let x = white_noise(-20.0, 48_000, 0.1, 1);
        let mut f = Biquad::high_pass(48_000.0, 80.0, Q);
        let mut whole = x.clone();
        f.process(&mut whole);
        f.reset();
        let mut parts = x;
        parts.chunks_mut(7).for_each(|c| f.process(c));
        assert_eq!(whole, parts);
    }

    #[test]
    fn coefficients_are_normalised() {
        let f = Biquad::from_coeffs([2.0, 0.0, 0.0], [4.0, 0.0, 0.0]);
        assert_gain(&f, 48_000.0, 1000.0, -6.02);
    }
}
