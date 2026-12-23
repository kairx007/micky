//! Lines up the recordings of several mics, which start at different times and run at slightly
//! different rates.

use std::ops::Range;

use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Async, FixedAsync, Resampler, SincInterpolationParameters, WindowFunction};
use rustfft::FftPlanner;
use rustfft::num_complex::Complex;

use crate::capture::clock::fit_clock;
use crate::error::{MickyError, Result};
use crate::optimiser::CHAIN_RATE;
use crate::types::Recording;

/// How far the times reported by two devices may be off.
const MAX_OFFSET: usize = CHAIN_RATE as usize / 10;
/// Below this likeness, 1 being the same signal, the times reported are the better guess.
const MIN_LIKENESS: f32 = 0.3;
/// Strong in speech, and passed by every mic.
const BAND_HZ: Range<f64> = 300.0..3000.0;

pub struct Aligned {
    /// At 48 kHz and equally long.
    pub tracks: Vec<Vec<f32>>,
    /// How much later than the reported times each mic turned out to be, compared with the first
    /// one that has any signal.
    pub offsets_ms: Vec<f32>,
}

/// `speech` says where in each recording somebody speaks, in its own samples.
pub fn align(recs: &[&Recording], speech: &[Range<usize>]) -> Result<Aligned> {
    let tracks = std::thread::scope(|scope| {
        let workers: Vec<_> = recs
            .iter()
            .map(|rec| scope.spawn(|| at_true_rate(rec)))
            .collect();
        let tracks = workers.into_iter().map(|w| {
            let failed = |_| MickyError::Other("lining up the recordings failed".into());
            w.join().map_err(failed)?
        });
        tracks.collect::<Result<Vec<_>>>()
    })?;

    let latest = tracks.iter().filter_map(|t| t.start_ns).max();
    let mut skips: Vec<i64> = tracks
        .iter()
        .map(|track| match (latest, track.start_ns) {
            (Some(latest), Some(start)) => {
                ((latest - start) as f64 * f64::from(CHAIN_RATE) / 1e9).round() as i64
            }
            // Never reported a time, so assume it started with the last.
            _ => 0,
        })
        .collect();
    let mut offsets = vec![0; tracks.len()];
    let first = tracks
        .iter()
        .position(|t| t.samples.iter().any(|s| *s != 0.0));
    if let Some(first) = first {
        let to_chain = f64::from(CHAIN_RATE) / f64::from(recs[first].sample_rate());
        let common = |i: usize| (i as f64 * to_chain) as i64 - skips[first];
        let part = common(speech[first].start)..common(speech[first].end);
        for (i, offset) in offsets.iter_mut().enumerate().skip(first + 1) {
            let len = |i: usize| tracks[i].samples.len() as i64 - skips[i];
            let start = part.start.max(0);
            let end = part.end.min(len(first)).min(len(i));
            if start >= end {
                continue;
            }
            let cut = |i: usize| {
                let at = |t: i64| (t + skips[i]) as usize;
                &tracks[i].samples[at(start)..at(end)]
            };
            let (delay, likeness) = delay(cut(first), cut(i));
            if likeness > MIN_LIKENESS {
                *offset = delay;
            }
        }
    }

    skips.iter_mut().zip(&offsets).for_each(|(s, o)| *s += o);
    // A mic that turned out to be early has nothing before its first sample.
    let earliest = skips.iter().copied().min().unwrap_or(0).min(0);
    let starts: Vec<usize> = skips.iter().map(|s| (s - earliest) as usize).collect();
    let lengths = tracks.iter().zip(&starts);
    let length = lengths
        .map(|(t, start)| t.samples.len().saturating_sub(*start))
        .min();
    let length = length.unwrap_or(0);
    let cut = |(track, start): (Track, usize)| {
        let samples = track.samples.get(start..start + length);
        samples.unwrap_or_default().to_vec()
    };
    Ok(Aligned {
        tracks: tracks.into_iter().zip(starts).map(cut).collect(),
        offsets_ms: offsets
            .iter()
            .map(|o| *o as f32 * 1000.0 / CHAIN_RATE as f32)
            .collect(),
    })
}

struct Track {
    samples: Vec<f32>,
    start_ns: Option<u64>,
}

/// Converts from the rate the mic really had, which also removes its drift.
fn at_true_rate(rec: &Recording) -> Result<Track> {
    let clock = fit_clock(&rec.marks, rec.sample_rate());
    let start_ns = (!rec.marks.is_empty()).then_some(clock.start_ns);
    let ratio = f64::from(CHAIN_RATE) / clock.rate_hz;
    let x = &rec.samples;
    if x.is_empty() || ratio == 1.0 {
        let samples = x.clone();
        return Ok(Track { samples, start_ns });
    }
    let failed = |e: &dyn std::fmt::Display| {
        MickyError::Other(format!("lining up the recordings failed: {e}"))
    };
    let sinc = SincInterpolationParameters::new(128, WindowFunction::BlackmanHarris2);
    let mut converter = Async::<f32>::new_sinc(ratio, 1.1, &sinc, 1024, 1, FixedAsync::Input)
        .map_err(|e| failed(&e))?;
    let input = InterleavedSlice::new(x, 1, x.len()).map_err(|e| failed(&e))?;
    let output = converter.process_all(&input, x.len(), None);
    let samples = output.map_err(|e| failed(&e))?.take_data();
    Ok(Track { samples, start_ns })
}

/// By how many samples `b` is later than `a`, and how alike they are then, from 0 to 1. Works for
/// a mic with reversed polarity too.
fn delay(a: &[f32], b: &[f32]) -> (i64, f32) {
    // The empty part keeps the end from being compared with the start.
    let size = (a.len().max(b.len()) + MAX_OFFSET).next_power_of_two();
    let mut planner = FftPlanner::new();
    let forward = planner.plan_fft_forward(size);
    let spectrum = |x: &[f32]| {
        let mut x: Vec<Complex<f32>> = x.iter().map(|s| Complex::new(*s, 0.0)).collect();
        x.resize(size, Complex::default());
        forward.process(&mut x);
        x
    };
    let (a, b) = (spectrum(a), spectrum(b));
    let bin = |hz: f64| (hz * size as f64 / f64::from(CHAIN_RATE)) as usize;
    let band = bin(BAND_HZ.start)..bin(BAND_HZ.end);
    let energy = |x: &[Complex<f32>]| {
        let powers = x[band.clone()].iter().map(|c| f64::from(c.norm_sqr()));
        powers.sum::<f64>()
    };
    let scale = (energy(&a) * energy(&b)).sqrt();
    if scale <= 0.0 {
        return (0, 0.0);
    }
    // Only positive frequencies are needed: the others would add the same real part again.
    let mut product = vec![Complex::default(); size];
    for k in band {
        product[k] = a[k].conj() * b[k];
    }
    planner.plan_fft_inverse(size).process(&mut product);
    let max = MAX_OFFSET as i64;
    let likeness = |delay: i64| {
        let at = delay.rem_euclid(size as i64) as usize;
        (f64::from(product[at].re) / scale).abs() as f32
    };
    (-max..=max)
        .map(|delay| (delay, likeness(delay)))
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .unwrap_or((0, 0.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::tests::mic;
    use crate::dsp::rms_db;
    use crate::synth::{mix, speech_like, white_noise};
    use crate::types::{MicInfo, StreamState, TimeMark, Transport};
    use std::f64::consts::TAU;

    const BOOT_NS: u64 = 987_654_321_000_000;

    /// Something like a voice at any moment, in seconds, so that no resampler is needed to record
    /// it at an odd rate. Its pitch and loudness never repeat.
    fn voice(t: f64) -> f32 {
        let phase = 130.0 * t + 4.0 * (0.7 * t).sin() + 1.5 * (2.3 * t).sin();
        let loudness = (0.55 + 0.45 * (TAU * 1.7 * t + 2.0 * (0.9 * t).sin()).sin()) * 0.05;
        let tones = (1..20).map(|n| (TAU * phase * f64::from(n) + f64::from(n * n)).sin());
        (tones.sum::<f64>() * loudness) as f32
    }

    /// A mic that starts `start` seconds after the first, with a true rate off by `ppm`. `late` is
    /// a delay in the device that its times do not show.
    fn record(rate: u32, start: f64, ppm: f64, late: f64, seed: u64) -> Recording {
        const SECS: f64 = 12.0;
        let true_rate = f64::from(rate) * (1.0 + ppm * 1e-6);
        let len = (SECS * true_rate) as usize;
        let clean = (0..len).map(|i| voice(start - late + i as f64 / true_rate));
        let clean: Vec<f32> = clean.collect();
        let noise = white_noise(-50.0, rate, SECS as f32 + 0.1, seed);
        let mark = |i: usize| TimeMark {
            frame: i as u64 * 512,
            len: 512,
            host_ns: BOOT_NS + ((start + i as f64 * 512.0 / true_rate) * 1e9) as u64,
        };
        Recording {
            mic: MicInfo {
                sample_rate: rate,
                ..mic("m", "M", Transport::Usb)
            },
            samples: mix(&[&clean, &noise])[..len].to_vec(),
            marks: (0..len / 512).map(mark).collect(),
            dropped_frames: 0,
            state: StreamState::Running,
        }
    }

    fn run(recs: &[Recording]) -> Aligned {
        let speech: Vec<_> = recs
            .iter()
            .map(|r| r.samples.len() / 5..r.samples.len())
            .collect();
        let aligned = align(&recs.iter().collect::<Vec<_>>(), &speech).unwrap();
        assert!(
            aligned
                .tracks
                .iter()
                .all(|t| t.len() == aligned.tracks[0].len())
        );
        aligned
    }

    /// The delay between two tracks around a moment, found by trying all of them.
    fn delay_at(tracks: &[Vec<f32>], at: usize) -> i64 {
        let product = |delay: i64| -> f64 {
            let other = |i: usize| tracks[1][(i as i64 + delay) as usize];
            let sum = (at..at + 24_000).map(|i| f64::from(tracks[0][i] * other(i)));
            sum.sum()
        };
        let best = (-300..=300).max_by(|a, b| product(*a).total_cmp(&product(*b)));
        best.unwrap()
    }

    fn assert_together(aligned: &Aligned, tolerance: i64) {
        let len = aligned.tracks[0].len();
        assert!(len > 11 * 48_000, "{len}");
        for at in [500, len / 2, len - 24_500] {
            let delay = delay_at(&aligned.tracks, at);
            assert!(delay.abs() <= tolerance, "{delay} samples at {at}");
        }
    }

    #[test]
    fn drift_and_different_starts_are_removed() {
        for rate in [48_000, 44_100, 16_000] {
            // Half a millisecond is 24 samples. The second mic is 37 ms late, then early.
            for start in [0.037, -0.037] {
                let first = record(48_000, 0.1, 0.0, 0.0, 1);
                let second = record(rate, 0.1 + start, 80.0, 0.0, 2);
                let aligned = run(&[first, second]);
                assert_together(&aligned, 4);
                assert!(aligned.offsets_ms[1].abs() < 0.1);
            }
        }
    }

    #[test]
    fn delays_that_the_times_do_not_show_are_found() {
        for late in [0.037, -0.037, 0.095] {
            let first = record(48_000, 0.1, 0.0, 0.0, 1);
            let mut second = record(48_000, 0.12, 80.0, late, 2);
            // Some mics have their polarity reversed.
            second.samples.iter_mut().for_each(|s| *s = -*s);
            let mut aligned = run(&[first, second]);
            aligned.tracks[1].iter_mut().for_each(|s| *s = -*s);
            assert_together(&aligned, 4);
            let error = f64::from(aligned.offsets_ms[1]) - late * 1000.0;
            assert!(error.abs() < 0.1, "{error} ms");
        }
    }

    #[test]
    fn unrelated_signals_keep_the_reported_times() {
        let first = record(48_000, 0.0, 0.0, 0.0, 1);
        for seed in 1..4 {
            let mut other = record(48_000, 0.05, 0.0, 0.0, 2);
            other.samples = speech_like(-25.0, 48_000, 12.0, seed);
            let kept = other.samples.clone();
            let aligned = run(&[first.clone(), other]);
            assert_eq!(aligned.offsets_ms, [0.0, 0.0]);
            // 50 ms of the first are cut, nothing of the other.
            let len = aligned.tracks[0].len();
            assert!((len as i64 - (12 * 48_000 - 2_400)).abs() <= 1);
            let error = |shift: usize| {
                let pairs = aligned.tracks[1][1_000..9_000]
                    .iter()
                    .zip(&kept[1_000 + shift - 1..]);
                rms_db(&pairs.map(|(a, b)| a - b).collect::<Vec<_>>())
            };
            // The converter places a track to the sample, not to a fraction of one.
            let error = (0..3).map(error).fold(0f32, f32::min);
            assert!(error < -65.0, "{error} dB");
        }
    }

    #[test]
    fn silent_empty_and_missing_recordings_are_safe() {
        let good = || record(48_000, 0.0, 0.0, 0.0, 1);
        let silent = || {
            let mut rec = record(48_000, 0.0, 0.0, 0.0, 1);
            rec.samples.fill(0.0);
            rec
        };
        // A silent one must not keep the others from being compared.
        let aligned = run(&[silent(), good(), record(48_000, 0.0, 0.0, 0.02, 2)]);
        assert!((aligned.offsets_ms[2] - 20.0).abs() < 0.1);

        let mut no_marks = good();
        no_marks.marks.clear();
        let aligned = run(&[good(), no_marks]);
        assert_together(&aligned, 1);

        let mut empty = good();
        empty.samples.clear();
        assert!(run(&[good(), empty]).tracks.iter().all(Vec::is_empty));
        assert!(align(&[], &[]).unwrap().tracks.is_empty());
    }
}
