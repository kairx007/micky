//! `micky test`: the guided test without the terminal app.

use std::fmt::Write;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::{Outcome, Session, choose_mics, typed};
use crate::devices::visible;
use crate::engine::{EngineCmd, EngineEvent};
use crate::error::{MickyError, Result};
use crate::guided::{READING_TEXT, TestProgress, TestStep};
use crate::history;
use crate::tui::screens::compare::ranked;
use crate::types::{Preset, SessionRecord};

pub struct Options {
    pub mics: Vec<String>,
    pub preset: Preset,
    pub save: bool,
}

/// The session as it is saved, and where.
#[derive(Serialize)]
struct Output<'a> {
    #[serde(flatten)]
    session: &'a SessionRecord,
    /// `None` if it was not kept.
    dir: Option<&'a Path>,
}

/// Deletes the recordings of a test that is not to be kept.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Result<Self> {
        // Below the temporary directory of this user, which others cannot read.
        history::new_scratch(&std::env::temp_dir()).map(Scratch)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn run(options: &Options, mut session: Session) -> Result<Outcome> {
    let all = session.list()?;
    let mics = match options.mics.is_empty() {
        true => visible(&all, false),
        false => choose_mics(&all, &options.mics)?,
    };
    if mics.is_empty() {
        return Err(MickyError::NoMics);
    }
    session.wait_for_permission(&mics)?;
    let scratch = match options.save {
        true => None,
        false => Some(Scratch::new()?),
    };
    let root = match &scratch {
        Some(scratch) => scratch.0.clone(),
        None => session.data_dir.clone(),
    };

    let names: Vec<&str> = mics.iter().map(|m| m.name.as_str()).collect();
    session
        .progress
        .message(&format!("Testing {}", names.join(", ")));
    let tip = "Put the mics at the same distance from your mouth.";
    session.progress.message(tip);
    let plan = session.plan.clone();
    let mut core = session.core().with(root.clone(), plan);
    let preset = options.preset;
    let mut events = core.handle(EngineCmd::StartTest { mics, preset });
    let mut shown = None;
    let record = 'test: loop {
        for event in events {
            match event {
                EngineEvent::TestFinished(record) => break 'test record,
                EngineEvent::TestFailed(message) => return Err(typed(message)),
                EngineEvent::MicFailed { message, .. } | EngineEvent::Error(message) => {
                    session.progress.message(&format!("micky: {message}"));
                }
                EngineEvent::Test(progress) => {
                    if shown != Some(progress.step) {
                        shown = Some(progress.step);
                        session.progress.message(&heading(&progress));
                    }
                    if progress.remaining_secs > 0.0 {
                        let seconds = progress.remaining_secs.ceil();
                        session.progress.line(&format!("{seconds}"));
                    }
                }
                _ => {}
            }
        }
        if (session.wait)() {
            core.handle(EngineCmd::CancelTest);
            return Err(MickyError::Cancelled);
        }
        events = core.step();
    };
    session.progress.clear();
    let dir = options
        .save
        .then(|| history::session_dir(&root, &record.id));
    let output = Output {
        session: &record,
        dir: dir.as_deref(),
    };
    Outcome::new(&output, describe(&record, dir.as_deref()))
}

fn heading(progress: &TestProgress) -> String {
    match progress.step {
        TestStep::Waiting => format!("Waiting for {}", progress.waiting_for.join(", ")),
        TestStep::Countdown => "Get comfortable. Next: stay silent.".into(),
        TestStep::Silence => format!("Stay silent for {} seconds.", progress.step_secs),
        TestStep::GetReady => format!("Get ready to read this aloud:\n\n{}\n", folded()),
        TestStep::Speech => {
            let secs = progress.step_secs;
            format!("Read aloud for {secs} seconds. Finished early? Keep talking.")
        }
        TestStep::Analysing => "Analysing the recordings.".into(),
    }
}

/// The text to read, in lines that fit any terminal.
fn folded() -> String {
    let lines = crate::tui::wrap(READING_TEXT, 60);
    let lines: Vec<String> = lines.iter().map(ToString::to_string).collect();
    lines.join("\n")
}

fn describe(record: &SessionRecord, dir: Option<&Path>) -> String {
    let mics = ranked(record);
    let width = mics.iter().map(|m| m.mic.name.chars().count()).max();
    let width = width.unwrap_or(0).max("MIC".len());
    let mut text = format!("{}\n{}\n\n", record.verdict(), record.suggestion.reason);
    let decibels = |db: Option<f32>| db.map_or("–".into(), |db| format!("{db:.1} dB"));
    // Writing to a string cannot fail.
    let mut row = |cells: [&str; 5]| {
        let [name, score, noise, speech, snr] = cells;
        let _ = writeln!(
            text,
            "{name:width$}  {score:>5}  {noise:>9}  {speech:>9}  {snr:>15}"
        );
    };
    row(["MIC", "SCORE", "NOISE", "SPEECH", "SPEECH-TO-NOISE"]);
    for mic in mics {
        let m = &mic.metrics;
        let score = mic.score.as_ref();
        row([
            &mic.mic.name,
            &score.map_or("–".into(), |s| format!("{:.0}", s.total)),
            &decibels((!m.all_zero).then_some(m.noise_db)),
            &decibels(m.speech_db),
            &decibels(m.snr_db),
        ]);
    }
    if let Some(dir) = dir {
        let _ = writeln!(text, "\nSaved in {}", dir.display());
    }
    text
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Fakes, key_paths};
    use super::*;
    use crate::devices::tests::mic;
    use crate::guided::tests::heard;
    use crate::types::{PermissionStatus, Transport};
    use serde_json::Value;

    fn fakes() -> Fakes {
        Fakes::new(vec![
            (
                mic("n", "Noisy Mic", Transport::Usb),
                heard(-25.0, -42.0, 48_000, 1),
            ),
            (
                mic("c", "Clean Mic", Transport::Usb),
                heard(-25.0, -65.0, 48_000, 2),
            ),
            (mic("v", "Virtual", Transport::Virtual), vec![]),
        ])
    }

    #[test]
    fn json_is_the_saved_session_with_its_place() {
        let fakes = fakes();
        let run = fakes.run("test --json --preset natural");
        assert_eq!(run.code, 0, "{}", run.err);
        let mut json = run.json();
        let dir = json.as_object_mut().unwrap().remove("dir").unwrap();
        let file = Path::new(dir.as_str().unwrap()).join("session.json");
        assert!(file.starts_with(fakes.dir.path()));
        let saved: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        assert_eq!(json, saved);
        assert_eq!(
            (&json["preset"], &json["suggestion"]["pick"]),
            (&"natural".into(), &"c".into())
        );
        // All real mics, and only those.
        assert_eq!(json["mics"].as_array().unwrap().len(), 2);
        for part in [
            "Stay silent for 2.5 seconds.",
            "quick brown fox",
            "Read aloud",
        ] {
            assert!(run.err.contains(part), "{part}: {}", run.err);
        }
    }

    #[test]
    fn json_names_are_pinned() {
        let json = fakes().run("test clean --json").json();
        let mic = [
            "metrics.all_zero",
            "metrics.clip_events",
            "metrics.clip_pct",
            "metrics.dropped_frames",
            "metrics.high_hz",
            "metrics.hum.base_hz",
            "metrics.hum.level_db",
            "metrics.hum.present",
            "metrics.low_hz",
            "metrics.noise_db",
            "metrics.noise_spectrum.centers_hz",
            "metrics.noise_spectrum.levels_db",
            "metrics.peak_db",
            "metrics.snr_db",
            "metrics.speech_db",
            "metrics.speech_spectrum.centers_hz",
            "metrics.speech_spectrum.levels_db",
            "metrics.zero_pct",
            "mic.channels",
            "mic.id",
            "mic.is_default",
            "mic.name",
            "mic.sample_rate",
            "mic.transport",
            "optimised_file",
            "original_file",
            "score.bandwidth",
            "score.clipping",
            "score.hum",
            "score.level",
            "score.snr",
            "score.total",
            "state",
            "tuning.air_db",
            "tuning.gain_db",
            "tuning.hum_base_hz",
            "tuning.low_cut_hz",
            "tuning.low_mid_db",
            "tuning.presence_db",
            "zero_cause",
        ];
        let mut want = vec!["created_unix".to_owned(), "dir".into(), "id".into()];
        want.extend(mic.map(|name| format!("mics.{name}")));
        let rest = [
            "preset",
            "schema",
            "suggestion.close_call",
            "suggestion.pick",
        ];
        want.extend(rest.map(Into::into));
        want.push("suggestion.reason".into());
        assert_eq!(key_paths(&json), want);
    }

    #[test]
    fn without_saving_nothing_is_left() {
        let fakes = fakes();
        let run = fakes.run("test clean --json --no-save");
        assert_eq!((run.code, &run.json()["dir"]), (0, &Value::Null));
        assert_eq!(std::fs::read_dir(fakes.dir.path()).unwrap().count(), 0);
        let place = std::env::temp_dir();
        let scratch = Scratch::new().unwrap();
        let path = scratch.0.clone();
        assert!(path.is_dir() && path.starts_with(place));
        drop(scratch);
        assert!(!path.exists());
    }

    #[test]
    fn people_get_the_verdict_and_a_table() {
        let run = fakes().run("test");
        assert!(
            run.out.starts_with("Best mic: Clean Mic\nClean Mic: "),
            "{}",
            run.out
        );
        assert!(
            run.out.contains("MIC        SCORE      NOISE"),
            "{}",
            run.out
        );
        assert!(run.out.contains("Noisy Mic  ") && run.out.contains("Saved in "));
        assert!(!run.err.contains('\r'), "stderr is not a terminal here");
    }

    #[test]
    fn it_can_be_cancelled() {
        let mut fakes = fakes();
        fakes.stop_after = Some(100);
        let run = fakes.run("test --json");
        assert_eq!(
            (run.code, &run.json()["error"]["code"]),
            (1, &"cancelled".into())
        );
        let left = std::fs::read_dir(fakes.dir.path().join("sessions"));
        assert_eq!(left.map_or(0, Iterator::count), 0);
    }

    #[test]
    fn failures_have_their_codes() {
        fakes().check_failures("test");
        // Nothing but zeros, though macOS never said no.
        let mut silent = Fakes::new(vec![(mic("a", "A", Transport::Usb), vec![])]);
        silent.permission = || PermissionStatus::Unknown;
        let run = silent.run("test --json");
        assert_eq!(
            (run.code, &run.json()["error"]["code"]),
            (3, &"permission_denied".into())
        );
    }
}
