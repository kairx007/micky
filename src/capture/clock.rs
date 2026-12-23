//! Measuring a mic's real sample rate. Two mics at "48 kHz" run up to about 100 ppm apart.

use crate::types::{ClockFit, TimeMark};

const MIN_MARKS: usize = 100;
const MIN_SPAN_NS: f64 = 5e9;
const MAX_ERROR_PPM: f64 = 1000.0;

/// Fits a line through (host time, frame): its slope is the true rate and its time at frame 0 is
/// the start. With too little or implausible data the nominal rate is returned as not `reliable`.
pub fn fit_clock(marks: &[TimeMark], nominal_hz: u32) -> ClockFit {
    let nominal = f64::from(nominal_hz);
    let Some(first) = marks.first() else {
        return ClockFit {
            start_ns: 0,
            rate_hz: nominal,
            reliable: false,
        };
    };
    // Relative to the first mark, so that f64 keeps full precision.
    let time = |m: &TimeMark| m.host_ns as f64 - first.host_ns as f64;
    let frame = |m: &TimeMark| m.frame as f64 - first.frame as f64;

    let n = marks.len() as f64;
    let mean_t = marks.iter().map(time).sum::<f64>() / n;
    let mean_f = marks.iter().map(frame).sum::<f64>() / n;
    let (mut var_t, mut cov) = (0.0, 0.0);
    for m in marks {
        let dt = time(m) - mean_t;
        var_t += dt * dt;
        cov += dt * (frame(m) - mean_f);
    }
    let rate = cov / var_t * 1e9;
    let span = marks.last().map_or(0.0, time);

    let reliable = marks.len() >= MIN_MARKS
        && span >= MIN_SPAN_NS
        && ((rate / nominal - 1.0) * 1e6).abs() <= MAX_ERROR_PPM;
    let (rate_hz, first_mark_ns) = if reliable {
        (rate, mean_t - mean_f / rate * 1e9)
    } else {
        (nominal, 0.0)
    };
    // From the first mark back to frame 0, which differs when the first blocks were dropped.
    let to_frame_0 = first.frame as f64 / rate_hz * 1e9;
    let shift = (first_mark_ns - to_frame_0).round() as i64;
    ClockFit {
        start_ns: first.host_ns.saturating_add_signed(shift),
        rate_hz,
        reliable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: u64 = 987_654_321_000_000;

    /// Marks every 512 frames, with uniform jitter of ± `jitter_ns`.
    fn marks(secs: f64, rate: f64, jitter_ns: f64) -> Vec<TimeMark> {
        let count = (secs * rate / 512.0) as usize;
        let jitter = crate::synth::white_noise(-20.0, count as u32, 1.0, 5);
        let peak = jitter.iter().fold(0f32, |m, s| m.max(s.abs()));
        (0..count)
            .map(|i| {
                let at = i as f64 * 512.0 / rate * 1e9 + f64::from(jitter[i] / peak) * jitter_ns;
                TimeMark {
                    frame: i as u64 * 512,
                    len: 512,
                    host_ns: START.saturating_add_signed(at.round() as i64),
                }
            })
            .collect()
    }

    fn ppm(fit: &ClockFit, nominal: f64) -> f64 {
        (fit.rate_hz / nominal - 1.0) * 1e6
    }

    #[test]
    fn recovers_drift_through_jitter() {
        for nominal in [16_000.0, 44_100.0, 48_000.0] {
            for error in [80.0, -80.0, 0.0] {
                let m = marks(15.0, nominal * (1.0 + error * 1e-6), 50_000.0);
                let fit = fit_clock(&m, nominal as u32);
                assert!(fit.reliable);
                assert!((ppm(&fit, nominal) - error).abs() < 5.0, "{fit:?}");
                let start_error = fit.start_ns as i64 - START as i64;
                assert!(start_error.abs() < 20_000, "{start_error} ns");
            }
        }
    }

    #[test]
    fn start_is_the_time_of_frame_0_even_if_its_block_was_dropped() {
        let all = marks(15.0, 48_000.0, 0.0);
        for kept in [&all[100..], &all[100..110]] {
            let fit = fit_clock(kept, 48_000);
            assert!((fit.start_ns as i64 - START as i64).abs() < 1_000);
        }
    }

    #[test]
    fn falls_back_to_the_nominal_rate() {
        let too_short = marks(4.9, 48_004.0, 0.0);
        let too_few = marks(15.0, 48_004.0, 0.0)[..99].to_vec();
        let implausible = marks(15.0, 48_100.0, 0.0);
        let one = marks(15.0, 48_000.0, 0.0)[..1].to_vec();
        for m in [too_short, too_few, implausible, one] {
            let fit = fit_clock(&m, 48_000);
            assert_eq!(
                (fit.rate_hz, fit.reliable, fit.start_ns),
                (48_000.0, false, m[0].host_ns)
            );
        }
        let none = fit_clock(&[], 44_100);
        assert_eq!((none.rate_hz, none.reliable), (44_100.0, false));
    }
}
