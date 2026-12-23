//! Compressor, loudness leveller and peak limiter.

use std::collections::VecDeque;

use crate::dsp::loudness::LoudnessMeter;
use crate::dsp::{db_to_amp, power_to_db};
use crate::optimiser::{CHAIN_RATE, Stage};

/// Share of the way to its goal that a one-pole filter goes in one sample.
fn step(ms: f32) -> f64 {
    1.0 - (-1000.0 / (f64::from(ms) * f64::from(CHAIN_RATE))).exp()
}

/// Brings loud syllables closer to the quiet ones. It only turns down; the leveller makes up for
/// that.
pub struct Compressor {
    threshold_db: f32,
    /// dB of reduction for each dB over the threshold.
    slope: f32,
    detector: f64,
    attack: f64,
    release: f64,
    power: f64,
    reduction_db: f64,
}

impl Compressor {
    const DETECTOR_MS: f32 = 10.0;
    const KNEE_DB: f32 = 6.0;

    /// The threshold is an RMS level.
    pub fn new(threshold_db: f32, ratio: f32, attack_ms: f32, release_ms: f32) -> Self {
        Compressor {
            threshold_db,
            slope: 1.0 - 1.0 / ratio.max(1.0),
            detector: step(Self::DETECTOR_MS),
            attack: step(attack_ms),
            release: step(release_ms),
            power: 0.0,
            reduction_db: 0.0,
        }
    }

    fn wanted_reduction_db(&self, level_db: f32) -> f32 {
        let over = level_db - self.threshold_db;
        // Within the knee the curve bends from no reduction to the full slope.
        let into_knee = (over + Self::KNEE_DB / 2.0).clamp(0.0, Self::KNEE_DB);
        let past_knee = (over - Self::KNEE_DB / 2.0).max(0.0);
        self.slope * (into_knee.powi(2) / (2.0 * Self::KNEE_DB) + past_knee)
    }
}

impl Stage for Compressor {
    fn process(&mut self, x: &mut [f32]) {
        for s in x {
            self.power += self.detector * (f64::from(*s).powi(2) - self.power);
            let wanted = f64::from(self.wanted_reduction_db(power_to_db(self.power)));
            let speed = match wanted > self.reduction_db {
                true => self.attack,
                false => self.release,
            };
            self.reduction_db += speed * (wanted - self.reduction_db);
            *s *= db_to_amp(-self.reduction_db as f32);
        }
    }
}

/// Slowly brings speech to one loudness, as a listener would with the volume knob.
pub struct Leveller {
    target_lufs: f32,
    max_boost_db: f32,
    max_cut_db: f32,
    meter: LoudnessMeter,
    /// Samples since the gain was last decided.
    since: usize,
    gain_db: f32,
    /// The gain moves from the first to the second within one period.
    ramp: (f32, f32),
}

impl Leveller {
    /// The meter has a new value this often.
    const PERIOD: usize = CHAIN_RATE as usize / 10;
    const RISE_DB: f32 = 3.0 / 10.0;
    const FALL_DB: f32 = 6.0 / 10.0;
    /// Anything below is a pause, and turning it up would only bring up the noise.
    const PAUSE_LUFS: f32 = -45.0;

    pub fn new(target_lufs: f32, max_boost_db: f32, max_cut_db: f32) -> Self {
        Leveller {
            target_lufs,
            max_boost_db,
            max_cut_db,
            meter: LoudnessMeter::new(CHAIN_RATE),
            since: 0,
            gain_db: 0.0,
            ramp: (1.0, 1.0),
        }
    }

    fn decide(&mut self) {
        let loudness = self.meter.momentary_lufs();
        // The 400 ms value takes a while to notice a pause, so the newest 100 ms count as well.
        if loudness.min(self.meter.newest_lufs()) >= Self::PAUSE_LUFS {
            let wanted = (self.target_lufs - loudness).clamp(-self.max_cut_db, self.max_boost_db);
            let change = (wanted - self.gain_db).clamp(-Self::FALL_DB, Self::RISE_DB);
            self.gain_db += change;
        }
        self.ramp = (self.ramp.1, db_to_amp(self.gain_db));
    }
}

impl Stage for Leveller {
    fn process(&mut self, mut x: &mut [f32]) {
        while !x.is_empty() {
            let len = x.len().min(Self::PERIOD - self.since);
            let (now, rest) = x.split_at_mut(len);
            self.meter.push(now);
            let (from, to) = self.ramp;
            for (i, s) in now.iter_mut().enumerate() {
                let along = (self.since + i + 1) as f32 / Self::PERIOD as f32;
                *s *= from + (to - from) * along;
            }
            self.since += len;
            if self.since == Self::PERIOD {
                self.since = 0;
                self.decide();
            }
            x = rest;
        }
    }
}

/// Keeps every sample at or below a ceiling. It sees peaks coming, so it can turn down smoothly
/// before they arrive.
pub struct Limiter {
    ceiling: f32,
    release: f64,
    /// Index of the next sample.
    now: u64,
    /// The audio on its way through, as a ring.
    delayed: [f32; Self::LOOK_AHEAD],
    /// Gains still to be respected with their sample index, lowest first. A later one that is
    /// lower makes earlier ones pointless, so they are dropped.
    lowest: VecDeque<(u64, f64)>,
    held: f64,
    /// The last held gains, as a ring, and their sum.
    smooth: [f64; Self::LOOK_AHEAD],
    sum: f64,
}

impl Limiter {
    /// 5 ms.
    const LOOK_AHEAD: usize = CHAIN_RATE as usize / 200;
    const RELEASE_MS: f32 = 50.0;

    pub fn new(ceiling_db: f32) -> Self {
        Limiter {
            ceiling: db_to_amp(ceiling_db),
            release: step(Self::RELEASE_MS),
            now: 0,
            delayed: [0.0; Self::LOOK_AHEAD],
            lowest: VecDeque::with_capacity(Self::LOOK_AHEAD + 2),
            held: 1.0,
            smooth: [1.0; Self::LOOK_AHEAD],
            sum: Self::LOOK_AHEAD as f64,
        }
    }

    /// The gain for the sample that leaves the delay when `x` enters it.
    fn gain(&mut self, x: f32) -> f32 {
        let needed = f64::from(self.ceiling / x.abs().max(self.ceiling));
        while self.lowest.back().is_some_and(|(_, gain)| *gain >= needed) {
            self.lowest.pop_back();
        }
        self.lowest.push_back((self.now, needed));
        // The sample leaving now came in LOOK_AHEAD ago and still counts.
        if self.lowest[0].0 + (Self::LOOK_AHEAD as u64) < self.now {
            self.lowest.pop_front();
        }
        let lowest = self.lowest[0].1;
        self.held = lowest.min(self.held + self.release * (lowest - self.held));

        // Every gain in this average respects the sample leaving now, so the average does too.
        let slot = self.now as usize % Self::LOOK_AHEAD;
        self.sum += self.held - self.smooth[slot];
        self.smooth[slot] = self.held;
        if slot == 0 {
            // Rounding must not add up over a long take.
            self.sum = self.smooth.iter().sum();
        }
        (self.sum / Self::LOOK_AHEAD as f64) as f32
    }
}

impl Stage for Limiter {
    fn process(&mut self, x: &mut [f32]) {
        for s in x {
            let gain = self.gain(*s);
            let slot = self.now as usize % Self::LOOK_AHEAD;
            let out = std::mem::replace(&mut self.delayed[slot], *s) * gain;
            *s = out.clamp(-self.ceiling, self.ceiling);
            self.now += 1;
        }
    }

    fn latency(&self) -> usize {
        Self::LOOK_AHEAD
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::loudness::integrated_lufs;
    use crate::dsp::rms_db;
    use crate::optimiser::tests::{assert_any_block_size, run};
    use crate::synth::{silence, sine, speech_like, white_noise};

    const RATE: usize = CHAIN_RATE as usize;

    /// Reduction of a steady sine once settled.
    fn reduction_db(level_db: f32) -> f32 {
        let x = sine(1000.0, level_db, CHAIN_RATE, 2.0);
        let y = run(&mut Compressor::new(-24.0, 3.0, 8.0, 150.0), &x, 480);
        level_db - rms_db(&y[RATE..])
    }

    #[test]
    fn the_compressor_follows_its_curve() {
        for (level, want) in [
            (-12.0, 8.0),
            (-18.0, 4.0),
            // The knee: at the threshold a quarter of what 3 dB over would give without one.
            (-24.0, 0.5),
            (-27.5, 0.0),
            (-60.0, 0.0),
        ] {
            let got = reduction_db(level);
            assert!((got - want).abs() < 0.2, "{level} dB: {got}, want {want}");
        }
    }

    #[test]
    fn the_compressor_attacks_and_releases_in_time() {
        let x = [
            sine(1000.0, -12.0, CHAIN_RATE, 1.0),
            sine(1000.0, -40.0, CHAIN_RATE, 1.0),
        ]
        .concat();
        let y = run(&mut Compressor::new(-24.0, 3.0, 8.0, 150.0), &x, 480);
        // Over whole cycles, so the level is that of the sine.
        let gain = |ms: usize| {
            let part = ms * 48..(ms + 2) * 48;
            rms_db(&y[part.clone()]) - rms_db(&x[part])
        };
        assert!(
            gain(5) > -7.0 && gain(60) < -7.5,
            "{} {}",
            gain(5),
            gain(60)
        );
        // The release starts from 8 dB and has 1/e of it left after 150 ms.
        assert!(
            (gain(1000 + 150) + 8.0 / 2.72).abs() < 0.8,
            "{}",
            gain(1150)
        );
        assert!(gain(1900) > -0.1);
    }

    #[test]
    fn the_leveller_brings_speech_to_the_target() {
        for start in [-30.0, -14.0] {
            let x = speech_like(-20.0, CHAIN_RATE, 20.0, 1);
            let gain = db_to_amp(start - integrated_lufs(&x, CHAIN_RATE).unwrap());
            let x: Vec<f32> = x.iter().map(|s| s * gain).collect();
            let y = run(&mut Leveller::new(-18.0, 20.0, 20.0), &x, 480);
            let end = integrated_lufs(&y[10 * RATE..], CHAIN_RATE).unwrap();
            assert!((end + 18.0).abs() < 1.5, "from {start}: {end}");
        }
    }

    #[test]
    fn the_leveller_keeps_to_its_limits_and_speed() {
        let gains = |level| {
            let x = sine(997.0, level, CHAIN_RATE, 6.0);
            let y = run(&mut Leveller::new(-16.0, 9.0, 6.0), &x, 480);
            [0.9, 1.9, 5.9].map(|at: f32| {
                let part = (at * 48_000.0) as usize..(at * 48_000.0) as usize + 4_800;
                rms_db(&y[part.clone()]) - rms_db(&x[part])
            })
        };
        let [one, two, end] = gains(-40.0);
        assert!(
            (two - one - 3.0).abs() < 0.1 && (end - 9.0).abs() < 0.05,
            "{one} {two} {end}"
        );
        let [one, _, end] = gains(-5.0);
        assert!(
            (-6.0..-4.5).contains(&one) && (end + 6.0).abs() < 0.05,
            "{one} {end}"
        );
    }

    #[test]
    fn the_leveller_leaves_pauses_alone() {
        let speech = speech_like(-30.0, CHAIN_RATE, 3.0, 1);
        for pause in [
            silence(CHAIN_RATE, 5.0),
            white_noise(-50.0, CHAIN_RATE, 5.0, 2),
        ] {
            let mut leveller = Leveller::new(-16.0, 20.0, 20.0);
            run(&mut leveller, &speech, 480);
            let before = leveller.gain_db;
            assert!(before > 5.0 && before < 13.0, "still rising: {before}");
            for block in pause.chunks(4_800) {
                run(&mut leveller, block, 480);
                assert!(leveller.gain_db <= before, "{} dB", leveller.gain_db);
            }
        }
    }

    fn loud_signals() -> Vec<Vec<f32>> {
        let mut step = silence(CHAIN_RATE, 0.2);
        step[3_000..].fill(4.0);
        let mut impulses = sine(300.0, -12.0, CHAIN_RATE, 0.5);
        for i in [
            0, 1, 239, 240, 241, 5_000, 5_100, 5_239, 5_240, 9_000, 23_999,
        ] {
            impulses[i] = if i % 2 == 0 { 8.0 } else { -3.0 };
        }
        let noise = white_noise(-4.77, CHAIN_RATE, 1.0, 1);
        let louder = noise.iter().map(|s| s * 10.0).collect();
        vec![
            noise,
            louder,
            step,
            impulses,
            sine(80.0, 6.0, CHAIN_RATE, 1.0),
        ]
    }

    #[test]
    fn nothing_passes_the_ceiling() {
        for x in loud_signals() {
            let mut limiter = Limiter::new(-1.0);
            let y = run(&mut limiter, &x, 480);
            let peak = y.iter().fold(0f32, |p, s| p.max(s.abs()));
            assert!(peak <= db_to_amp(-1.0), "{peak}");
            assert!(peak > db_to_amp(-1.5), "turned down too far: {peak}");
        }
    }

    #[test]
    fn the_final_clamp_only_catches_rounding() {
        for x in loud_signals() {
            let mut limiter = Limiter::new(-1.0);
            let ceiling = limiter.ceiling;
            for (i, s) in x.iter().enumerate() {
                let gain = limiter.gain(*s);
                let slot = i % Limiter::LOOK_AHEAD;
                let out = std::mem::replace(&mut limiter.delayed[slot], *s) * gain;
                limiter.now += 1;
                assert!(out.abs() <= ceiling * 1.000_001, "{i}: {out}");
            }
        }
    }

    #[test]
    fn below_the_ceiling_only_the_delay_remains() {
        // Loud first, to see that it recovers completely.
        let x = [vec![5.0; 100], sine(500.0, -4.1, CHAIN_RATE, 2.0)].concat();
        let mut limiter = Limiter::new(-1.0);
        let y = run(&mut limiter, &x, 480);
        let delay = limiter.latency();
        assert_eq!(y[RATE + delay..], x[RATE..x.len() - delay]);

        let quiet = white_noise(-20.0, CHAIN_RATE, 0.5, 3);
        let y = run(&mut Limiter::new(-1.0), &quiet, 480);
        assert_eq!(y[..delay], [0.0; Limiter::LOOK_AHEAD]);
        assert_eq!(y[delay..], quiet[..quiet.len() - delay]);
    }

    #[test]
    fn block_size_does_not_matter() {
        let x = speech_like(-12.0, CHAIN_RATE, 1.0, 1);
        assert_any_block_size(|| Compressor::new(-24.0, 3.0, 8.0, 150.0), &x);
        assert_any_block_size(|| Leveller::new(-16.0, 9.0, 9.0), &x);
        for x in loud_signals() {
            assert_any_block_size(|| Limiter::new(-1.0), &x);
        }
    }

    #[test]
    fn the_queue_never_grows() {
        // Ever higher needs of gain keep every entry.
        let x: Vec<f32> = (0..2_000).map(|i| 9.0 - i as f32 * 0.004).collect();
        let mut limiter = Limiter::new(-1.0);
        let capacity = limiter.lowest.capacity();
        run(&mut limiter, &x, 480);
        assert_eq!(limiter.lowest.capacity(), capacity);
    }
}
