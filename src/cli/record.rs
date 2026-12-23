//! `micky record`: recording to files without the terminal app.

use std::fmt::Write;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::{Outcome, Session, choose_mics, typed};
use crate::dsp::DB_FLOOR;
use crate::engine::{EngineCmd, EngineEvent, LiveReading};
use crate::error::{MickyError, Result};
use crate::take::{TakeFile, TakeRequest};
use crate::types::{MicInfo, MicTuning, Preset, StreamState, ZeroCause};
use crate::{history, permission};

/// 3 s, as `Session::wait` takes 20 ms.
const MAX_IDLE: u32 = 150;

pub struct Options {
    pub mics: Vec<String>,
    /// Saves a cleaned-up copy as well.
    pub optimise: Option<Preset>,
    pub seconds: Option<f32>,
    pub out: Option<PathBuf>,
}

#[derive(Serialize)]
struct Output<'a> {
    schema: u32,
    dir: &'a Path,
    recordings: Vec<Recorded<'a>>,
}

#[derive(Serialize)]
struct Recorded<'a> {
    mic: &'a MicInfo,
    original: &'a Path,
    optimised: Option<&'a Path>,
    seconds: f64,
    dropped_frames: u64,
    state: StreamState,
}

/// What is known about the sound of a mic.
#[derive(Clone, Default)]
struct Heard {
    any: bool,
    zero_cause: Option<ZeroCause>,
}

pub fn run(options: &Options, mut session: Session) -> Result<Outcome> {
    if options.seconds.is_none() && !session.has_keys {
        let message = "without a terminal to press a key in, say how long to record: --seconds N";
        return Err(MickyError::Usage(message.into()));
    }
    let mics = choose_mics(&session.list()?, &options.mics)?;
    session.wait_for_permission(&mics)?;
    let mut tune = |mic: MicInfo| {
        let is_wanted = options.optimise.is_some();
        let known = is_wanted.then(|| history::latest_tuning(&session.data_dir, &mic.id));
        if known == Some(None) {
            session.progress.message(&format!(
                "Tip: run `micky test` first, so that the clean-up can be fitted to {}.",
                mic.name
            ));
        }
        (mic, known.flatten().unwrap_or_default())
    };
    let mics: Vec<(MicInfo, MicTuning)> = mics.into_iter().map(&mut tune).collect();
    let dir = match &options.out {
        Some(dir) => std::path::absolute(dir)?,
        None => history::new_recording(&session.data_dir)?,
    };
    let request = TakeRequest {
        mics,
        preset: options.optimise,
        dir: dir.clone(),
    };
    let result = record(options.seconds, request, &mut session);
    session.progress.clear();
    if options.out.is_none() {
        // Only succeeds if nothing was recorded.
        let _ = std::fs::remove_dir(&dir);
    }
    let files = result?;
    let output = Output {
        schema: 1,
        dir: &dir,
        recordings: files.iter().map(Recorded::from).collect(),
    };
    Outcome::new(&output, describe(&files))
}

fn record(
    seconds: Option<f32>,
    request: TakeRequest,
    session: &mut Session,
) -> Result<Vec<TakeFile>> {
    let mut core = session.core();
    let mut heard: Vec<Heard> = Vec::new();
    let mut problem = None;
    let mut events = core.handle(EngineCmd::StartTake(request));
    let (mut last_secs, mut idle) = (0.0, 0);
    let mut is_stopping = false;
    loop {
        for event in events {
            match event {
                EngineEvent::TakeStarted => {
                    let how = match session.has_keys {
                        true => "Recording. Press Enter, q or Ctrl-C to stop.",
                        false => "Recording.",
                    };
                    session.progress.message(how);
                }
                EngineEvent::MicFailed { message, .. } | EngineEvent::Error(message) => {
                    session.progress.message(&format!("micky: {message}"));
                    problem = Some(message);
                }
                EngineEvent::Live(readings) => {
                    session.progress.line(&levels(core.take_secs(), &readings));
                    heard.resize(readings.len(), Heard::default());
                    for (heard, reading) in heard.iter_mut().zip(&readings) {
                        heard.any |= reading.level.peak_db > DB_FLOOR;
                        if heard.zero_cause != reading.zero_cause {
                            heard.zero_cause = reading.zero_cause;
                            let what = reading.zero_cause.map(permission::zero_message);
                            let what = what.unwrap_or("has sound again.");
                            let name = &reading.mic.name;
                            session.progress.message(&format!("{name}: {what}"));
                        }
                    }
                }
                EngineEvent::TakeFinished(files) => return keep(files, &heard),
                EngineEvent::Stopped => {
                    let message = problem.unwrap_or_else(|| "nothing was recorded".into());
                    return Err(typed(message));
                }
                _ => {}
            }
        }
        if is_stopping {
            return Err(MickyError::Other("nothing was recorded".into()));
        }

        // Counted in audio, so that slow starting mics do not make a recording shorter.
        let secs = core.take_secs();
        idle = if secs > last_secs { 0 } else { idle + 1 };
        last_secs = secs;
        if idle >= MAX_IDLE {
            session
                .progress
                .message("No audio has arrived for 3 seconds, so the recording ends.");
        }
        let is_done = seconds.is_some_and(|wanted| secs >= f64::from(wanted));
        is_stopping = is_done || idle >= MAX_IDLE || (session.wait)();
        events = match is_stopping {
            true => core.handle(EngineCmd::StopTake),
            false => core.step(),
        };
    }
}

/// Files without any audio, or with nothing but the silence of a refused permission, are deleted.
fn keep(files: Vec<TakeFile>, heard: &[Heard]) -> Result<Vec<TakeFile>> {
    let is_refused = |h: &Heard| !h.any && h.zero_cause == Some(ZeroCause::PermissionDenied);
    let error = if files.iter().all(|f| f.secs == 0.0) {
        MickyError::Other("no audio arrived".into())
    } else if !heard.is_empty() && heard.iter().all(is_refused) {
        MickyError::PermissionDenied
    } else {
        return Ok(files);
    };
    for file in files {
        for path in [Some(file.original), file.optimised].into_iter().flatten() {
            let _ = std::fs::remove_file(path);
        }
    }
    Err(error)
}

impl<'a> From<&'a TakeFile> for Recorded<'a> {
    fn from(file: &'a TakeFile) -> Self {
        Recorded {
            mic: &file.mic,
            original: &file.original,
            optimised: file.optimised.as_deref(),
            seconds: file.secs,
            dropped_frames: file.dropped_frames,
            state: file.state,
        }
    }
}

fn clock(secs: f64) -> String {
    let secs = secs as u64;
    format!("{}:{:02}", secs / 60, secs % 60)
}

fn levels(secs: f64, readings: &[LiveReading]) -> String {
    let mut line = clock(secs);
    for reading in readings {
        let name = crate::tui::clip(&reading.mic.name, 20);
        let _ = match reading.state {
            StreamState::Running => write!(line, "  {name} {:.0} dB", reading.level.rms_db),
            _ => write!(line, "  {name} ended"),
        };
    }
    line
}

fn describe(files: &[TakeFile]) -> String {
    let mut text = String::new();
    for file in files {
        // Writing to a string cannot fail.
        let _ = write!(text, "{}: {:.1} s", file.mic.name, file.secs);
        if file.dropped_frames > 0 {
            let _ = write!(text, ", {} frames dropped", file.dropped_frames);
        }
        if file.state != StreamState::Running {
            text += ", ended early";
        }
        text.push('\n');
        for path in std::iter::once(&file.original).chain(&file.optimised) {
            let _ = writeln!(text, "  {}", path.display());
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Fakes, key_paths};
    use super::*;
    use crate::devices::tests::mic;
    use crate::dsp::rms_db;
    use crate::synth::white_noise;
    use crate::testing::TempDir;
    use crate::tui::screens::compare::tests::{result, session};
    use crate::types::{PermissionStatus, SessionRecord, Transport};
    use crate::wav::read_wav;

    fn noise(seed: u64) -> Vec<f32> {
        white_noise(-20.0, 48_000, 6.0, seed)
    }

    fn fakes() -> Fakes {
        Fakes::new(vec![
            (mic("a", "USB Mic", Transport::Usb), noise(1)),
            (mic("b", "USB Mic", Transport::Usb), noise(2)),
        ])
    }

    #[test]
    fn a_recording_lands_in_the_data_folder() {
        let fakes = fakes();
        let run = fakes.run("record a b a --seconds 1.5 --json --optimise --preset natural");
        assert_eq!(run.code, 0, "{}", run.err);
        let json = run.json();
        assert_eq!(
            key_paths(&json),
            [
                "dir",
                "recordings.dropped_frames",
                "recordings.mic.channels",
                "recordings.mic.id",
                "recordings.mic.is_default",
                "recordings.mic.name",
                "recordings.mic.sample_rate",
                "recordings.mic.transport",
                "recordings.optimised",
                "recordings.original",
                "recordings.seconds",
                "recordings.state",
                "schema",
            ]
        );
        let dir = Path::new(json["dir"].as_str().unwrap());
        assert_eq!(dir.parent().unwrap(), fakes.dir.path().join("recordings"));
        let recordings = json["recordings"].as_array().unwrap();
        assert_eq!(recordings.len(), 2);
        for ((recording, name), seed) in recordings.iter().zip(["usb-mic", "usb-mic-2"]).zip([1, 2])
        {
            let path = |key: &str| Path::new(recording[key].as_str().unwrap()).to_owned();
            assert_eq!(path("original"), dir.join(format!("{name}.wav")));
            let (samples, _) = read_wav(&path("original")).unwrap();
            assert_eq!(samples, noise(seed)[..72_000]);
            assert_eq!(read_wav(&path("optimised")).unwrap().0.len(), 72_000);
            assert_eq!(recording["seconds"], 1.5);
        }
        assert_eq!(
            run.err.matches("run `micky test` first").count(),
            2,
            "{}",
            run.err
        );
    }

    #[test]
    fn the_default_mic_is_recorded_until_a_key_is_pressed() {
        let mut fakes = fakes();
        fakes.has_keys = true;
        fakes.stop_after = Some(100);
        let run = fakes.run("record");
        assert_eq!(run.code, 0, "{}", run.err);
        assert!(run.out.starts_with("USB Mic: 2.0 s\n  /"), "{}", run.out);
        assert_eq!(run.out.lines().count(), 2);
        assert!(run.err.contains("Press Enter, q or Ctrl-C to stop."));
    }

    #[test]
    fn existing_files_are_never_replaced() {
        let fakes = fakes();
        let dir = TempDir::new();
        let place = dir.path().join("new/place");
        let command = format!("record a b --seconds 0.5 --out {}", place.display());
        assert_eq!(fakes.run(&command).code, 0);
        // Even one that is only the clean-up of an earlier take is in the way.
        std::fs::write(place.join("usb-mic-3.optimised.wav"), "mine").unwrap();
        assert_eq!(fakes.run(&command).code, 0);
        let mut names: Vec<String> = std::fs::read_dir(&place)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "usb-mic-2-2.wav",
                "usb-mic-2.wav",
                "usb-mic-3.optimised.wav",
                "usb-mic-4.wav",
                "usb-mic.wav",
            ]
        );
        let kept = read_wav(&place.join("usb-mic.wav")).unwrap().0;
        assert_eq!(kept, noise(1)[..24_000]);
    }

    #[test]
    fn a_known_mic_is_cleaned_up_with_its_own_tuning() {
        // Quiet, so that the limiter has nothing to do.
        let quiet = white_noise(-50.0, 48_000, 6.0, 1);
        let fakes = || Fakes::new(vec![(mic("a", "Mic", Transport::Usb), quiet.clone())]);
        let (fakes, unknown) = (fakes(), fakes());
        let mut tested = session(vec![result("a", -40.0, -80.0, false)]);
        tested.mics[0].tuning.gain_db = 12.0;
        let record = SessionRecord {
            id: "1".into(),
            ..tested
        };
        std::fs::create_dir_all(history::session_dir(fakes.dir.path(), "1")).unwrap();
        history::save(fakes.dir.path(), &record).unwrap();
        let level = |fakes: &Fakes| {
            let run = fakes.run("record a --seconds 3 --optimise --json");
            assert_eq!(run.code, 0);
            let path = run.json()["recordings"][0]["optimised"].clone();
            let (samples, _) = read_wav(Path::new(path.as_str().unwrap())).unwrap();
            (rms_db(&samples), run.err.contains("Tip"))
        };
        let (tuned, neutral) = (level(&fakes), level(&unknown));
        assert_eq!((tuned.1, neutral.1), (false, true));
        assert!(tuned.0 > neutral.0 + 3.0, "{tuned:?} {neutral:?}");
    }

    #[test]
    fn silence_is_explained_and_a_refused_permission_leaves_no_files() {
        let silent = |transport| mic("s", "Silent", transport);
        let working = (mic("w", "Working", Transport::BuiltIn), noise(1));
        let mut fakes = Fakes::new(vec![(silent(Transport::Usb), vec![])]);
        fakes.permission = || PermissionStatus::Unknown;
        let run = fakes.run("record --seconds 2 --json");
        assert_eq!(
            (run.code, &run.json()["error"]["code"]),
            (3, &"permission_denied".into())
        );
        let left = std::fs::read_dir(fakes.dir.path().join("recordings")).unwrap();
        assert_eq!(left.count(), 0);

        let mut both = Fakes::new(vec![working, (silent(Transport::Usb), vec![])]);
        both.permission = || PermissionStatus::Unknown;
        let run = both.run("record silent working --seconds 2");
        assert_eq!(run.code, 0);
        assert!(run.err.contains("Silent: The mic is on but"), "{}", run.err);

        let mut idle = Fakes::new(vec![(silent(Transport::Virtual), vec![])]);
        idle.permission = || PermissionStatus::Unknown;
        let run = idle.run("record --seconds 2");
        assert_eq!(run.code, 0);
        assert!(run.err.contains("virtual input"), "{}", run.err);
    }

    #[test]
    fn a_mic_that_delivers_nothing_ends_the_recording() {
        let fakes = fakes();
        fakes.backend.stall(0, true);
        let run = fakes.run("record a --seconds 60 --json");
        assert_eq!(
            (run.code, &run.json()["error"]["message"]),
            (1, &"no audio arrived".into())
        );
        assert!(run.err.contains("No audio has arrived for 3 seconds"));
        let left = std::fs::read_dir(fakes.dir.path().join("recordings")).unwrap();
        assert_eq!(left.count(), 0);
    }

    #[test]
    fn failures_have_their_codes() {
        fakes().check_failures("record --seconds 1");
        let run = fakes().run("record --json");
        assert_eq!(
            (run.code, &run.json()["error"]["code"]),
            (2, &"usage".into())
        );
        assert!(run.err.contains("--seconds"));

        let file = TempDir::new();
        std::fs::write(file.path().join("file"), "").unwrap();
        let place = file.path().join("file/below");
        let run = fakes().run(&format!(
            "record --seconds 1 --json --out {}",
            place.display()
        ));
        assert_eq!(run.code, 1);
        let message = run.json()["error"]["message"].to_string();
        assert!(message.contains("cannot record to"), "{message}");
    }
}
