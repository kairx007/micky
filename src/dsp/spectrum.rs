//! Averaged power spectra and third-octave bands.

use std::f64::consts::PI;
use std::sync::Arc;

use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};

use crate::dsp::{DB_FLOOR, finite, power_to_db};
use crate::types::Spectrum;

/// Third-octave centres as they are usually written.
const NOMINAL_HZ: [f32; 27] = [
    50.0, 63.0, 80.0, 100.0, 125.0, 160.0, 200.0, 250.0, 315.0, 400.0, 500.0, 630.0, 800.0, 1000.0,
    1250.0, 1600.0, 2000.0, 2500.0, 3150.0, 4000.0, 5000.0, 6300.0, 8000.0, 10_000.0, 12_500.0,
    16_000.0, 20_000.0,
];
/// Position of 1000 Hz in `NOMINAL_HZ`.
const KILOHERTZ: i32 = 13;

const ATTACK_SECS: f64 = 0.150;
const RELEASE_SECS: f64 = 0.400;

/// One-sided: the bins add up to the mean power of the signal.
#[derive(Clone, Debug, PartialEq)]
pub struct PowerSpectrum {
    pub bin_hz: f32,
    pub power: Vec<f64>,
}

/// Averages Hann windows of `nfft` samples with 50% overlap. Shorter input is padded with zeros
/// and scaled for its real length.
pub fn power_spectrum(x: &[f32], rate: u32, nfft: usize) -> PowerSpectrum {
    let nfft = nfft.max(2);
    let mut frame = FftFrame::new(nfft, x.len().clamp(1, nfft));
    let mut power = vec![0.0; nfft / 2 + 1];
    let mut count = 0;
    let mut start = 0;
    while start + frame.window.len() <= x.len() {
        frame.add_power(x[start..].iter().copied(), &mut power);
        count += 1;
        start += nfft / 2;
    }
    power.iter_mut().for_each(|p| *p /= f64::from(count.max(1)));
    PowerSpectrum {
        bin_hz: rate as f32 / nfft as f32,
        power,
    }
}

/// An FFT size fine enough for the lowest bands: 8192 at 48 kHz.
pub fn band_nfft(rate: u32) -> usize {
    next_power_of_two(rate, 0.17)
}

/// The next power of two at or above `rate * secs`.
pub fn next_power_of_two(rate: u32, secs: f64) -> usize {
    ((f64::from(rate) * secs).ceil() as usize).next_power_of_two()
}

/// Levels of the bands from 50 Hz to 20 kHz that fit below half the rate.
pub fn third_octave_bands(ps: &PowerSpectrum, rate: u32) -> Spectrum {
    let bands = Bands::new(rate, f64::from(ps.bin_hz));
    let mut power = vec![0.0; bands.0.len()];
    bands.sum(&ps.power, &mut power);
    Spectrum {
        centers_hz: centers(rate),
        levels_db: power.into_iter().map(power_to_db).collect(),
    }
}

/// The centres used at this rate.
pub fn centers(rate: u32) -> Vec<f32> {
    let nyquist = f64::from(rate) / 2.0;
    let fits = |(i, _): &(usize, f32)| band_edges(*i).1 <= nyquist;
    let all = NOMINAL_HZ.into_iter().enumerate();
    all.take_while(fits).map(|(_, hz)| hz).collect()
}

/// Edges come from the exact centres, 1000 Hz x 2^(n/3), so that neighbours share an edge. The
/// rounded nominal centres would leave gaps that a tone can fall into, for example at 1414 Hz.
fn band_edges(index: usize) -> (f64, f64) {
    let steps = f64::from(index as i32 - KILOHERTZ);
    let edge = |offset: f64| 1000.0 * ((steps + offset) / 3.0).exp2();
    (edge(-0.5), edge(0.5))
}

/// Per band: the first bin and the share of it and each following bin that lies in the band.
struct Bands(Vec<(usize, Vec<f64>)>);

impl Bands {
    fn new(rate: u32, bin_hz: f64) -> Self {
        let band = |i| {
            // Bin k covers k - 0.5 to k + 0.5.
            let (low, high) = band_edges(i);
            let (low, high) = (low / bin_hz + 0.5, high / bin_hz + 0.5);
            let first = low as usize;
            let shares = (first..=high as usize)
                .map(|k| (high.min(k as f64 + 1.0) - low.max(k as f64)).max(0.0))
                .collect();
            (first, shares)
        };
        Bands((0..centers(rate).len()).map(band).collect())
    }

    fn sum(&self, power: &[f64], out: &mut [f64]) {
        for ((first, shares), out) in self.0.iter().zip(out) {
            let bins = power.get(*first..).unwrap_or(&[]);
            *out = bins.iter().zip(shares).map(|(p, share)| p * share).sum();
        }
    }
}

/// One windowed FFT with everything it needs allocated up front.
struct FftFrame {
    fft: Arc<dyn Fft<f64>>,
    window: Vec<f64>,
    buffer: Vec<Complex<f64>>,
    scratch: Vec<Complex<f64>>,
    scale: f64,
}

impl FftFrame {
    /// `len` samples are windowed and padded to `nfft`.
    fn new(nfft: usize, len: usize) -> Self {
        let fft = FftPlanner::new().plan_fft_forward(nfft);
        // Hann, sampled between its zeros so that even one sample has a weight.
        let window: Vec<f64> = (0..len)
            .map(|i| (PI * (i as f64 + 0.5) / len as f64).sin().powi(2))
            .collect();
        let energy: f64 = window.iter().map(|w| w * w).sum();
        FftFrame {
            scratch: vec![Complex::default(); fft.get_inplace_scratch_len()],
            fft,
            buffer: vec![Complex::default(); nfft],
            scale: 1.0 / (nfft as f64 * energy),
            window,
        }
    }

    /// Adds the one-sided power of each bin to `out`.
    fn add_power(&mut self, x: impl Iterator<Item = f32>, out: &mut [f64]) {
        self.buffer.fill(Complex::default());
        for ((slot, s), w) in self.buffer.iter_mut().zip(x).zip(&self.window) {
            slot.re = finite(s) * w;
        }
        self.fft
            .process_with_scratch(&mut self.buffer, &mut self.scratch);
        let nfft = self.buffer.len();
        for (k, (out, bin)) in out.iter_mut().zip(&self.buffer).enumerate() {
            // Every bin but DC and Nyquist stands for a negative frequency as well.
            let sides = if k == 0 || 2 * k == nfft { 1.0 } else { 2.0 };
            *out += bin.norm_sqr() * sides * self.scale;
        }
    }
}

/// Smoothed bands for display. The lowest ones are coarse, because the FFT is kept short.
pub struct LiveSpectrum {
    frame: FftFrame,
    bands: Bands,
    /// The last `nfft` samples as a ring; `next` is the oldest.
    history: Vec<f32>,
    next: usize,
    until_hop: usize,
    started: bool,
    power: Vec<f64>,
    band_power: Vec<f64>,
    attack: f32,
    release: f32,
    current: Spectrum,
}

impl LiveSpectrum {
    pub fn new(rate: u32) -> Self {
        let nfft = if rate >= 44_100 { 4096 } else { 2048 };
        let centers_hz = centers(rate);
        let hop_secs = (nfft / 2) as f64 / f64::from(rate);
        let step = |secs: f64| (1.0 - (-hop_secs / secs).exp()) as f32;
        LiveSpectrum {
            frame: FftFrame::new(nfft, nfft),
            bands: Bands::new(rate, f64::from(rate) / nfft as f64),
            history: vec![0.0; nfft],
            next: 0,
            until_hop: nfft,
            started: false,
            power: vec![0.0; nfft / 2 + 1],
            band_power: vec![0.0; centers_hz.len()],
            attack: step(ATTACK_SECS),
            release: step(RELEASE_SECS),
            current: Spectrum {
                levels_db: vec![DB_FLOOR; centers_hz.len()],
                centers_hz,
            },
        }
    }

    pub fn push(&mut self, mut x: &[f32]) {
        while !x.is_empty() {
            let room = self.until_hop.min(self.history.len() - self.next);
            let (now, rest) = x.split_at(room.min(x.len()));
            self.history[self.next..self.next + now.len()].copy_from_slice(now);
            self.next = (self.next + now.len()) % self.history.len();
            self.until_hop -= now.len();
            if self.until_hop == 0 {
                self.until_hop = self.history.len() / 2;
                self.update();
            }
            x = rest;
        }
    }

    fn update(&mut self) {
        let (newer, older) = self.history.split_at(self.next);
        self.power.fill(0.0);
        let samples = older.iter().chain(newer).copied();
        self.frame.add_power(samples, &mut self.power);
        self.bands.sum(&self.power, &mut self.band_power);
        // Smoothed in dB, so a loud sound fades from the display as fast as a quiet one.
        for (level, power) in self.current.levels_db.iter_mut().zip(&self.band_power) {
            let target = power_to_db(*power);
            let step = match self.started {
                false => 1.0,
                true if target > *level => self.attack,
                true => self.release,
            };
            *level += step * (target - *level);
        }
        self.started = true;
    }

    /// All at the floor until the first full FFT frame has arrived.
    pub fn bands(&self) -> Spectrum {
        self.current.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::{db_to_power, mean_power, rms_db};
    use crate::synth::{sine, white_noise};

    const RATES: [u32; 5] = [8_000, 16_000, 44_100, 48_000, 96_000];

    fn bands(x: &[f32], rate: u32) -> Spectrum {
        third_octave_bands(&power_spectrum(x, rate, band_nfft(rate)), rate)
    }

    fn sum_db(levels: &[f32]) -> f32 {
        power_to_db(levels.iter().map(|l| db_to_power(*l)).sum())
    }

    #[test]
    fn bins_add_up_to_the_mean_power() {
        for rate in RATES {
            let x = white_noise(-20.0, rate, 3.0, 1);
            let ps = power_spectrum(&x, rate, band_nfft(rate));
            let total = power_to_db(ps.power.iter().sum());
            assert!((total + 20.0).abs() < 0.3, "{rate}: {total}");
        }
    }

    #[test]
    fn white_noise_bands_add_up_to_its_level() {
        for rate in RATES {
            let x = white_noise(-20.0, rate, 3.0, 1);
            let s = bands(&x, rate);
            // White noise is spread evenly up to half the rate; the bands cover part of that.
            let top = band_edges(s.centers_hz.len() - 1).1;
            let covered = (top - band_edges(0).0) / (f64::from(rate) / 2.0);
            let want = rms_db(&x) + power_to_db(covered);
            let got = sum_db(&s.levels_db);
            assert!((got - want).abs() < 0.3, "{rate}: {got}, want {want}");
        }
    }

    #[test]
    fn a_tone_lands_in_its_band() {
        for rate in RATES {
            let s = bands(&sine(1000.0, -20.0, rate, 2.0), rate);
            for (hz, level) in s.centers_hz.iter().zip(&s.levels_db) {
                if *hz == 1000.0 {
                    assert!((level + 20.0).abs() < 0.3, "{rate}: {level}");
                } else {
                    assert!(*level < -60.0, "{rate}: {hz} Hz at {level}");
                }
            }
        }
    }

    #[test]
    fn no_tone_falls_between_bands() {
        // 1414 Hz is outside both the 1250 and the 1600 band if nominal centres set the edges.
        for hz in [71.0, 177.0, 707.0, 1414.0, 5657.0, 11_314.0] {
            let s = bands(&sine(hz, -20.0, 48_000, 2.0), 48_000);
            let total = sum_db(&s.levels_db);
            assert!((total + 20.0).abs() < 0.3, "{hz} Hz: {total}");
        }
    }

    #[test]
    fn bands_stop_below_half_the_rate() {
        let top = |rate| *centers(rate).last().unwrap();
        assert_eq!(top(8_000), 3150.0);
        assert_eq!(top(16_000), 6300.0);
        assert_eq!(top(44_100), 16_000.0);
        assert_eq!(top(48_000), 20_000.0);
        assert_eq!(top(96_000), 20_000.0);
        assert_eq!(centers(48_000), NOMINAL_HZ);
        for (i, nominal) in NOMINAL_HZ.into_iter().enumerate() {
            let (low, high) = band_edges(i);
            let exact = (low * high).sqrt();
            assert!((exact / f64::from(nominal) - 1.0).abs() < 0.02, "{nominal}");
        }
    }

    #[test]
    fn short_input_is_scaled_for_its_real_length() {
        for len in [1, 2, 100, 3_000] {
            let x = &white_noise(-20.0, 48_000, 0.1, 1)[..len];
            let ps = power_spectrum(x, 48_000, 8192);
            assert_eq!(ps.power.len(), 4097);
            // Exactly the power of the windowed samples.
            let n = len as f64;
            let w = (0..len).map(|i| (PI * (i as f64 + 0.5) / n).sin().powi(2));
            let (mut signal, mut window) = (0.0, 0.0);
            for (s, w) in x.iter().zip(w) {
                signal += (f64::from(*s) * w).powi(2);
                window += w * w;
            }
            let total: f64 = ps.power.iter().sum();
            assert!((total / (signal / window) - 1.0).abs() < 1e-9);
        }
        let tone = sine(1000.0, -20.0, 48_000, 0.1);
        let total: f64 = power_spectrum(&tone, 48_000, 8192).power.iter().sum();
        assert!((total / mean_power(&tone) - 1.0).abs() < 0.01);
    }

    #[test]
    fn live_bands_do_not_depend_on_block_size() {
        for rate in [16_000, 48_000] {
            let mut x = white_noise(-20.0, rate, 0.7, 1);
            x.extend(white_noise(-50.0, rate, 0.3, 2));
            let mut whole = LiveSpectrum::new(rate);
            whole.push(&x);
            for size in [1, 441, 5_000] {
                let mut parts = LiveSpectrum::new(rate);
                x.chunks(size).for_each(|block| parts.push(block));
                assert_eq!(parts.bands(), whole.bands());
            }
        }
    }

    #[test]
    fn live_bands_show_the_right_level_at_every_rate() {
        for rate in RATES {
            let mut live = LiveSpectrum::new(rate);
            assert!(live.bands().levels_db.iter().all(|l| *l == DB_FLOOR));
            live.push(&sine(1000.0, -20.0, rate, 1.0));
            let s = live.bands();
            assert_eq!(s.centers_hz, centers(rate));
            let i = s.centers_hz.iter().position(|hz| *hz == 1000.0).unwrap();
            assert!((s.levels_db[i] + 20.0).abs() < 0.3, "{rate}: {s:?}");
        }
    }

    #[test]
    fn live_bands_rise_faster_than_they_fall() {
        // Time to cover 63% of a jump, in seconds.
        let time = |from: f32, to: f32| {
            let mut live = LiveSpectrum::new(48_000);
            let level = |live: &LiveSpectrum| live.bands().levels_db[KILOHERTZ as usize];
            live.push(&sine(1000.0, from, 48_000, 1.0));
            let goal = from + (to - from) * 0.632;
            let after = sine(1000.0, to, 48_000, 2.0);
            let blocks = after
                .chunks(480)
                .take_while(|block| {
                    live.push(block);
                    (level(&live) - goal) * (to - from).signum() < 0.0
                })
                .count();
            blocks as f64 * 0.01
        };
        let (rise, fall) = (time(-60.0, -20.0), time(-20.0, -60.0));
        // Within the 85 ms length of one FFT frame.
        assert!((ATTACK_SECS..ATTACK_SECS + 0.09).contains(&rise), "{rise}");
        assert!(
            (RELEASE_SECS..RELEASE_SECS + 0.09).contains(&fall),
            "{fall}"
        );
    }

    #[test]
    fn odd_inputs_are_safe() {
        for x in [
            vec![],
            vec![0.0; 100],
            vec![f32::NAN; 9_000],
            vec![f32::MAX; 9_000],
        ] {
            let mut live = LiveSpectrum::new(48_000);
            live.push(&x);
            for s in [bands(&x, 48_000), live.bands()] {
                assert!(s.levels_db.iter().all(|l| l.is_finite()), "{s:?}");
            }
        }
        assert_eq!(power_spectrum(&[], 48_000, 0).power, [0.0, 0.0]);
    }
}
