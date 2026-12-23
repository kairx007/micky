//! Scoring mics and suggesting one.

use crate::types::{HumReport, MicInfo, MicMetrics, MicScore, Suggestion};

const SNR_POINTS: f32 = 40.0;
const BANDWIDTH_POINTS: f32 = 20.0;
const CLIPPING_POINTS: f32 = 15.0;
const LEVEL_POINTS: f32 = 15.0;
const HUM_POINTS: f32 = 10.0;
/// Totals this close say little about which mic is better.
const CLOSE_CALL_POINTS: f32 = 3.0;

/// `None` if the mic was silent or no speech was heard.
pub fn score(m: &MicMetrics) -> Option<MicScore> {
    let (false, Some(speech), Some(snr)) = (m.all_zero, m.speech_db, m.snr_db) else {
        return None;
    };
    // Full in the ideal range, falling off to both sides of it.
    let level = ramp(speech, -50.0, -30.0).min(ramp(speech, -6.0, -14.0));
    let parts = MicScore {
        total: 0.0,
        snr: SNR_POINTS * ramp(snr, 10.0, 40.0),
        bandwidth: BANDWIDTH_POINTS
            * m.high_hz.map_or(0.0, |hz| {
                ramp(hz.max(1.0).log2(), 3400f32.log2(), 12_000f32.log2())
            }),
        clipping: CLIPPING_POINTS * ramp(m.clip_pct, 0.1, 0.0),
        level: LEVEL_POINTS * level,
        hum: HUM_POINTS * below_voice(speech, &m.hum).map_or(1.0, |db| ramp(db, 20.0, 50.0)),
    };
    let total = parts.snr + parts.bandwidth + parts.clipping + parts.level + parts.hum;
    Some(MicScore {
        total: total.clamp(0.0, 100.0),
        ..parts
    })
}

/// 0 at `zero`, 1 at `full` and a straight line in between. `full` may be the smaller one.
fn ramp(x: f32, zero: f32, full: f32) -> f32 {
    ((x - zero) / (full - zero)).clamp(0.0, 1.0)
}

/// How far the hum is below the voice in dB, or `None` without hum.
fn below_voice(speech_db: f32, hum: &HumReport) -> Option<f32> {
    hum.present.then_some(speech_db - hum.level_db)
}

/// A mic that can be suggested.
struct Candidate<'a> {
    mic: &'a MicInfo,
    metrics: &'a MicMetrics,
    score: MicScore,
}

/// Picks the best real mic and says why in one plain sentence.
pub fn suggest(mics: &[(MicInfo, MicMetrics)]) -> Suggestion {
    let mut ranked: Vec<Candidate> = mics
        .iter()
        .filter(|(mic, _)| !mic.transport.is_virtual())
        .filter_map(|(mic, metrics)| {
            score(metrics).map(|score| Candidate {
                mic,
                metrics,
                score,
            })
        })
        .collect();
    // Stable, so equal mics keep their order and the pick does not flip between runs.
    ranked.sort_by(|a, b| b.score.total.total_cmp(&a.score.total));

    let (pick, close_call, mut reason) = match &ranked[..] {
        [] => {
            return Suggestion {
                pick: None,
                close_call: false,
                reason: why_none(mics),
            };
        }
        [only] => {
            let reason = format!("{} was the only mic with usable speech.", only.mic.name);
            (only, false, reason)
        }
        [first, second, ..] if first.score.total - second.score.total <= CLOSE_CALL_POINTS => {
            let (pick, other) = if second.snr() > first.snr() {
                (second, first)
            } else {
                (first, second)
            };
            (pick, true, close_reason(pick, other))
        }
        [first, second, ..] => (first, false, win_reason(first, second)),
    };
    if pick.is_gated() {
        reason += " Caution: it has a noise gate, which hides its background noise while nobody \
                   speaks, so compare by ear.";
    }
    if pick.metrics.clip_events > 0 {
        reason += " Caution: it clipped, so turn its input level down.";
    }
    if pick.metrics.dropped_frames > 0 {
        reason += " Caution: some of its audio was dropped, so run the test again to be sure.";
    }
    Suggestion {
        pick: Some(pick.mic.id.clone()),
        close_call,
        reason,
    }
}

impl Candidate<'_> {
    // Every candidate has a score, and only mics with speech get one.
    fn snr(&self) -> f32 {
        self.metrics.snr_db.unwrap_or(0.0)
    }

    /// Its speech-to-noise is then no proof of a quiet background.
    fn is_gated(&self) -> bool {
        self.metrics.has_noise_gate()
    }

    fn speech(&self) -> f32 {
        self.metrics.speech_db.unwrap_or(0.0)
    }
}

fn why_none(mics: &[(MicInfo, MicMetrics)]) -> String {
    let mut real = mics
        .iter()
        .filter(|(mic, _)| !mic.transport.is_virtual())
        .peekable();
    if mics.is_empty() {
        "No mic was tested.".into()
    } else if real.peek().is_none() {
        "Only virtual inputs were tested, and those are not suggested.".into()
    } else if real.all(|(_, m)| m.all_zero) {
        "No sound at all came from any mic.".into()
    } else {
        "No speech was heard on any mic.".into()
    }
}

fn close_reason(pick: &Candidate, other: &Candidate) -> String {
    let (a, b) = (&pick.mic.name, &other.mic.name);
    let (x, y) = (tenths(pick.snr()), tenths(other.snr()));
    let points = format!(
        "{} against {} points",
        tenths(pick.score.total),
        tenths(other.score.total)
    );
    if x > y && pick.is_gated() {
        format!(
            "Close call: {a} and {b} score almost the same ({points}). {a} has the higher \
             speech-to-noise reading ({x} dB against {y} dB)."
        )
    } else if x > y {
        format!(
            "Close call: {a} and {b} score almost the same, but {a} has less background noise \
             relative to your voice ({x} dB against {y} dB)."
        )
    } else if pick.is_gated() || other.is_gated() {
        format!("Close call: {a} and {b} score almost the same ({points}).")
    } else {
        format!(
            "Close call: {a} and {b} score almost the same ({points}), with equal background \
             noise relative to your voice."
        )
    }
}

/// Says how the first mic beats the second in one part of the score.
type Reason = fn(&Candidate, &Candidate) -> String;

/// Names the part in which the winner leads by the most points.
fn win_reason(pick: &Candidate, other: &Candidate) -> String {
    let (p, o) = (&pick.score, &other.score);
    let parts: [(f32, Reason); 5] = [
        (p.snr - o.snr, snr_reason),
        (p.bandwidth - o.bandwidth, bandwidth_reason),
        (p.clipping - o.clipping, clipping_reason),
        (p.level - o.level, level_reason),
        (p.hum - o.hum, hum_reason),
    ];
    // The first of equals, which is the one worth more points.
    let (_, reason) = parts
        .into_iter()
        .reduce(|best, part| if part.0 > best.0 { part } else { best })
        .expect("there are five parts");
    format!("{}: {}.", pick.mic.name, reason(pick, other))
}

fn snr_reason(pick: &Candidate, other: &Candidate) -> String {
    let (x, y) = (tenths(pick.snr()), tenths(other.snr()));
    if pick.is_gated() {
        return format!(
            "a higher speech-to-noise reading than {} ({x} dB against {y} dB)",
            other.mic.name
        );
    }
    format!(
        "{} dB less background noise relative to your voice than {} ({x} dB against {y} dB)",
        tenths(x - y),
        other.mic.name
    )
}

fn bandwidth_reason(pick: &Candidate, other: &Candidate) -> String {
    let top = |c: &Candidate| match c.metrics.high_hz {
        Some(hz) => format!("{} kHz", tenths(hz / 1000.0)),
        None => "nothing clear".into(),
    };
    format!(
        "hears more of the top of your voice than {} (up to {} against {})",
        other.mic.name,
        top(pick),
        top(other)
    )
}

fn clipping_reason(pick: &Candidate, other: &Candidate) -> String {
    let pct = |c: &Candidate| match c.metrics.clip_pct {
        0.0 => "none".into(),
        pct if pct < 0.001 => "under 0.001%".into(),
        pct => format!("{pct:.3}%"),
    };
    format!(
        "less clipping than {} ({} against {} of the recording)",
        other.mic.name,
        pct(pick),
        pct(other)
    )
}

fn level_reason(pick: &Candidate, other: &Candidate) -> String {
    format!(
        "a better speech level than {} ({} dBFS against {} dBFS)",
        other.mic.name,
        tenths(pick.speech()),
        tenths(other.speech())
    )
}

fn hum_reason(pick: &Candidate, other: &Candidate) -> String {
    let hum = |c: &Candidate| match below_voice(c.speech(), &c.metrics.hum) {
        Some(db) if db >= 0.0 => format!("{} dB below your voice", tenths(db)),
        Some(db) => format!("{} dB above your voice", tenths(-db)),
        None => "none".into(),
    };
    format!(
        "less mains hum than {} ({} against {})",
        other.mic.name,
        hum(pick),
        hum(other)
    )
}

/// Rounded to tenths; prints without a needless ".0" or "-0".
fn tenths(x: f32) -> f32 {
    (x * 10.0).round() / 10.0 + 0.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::tests::mic;
    use crate::types::{MicId, Spectrum, Transport};

    fn perfect() -> MicMetrics {
        let empty = Spectrum {
            centers_hz: vec![],
            levels_db: vec![],
        };
        MicMetrics {
            noise_db: -65.0,
            speech_db: Some(-20.0),
            snr_db: Some(45.0),
            peak_db: -6.0,
            clip_events: 0,
            clip_pct: 0.0,
            hum: HumReport {
                base_hz: 50.0,
                level_db: -120.0,
                present: false,
            },
            low_hz: Some(100.0),
            high_hz: Some(16_000.0),
            speech_spectrum: empty.clone(),
            noise_spectrum: empty,
            all_zero: false,
            dropped_frames: 0,
            zero_pct: 0.0,
        }
    }

    fn hum(level_db: f32) -> HumReport {
        HumReport {
            base_hz: 50.0,
            level_db,
            present: true,
        }
    }

    fn total(m: &MicMetrics) -> f32 {
        score(m).unwrap().total
    }

    fn snr(db: f32) -> MicMetrics {
        MicMetrics {
            snr_db: Some(db),
            ..perfect()
        }
    }

    /// Suggests between real mics called A, B, C...
    fn suggest_from(metrics: &[MicMetrics]) -> Suggestion {
        let mics: Vec<_> = metrics
            .iter()
            .zip(["A", "B", "C", "D"])
            .map(|(m, name)| (mic(name, name, Transport::Usb), m.clone()))
            .collect();
        suggest(&mics)
    }

    fn picked(name: &str) -> Option<MicId> {
        Some(MicId(name.into()))
    }

    #[test]
    fn points_add_up_to_100() {
        let s = score(&perfect()).unwrap();
        assert_eq!(s.total, 100.0);
        assert_eq!(
            [s.snr, s.bandwidth, s.clipping, s.level, s.hum],
            [40.0, 20.0, 15.0, 15.0, 10.0]
        );
    }

    #[test]
    fn each_part_runs_from_its_zero_to_its_full_value() {
        let part = |change: &dyn Fn(&mut MicMetrics), read: fn(MicScore) -> f32| {
            let mut m = perfect();
            change(&mut m);
            read(score(&m).unwrap())
        };
        for (db, want) in [(10.0, 0.0), (25.0, 20.0), (40.0, 40.0)] {
            assert_eq!(part(&|m| m.snr_db = Some(db), |s| s.snr), want);
        }
        for (hz, want) in [(3400.0, 0.0), (6387.488, 10.0), (12_000.0, 20.0)] {
            let got = part(&|m| m.high_hz = Some(hz), |s| s.bandwidth);
            assert!((got - want).abs() < 0.001, "{hz}: {got}");
        }
        assert_eq!(part(&|m| m.high_hz = None, |s| s.bandwidth), 0.0);
        for (pct, want) in [(0.0, 15.0), (0.05, 7.5), (0.1, 0.0)] {
            assert_eq!(part(&|m| m.clip_pct = pct, |s| s.clipping), want);
        }
        for (db, want) in [
            (-50.0, 0.0),
            (-40.0, 7.5),
            (-30.0, 15.0),
            (-14.0, 15.0),
            (-10.0, 7.5),
            (-6.0, 0.0),
        ] {
            assert_eq!(part(&|m| m.speech_db = Some(db), |s| s.level), want);
        }
        for (below, want) in [(20.0, 0.0), (35.0, 5.0), (50.0, 10.0)] {
            assert_eq!(part(&|m| m.hum = hum(-20.0 - below), |s| s.hum), want);
        }
    }

    #[test]
    fn mics_without_usable_speech_have_no_score() {
        let mut m = perfect();
        m.all_zero = true;
        assert_eq!(score(&m), None);
        let mut m = perfect();
        m.speech_db = None;
        m.snr_db = None;
        assert_eq!(score(&m), None);
    }

    #[test]
    fn extremes_stay_in_range_and_better_never_scores_worse() {
        // Every value from worst to best.
        let snrs = [0.0, 9.0, 10.0, 24.0, 40.0, 90.0];
        let tops = [None, Some(50.0), Some(3150.0), Some(8000.0), Some(20_000.0)];
        let clips = [100.0, 0.1, 0.03, 1e-6, 0.0];
        let speeches = [-120.0, -50.0, -41.0, -30.0, -14.0, -9.0, -6.0, 700.0];
        let hums = [hum(0.0), hum(-45.0), hum(-60.0), hum(-120.0), perfect().hum];
        let make = |[a, b, c, d, e]: [usize; 5]| MicMetrics {
            snr_db: Some(snrs[a]),
            high_hz: tops[b],
            clip_pct: clips[c],
            speech_db: Some(speeches[d]),
            hum: hums[e].clone(),
            ..perfect()
        };
        let sizes = [
            snrs.len(),
            tops.len(),
            clips.len(),
            speeches.len(),
            hums.len(),
        ];
        let count: usize = sizes.iter().product();
        for n in 0..count {
            let mut rest = n;
            let at = sizes.map(|size| {
                let i = rest % size;
                rest /= size;
                i
            });
            let here = total(&make(at));
            assert!((0.0..=100.0).contains(&here), "{at:?}: {here}");
            for part in 0..5 {
                // A speech level above the ideal range is meant to cost points.
                let too_loud = part == 3 && speeches[at[3]] >= -14.0;
                if at[part] + 1 < sizes[part] && !too_loud {
                    let mut better = at;
                    better[part] += 1;
                    let there = total(&make(better));
                    assert!(there >= here, "{at:?} {here} to {better:?} {there}");
                }
            }
        }
    }

    #[test]
    fn a_clear_winner_is_picked_in_any_order() {
        for (mics, name) in [([snr(20.0), snr(28.0)], "B"), ([snr(28.0), snr(20.0)], "A")] {
            let s = suggest_from(&mics);
            assert_eq!((s.pick, s.close_call), (picked(name), false));
        }
    }

    #[test]
    fn a_close_call_goes_to_the_better_snr() {
        // A has 2.2 points more from hum and level, B a slightly better SNR.
        let mut b = snr(31.0);
        b.speech_db = Some(-35.0);
        let a = snr(30.0);
        assert!((0.0..=3.0).contains(&(total(&a) - total(&b))));
        let s = suggest_from(&[a, b]);
        assert_eq!((s.pick, s.close_call), (picked("B"), true));
        assert_eq!(
            s.reason,
            "Close call: B and A score almost the same, but B has less background noise relative \
             to your voice (31 dB against 30 dB)."
        );

        let same = suggest_from(&[snr(30.0), snr(30.0)]);
        assert_eq!((same.pick, same.close_call), (picked("A"), true));
        assert!(same.reason.contains("almost the same"), "{}", same.reason);
        assert!(same.reason.contains("equal background noise"));
    }

    #[test]
    fn close_means_within_3_points() {
        // 1 dB of SNR is 4/3 points.
        assert!(suggest_from(&[snr(30.0), snr(27.8)]).close_call);
        assert!(!suggest_from(&[snr(30.0), snr(27.7)]).close_call);
    }

    #[test]
    fn one_usable_mic_wins_by_default() {
        let mut silent = perfect();
        silent.all_zero = true;
        let mut unheard = perfect();
        unheard.speech_db = None;
        unheard.snr_db = None;
        let s = suggest_from(&[silent, unheard, snr(5.0)]);
        assert_eq!((s.pick, s.close_call), (picked("C"), false));
        assert_eq!(s.reason, "C was the only mic with usable speech.");
    }

    #[test]
    fn virtual_mics_are_ignored() {
        let mics = [
            (mic("v", "Teams", Transport::Virtual), perfect()),
            (mic("u", "USB", Transport::Usb), snr(12.0)),
        ];
        assert_eq!(suggest(&mics).pick, picked("u"));
        let s = suggest(&mics[..1]);
        assert_eq!(s.pick, None);
        assert!(s.reason.contains("virtual"));
    }

    #[test]
    fn no_pick_says_why() {
        let mut silent = perfect();
        silent.all_zero = true;
        let mut unheard = perfect();
        unheard.speech_db = None;
        for (mics, why) in [
            (vec![], "No mic was tested."),
            (vec![silent.clone()], "No sound at all came from any mic."),
            (vec![silent, unheard], "No speech was heard on any mic."),
        ] {
            let s = suggest_from(&mics);
            assert_eq!((s.pick, s.close_call), (None, false));
            assert_eq!(s.reason, why);
        }
    }

    #[test]
    fn the_reason_names_the_part_with_the_biggest_lead() {
        let worse = |change: &dyn Fn(&mut MicMetrics)| {
            let mut m = perfect();
            // A small lead in SNR that must not be the one named.
            m.snr_db = Some(39.0);
            change(&mut m);
            suggest_from(&[perfect(), m]).reason
        };
        assert_eq!(
            suggest_from(&[snr(32.04), snr(24.0)]).reason,
            "A: 8 dB less background noise relative to your voice than B (32 dB against 24 dB)."
        );
        assert_eq!(
            worse(&|m| m.high_hz = Some(6300.0)),
            "A: hears more of the top of your voice than B (up to 16 kHz against 6.3 kHz)."
        );
        assert_eq!(
            worse(&|m| m.clip_pct = 0.05),
            "A: less clipping than B (none against 0.050% of the recording)."
        );
        assert_eq!(
            worse(&|m| m.speech_db = Some(-45.5)),
            "A: a better speech level than B (-20 dBFS against -45.5 dBFS)."
        );
        assert_eq!(
            worse(&|m| m.hum = hum(-45.0)),
            "A: less mains hum than B (none against 25 dB below your voice)."
        );
    }

    const GATE_CAUTION: &str = " Caution: it has a noise gate, which hides its background noise \
                                while nobody speaks, so compare by ear.";

    fn gated(db: f32) -> MicMetrics {
        MicMetrics {
            zero_pct: 55.0,
            ..snr(db)
        }
    }

    #[test]
    fn a_gated_winner_is_not_called_quieter() {
        for loser in [snr(24.0), gated(24.0)] {
            let s = suggest_from(&[loser, gated(74.0)]);
            assert_eq!((s.pick, s.close_call), (picked("B"), false));
            let why = "B: a higher speech-to-noise reading than A (74 dB against 24 dB).";
            assert_eq!(s.reason, format!("{why}{GATE_CAUTION}"));
        }
        // A win by something the gate does not touch is told as usual.
        let mut narrow = gated(40.0);
        narrow.high_hz = Some(6300.0);
        let s = suggest_from(&[gated(40.0), narrow]);
        assert!(
            s.reason.starts_with("A: hears more of the top"),
            "{}",
            s.reason
        );
        assert!(s.reason.ends_with(GATE_CAUTION));

        let s = suggest_from(&[gated(40.0)]);
        let why = "A was the only mic with usable speech.";
        assert_eq!(s.reason, format!("{why}{GATE_CAUTION}"));
    }

    #[test]
    fn a_close_call_with_gates_claims_nothing_about_noise() {
        for other in [snr(30.0), gated(30.0)] {
            let s = suggest_from(&[other, gated(31.0)]);
            assert_eq!((s.pick, s.close_call), (picked("B"), true));
            let why = "Close call: B and A score almost the same (88 against 86.7 points). B has \
                       the higher speech-to-noise reading (31 dB against 30 dB).";
            assert_eq!(s.reason, format!("{why}{GATE_CAUTION}"));
        }
        // Equal readings are no proof of equal noise if either is hidden.
        let points = "Close call: A and B score almost the same (86.7 against 86.7 points).";
        let s = suggest_from(&[snr(30.0), gated(30.0)]);
        assert_eq!((s.pick, s.reason.as_str()), (picked("A"), points));
        let s = suggest_from(&[gated(30.0), gated(30.0)]);
        assert_eq!(s.reason, format!("{points}{GATE_CAUTION}"));
    }

    #[test]
    fn a_gated_runner_up_changes_nothing() {
        // Its real noise can only be higher, so the winner's lead is at least this large.
        for (a, b) in [(32.0, 24.0), (31.0, 30.0)] {
            let s = suggest_from(&[snr(a), gated(b)]);
            assert_eq!(s, suggest_from(&[snr(a), snr(b)]));
            assert!(s.reason.contains("less background noise"), "{}", s.reason);
        }
        assert_eq!(score(&gated(24.0)), score(&snr(24.0)));
    }

    #[test]
    fn a_pick_with_problems_comes_with_a_caution() {
        let mut m = perfect();
        m.clip_events = 1;
        m.dropped_frames = 480;
        let s = suggest_from(&[m, snr(10.0)]);
        assert_eq!(s.pick, picked("A"));
        assert!(s.reason.contains("it clipped") && s.reason.contains("dropped"));
        // Problems of a mic that was not picked are not mentioned.
        let mut bad = snr(10.0);
        bad.clip_events = 1;
        assert!(!suggest_from(&[perfect(), bad]).reason.contains("Caution"));
    }
}
