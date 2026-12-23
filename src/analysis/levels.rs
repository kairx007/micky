//! Level, peak and clipping, live and for whole recordings.
//!
//! All times are counted in samples, so results depend neither on block size nor on the clock.

use std::collections::VecDeque;

use crate::dsp::{amp_to_db, db_to_amp, finite, power_to_db};
use crate::types::LevelReading;

const RMS_SECS: f64 = 0.3;
const PEAK_SECS: f64 = 0.1;
const HOLD_SECS: f64 = 1.5;
const HOLD_FALL_DB_PER_SEC: f32 = 20.0;
const CLIP_LATCH_SECS: f64 = 2.0;
/// Samples this close to full scale count towards clipping.
const CLIP_LEVEL: f32 = 0.99;
/// Consecutive samples of one sign that make a clipping event.
const CLIP_RUN: usize = 3;

/// A live meter for one mic.
pub struct LevelMeter {
    rms_step: f64,
    power: f64,
    position: u64,
    peak_len: u64,
    /// Candidates for the recent peak: positions with ever smaller magnitudes, largest in front.
    peaks: VecDeque<(u64, f32)>,
    hold: f32,
    hold_age: u64,
    hold_len: u64,
    hold_fall: f32,
    clip_run: ClipRun,
    clip_left: u64,
    clip_latch: u64,
}

impl LevelMeter {
    pub fn new(rate: u32) -> Self {
        let samples = |secs: f64| (secs * f64::from(rate)).round() as u64;
        let peak_len = samples(PEAK_SECS).max(1);
        LevelMeter {
            rms_step: 1.0 - (-1.0 / (RMS_SECS * f64::from(rate))).exp(),
            power: 0.0,
            position: 0,
            peak_len,
            peaks: VecDeque::with_capacity(peak_len as usize + 1),
            hold: 0.0,
            hold_age: 0,
            hold_len: samples(HOLD_SECS),
            hold_fall: db_to_amp(-HOLD_FALL_DB_PER_SEC / rate as f32),
            clip_run: ClipRun::default(),
            clip_left: 0,
            clip_latch: samples(CLIP_LATCH_SECS),
        }
    }

    pub fn push(&mut self, x: &[f32]) {
        for s in x {
            let s = finite(*s) as f32;
            self.power += self.rms_step * (f64::from(s).powi(2) - self.power);
            self.push_peak(s.abs());
            self.clip_left = if self.clip_run.push(s) >= CLIP_RUN {
                self.clip_latch
            } else {
                self.clip_left.saturating_sub(1)
            };
        }
    }

    fn push_peak(&mut self, magnitude: f32) {
        while self.peaks.back().is_some_and(|(_, m)| *m <= magnitude) {
            self.peaks.pop_back();
        }
        self.peaks.push_back((self.position, magnitude));
        self.position += 1;
        if self.peaks[0].0 + self.peak_len < self.position {
            self.peaks.pop_front();
        }

        if magnitude >= self.hold {
            self.hold = magnitude;
            self.hold_age = 0;
        } else {
            self.hold_age += 1;
            if self.hold_age > self.hold_len {
                self.hold = (self.hold * self.hold_fall).max(self.peaks[0].1);
            }
        }
    }

    pub fn reading(&self) -> LevelReading {
        LevelReading {
            rms_db: power_to_db(self.power),
            peak_db: amp_to_db(self.peaks.front().map_or(0.0, |(_, m)| *m)),
            peak_hold_db: amp_to_db(self.hold),
            clipping: self.clip_left > 0,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClipReport {
    pub events: u32,
    pub clipped_samples: u64,
    /// Clipped samples as a percentage of all samples.
    pub pct: f32,
}

pub fn detect_clipping(x: &[f32]) -> ClipReport {
    let mut run = ClipRun::default();
    let (mut events, mut clipped_samples) = (0, 0);
    for s in x {
        let len = run.push(*s);
        if len == CLIP_RUN {
            events += 1;
            clipped_samples += CLIP_RUN as u64;
        } else if len > CLIP_RUN {
            clipped_samples += 1;
        }
    }
    ClipReport {
        events,
        clipped_samples,
        pct: (clipped_samples as f64 / x.len().max(1) as f64 * 100.0) as f32,
    }
}

/// The current run of samples at full scale with one sign.
#[derive(Clone, Debug, Default)]
struct ClipRun {
    len: usize,
    negative: bool,
}

impl ClipRun {
    /// Returns the length of the run including this sample, or 0.
    fn push(&mut self, s: f32) -> usize {
        let negative = s < 0.0;
        self.len = match s.is_finite() && s.abs() >= CLIP_LEVEL {
            false => 0,
            true if negative == self.negative => self.len + 1,
            true => 1,
        };
        self.negative = negative;
        self.len
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::DB_FLOOR;
    use crate::synth::{sine, white_noise};

    fn read(rate: u32, x: &[f32]) -> LevelReading {
        let mut m = LevelMeter::new(rate);
        m.push(x);
        m.reading()
    }

    #[test]
    fn a_sine_reads_its_level_and_peak() {
        for rate in [8_000, 16_000, 44_100, 48_000, 96_000] {
            let r = read(rate, &sine(997.0, -20.0, rate, 2.0));
            assert!((r.rms_db + 20.0).abs() < 0.2, "{rate}: {r:?}");
            assert!((r.peak_db + 17.0).abs() < 0.1, "{rate}: {r:?}");
            assert!((r.peak_hold_db + 17.0).abs() < 0.1, "{rate}: {r:?}");
            assert!(!r.clipping);
        }
    }

    #[test]
    fn block_size_does_not_matter() {
        // Loud, then quiet, so that hold, fall and latch are all in play at the end.
        let mut x = sine(300.0, 0.0, 48_000, 0.2);
        x.iter_mut().for_each(|s| *s = s.clamp(-1.0, 1.0));
        x.extend(white_noise(-40.0, 48_000, 1.7, 1));
        let expected = read(48_000, &x);
        assert!(expected.clipping && expected.peak_hold_db < 0.0);
        for size in [1, 480, 4096] {
            let mut m = LevelMeter::new(48_000);
            x.chunks(size).for_each(|block| m.push(block));
            let r = m.reading();
            assert!((r.rms_db - expected.rms_db).abs() < 0.01);
            assert!((r.peak_db - expected.peak_db).abs() < 0.01);
            assert!((r.peak_hold_db - expected.peak_hold_db).abs() < 0.01);
            assert_eq!(r.clipping, expected.clipping);
        }
    }

    #[test]
    fn peak_covers_the_last_100_ms() {
        let mut m = LevelMeter::new(48_000);
        m.push(&[0.5]);
        m.push(&[0.1; 4_799]);
        assert_eq!(m.reading().peak_db, amp_to_db(0.5));
        m.push(&[0.1]);
        assert_eq!(m.reading().peak_db, amp_to_db(0.1));
    }

    #[test]
    fn peak_hold_waits_then_falls_to_the_current_peak() {
        let mut m = LevelMeter::new(48_000);
        m.push(&[0.5]);
        let hold = |m: &LevelMeter| m.reading().peak_hold_db - amp_to_db(0.5);
        m.push(&vec![0.05; 72_000]); // 1.5 s
        assert_eq!(hold(&m), 0.0);
        m.push(&vec![0.05; 24_000]); // 0.5 s of falling at 20 dB/s
        assert!((hold(&m) + 10.0).abs() < 0.05, "{}", hold(&m));
        m.push(&vec![0.05; 48_000]);
        assert_eq!(m.reading().peak_hold_db, amp_to_db(0.05));
        m.push(&[0.4]);
        assert_eq!(m.reading().peak_hold_db, amp_to_db(0.4));
    }

    #[test]
    fn an_overdriven_sine_clips_and_a_hot_clean_one_does_not() {
        let mut x = sine(440.0, -3.0103 + 6.0, 48_000, 1.0);
        x.iter_mut().for_each(|s| *s = s.clamp(-1.0, 1.0));
        let report = detect_clipping(&x);
        // Both halves of every cycle are cut off, for two thirds of the time.
        assert!((878..=880).contains(&report.events), "{report:?}");
        assert!((60.0..70.0).contains(&report.pct), "{report:?}");
        assert!(read(48_000, &x).clipping);

        let clean: Vec<f32> = sine(440.0, -3.0103, 48_000, 1.0)
            .iter()
            .map(|s| s * 0.98)
            .collect();
        assert_eq!(detect_clipping(&clean), ClipReport::default());
        assert!(!read(48_000, &clean).clipping);
    }

    #[test]
    fn clipping_needs_three_in_a_row_of_one_sign() {
        let events = |x: &[f32]| detect_clipping(x).events;
        assert_eq!(events(&[1.0, 1.0, 0.0, 1.0, 1.0]), 0);
        assert_eq!(events(&[1.0, 1.0, -1.0, -1.0, 1.0]), 0);
        assert_eq!(events(&[0.99, 1.0, 1.2]), 1);
        assert_eq!(events(&[1.0, 1.0, 1.0, -1.0, -1.0, -1.0]), 2);
        let report = detect_clipping(&[0.0, -1.0, -1.0, -1.0, -1.0, 0.0, 0.0, 0.0]);
        assert_eq!((report.events, report.clipped_samples), (1, 4));
        assert_eq!(report.pct, 50.0);
    }

    #[test]
    fn a_run_across_two_pushes_counts_and_latches_for_2_s() {
        let mut m = LevelMeter::new(48_000);
        m.push(&[1.0, 1.0]);
        assert!(!m.reading().clipping);
        m.push(&[1.0]);
        assert!(m.reading().clipping);
        m.push(&vec![0.0; 95_999]);
        assert!(m.reading().clipping);
        m.push(&[0.0]);
        assert!(!m.reading().clipping);
    }

    #[test]
    fn readings_are_always_finite() {
        let silent = LevelMeter::new(48_000).reading();
        assert_eq!(silent.rms_db, DB_FLOOR);
        assert_eq!(silent.peak_db, DB_FLOOR);
        assert_eq!(silent.peak_hold_db, DB_FLOOR);
        for bad in [f32::NAN, f32::INFINITY, f32::MAX] {
            let r = read(8_000, &[bad, 0.1, bad, bad, bad]);
            for v in [r.rms_db, r.peak_db, r.peak_hold_db] {
                assert!(v.is_finite(), "{bad}: {r:?}");
            }
        }
        assert_eq!(detect_clipping(&[]).pct, 0.0);
        assert_eq!(detect_clipping(&[f32::NAN; 5]).events, 0);
    }
}
