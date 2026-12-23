//! Command line types and handlers.
//!
//! Results go to stdout, everything else to stderr. A handler returns its result instead of
//! printing it, so with `--json` stdout always gets exactly one document.

mod record;
mod terminal;
mod test;

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

use clap::{Parser, Subcommand};
use serde::Serialize;

use crate::analysis::analyse_mic;
use crate::capture::multi::MultiRecorder;
use crate::devices::{AudioBackend, CpalBackend, find_mic, visible};
use crate::dsp::amp_to_db;
use crate::dsp::loudness::integrated_lufs;
use crate::engine::EngineCore;
use crate::error::{MickyError, Result};
use crate::guided::TestPlan;
use crate::optimiser::presets::tune;
use crate::optimiser::{CHAIN_RATE, optimise};
use crate::types::{MicInfo, MicMetrics, MicTuning, PermissionStatus, Preset};
use crate::wav::{read_wav, write_wav};
use crate::{paths, permission, tui};
use terminal::{Controls, Progress};

/// How long the user gets to answer the macOS permission prompt: 30 s at 20 ms each.
const PERMISSION_WAIT: u32 = 1500;
/// Of the JSON documents that are not a saved session.
const SCHEMA: u32 = 1;

#[derive(Debug, Parser)]
#[command(name = "micky", version, about)]
#[command(after_help = "Without a command, micky opens the terminal app.")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// List microphones
    List {
        /// Also show virtual inputs, such as Teams
        #[arg(long)]
        all: bool,
        /// Print one JSON document
        #[arg(long)]
        json: bool,
    },
    /// Compare microphones: a few seconds of silence, then reading aloud
    Test {
        /// Ids or parts of names; all real mics if left out
        #[arg(value_name = "MIC")]
        mics: Vec<String>,
        /// Clean-up for the optimised recordings; does not change the scores
        #[arg(long, value_enum, default_value_t)]
        preset: Preset,
        /// Print one JSON document
        #[arg(long)]
        json: bool,
        /// Keep neither the recordings nor the result
        #[arg(long)]
        no_save: bool,
    },
    /// Record to WAV files, until Enter, q or Ctrl-C
    Record {
        /// Ids or parts of names; the default mic if left out
        #[arg(value_name = "MIC")]
        mics: Vec<String>,
        /// Save a cleaned-up copy as well
        #[arg(long)]
        optimise: bool,
        /// How strongly to clean up
        #[arg(long, value_enum, default_value_t, requires = "optimise")]
        preset: Preset,
        /// Stop after this long; needed when there is no terminal
        #[arg(long, value_name = "N", value_parser = seconds)]
        seconds: Option<f32>,
        /// Where to save, instead of a new folder in micky's own
        #[arg(long, value_name = "DIR")]
        out: Option<PathBuf>,
        /// Print one JSON document
        #[arg(long)]
        json: bool,
    },
    /// Clean up an existing recording, for testing
    #[command(hide = true)]
    Optimise {
        input: PathBuf,
        /// Replaced if it exists
        output: PathBuf,
        #[arg(long, value_enum, default_value_t)]
        preset: Preset,
        /// A few seconds of the same room without anyone speaking. With it the settings are
        /// fitted to the mic, as a guided test does
        #[arg(long, value_name = "WAV")]
        silence: Option<PathBuf>,
    },
    /// Print the measurements of two recordings of one mic as JSON, for testing
    #[command(hide = true)]
    Analyse {
        /// A few seconds of the room without anyone speaking
        silence: PathBuf,
        /// Someone speaking
        speech: PathBuf,
    },
}

impl Command {
    fn wants_json(&self) -> bool {
        match self {
            Command::List { json, .. }
            | Command::Test { json, .. }
            | Command::Record { json, .. } => *json,
            Command::Optimise { .. } | Command::Analyse { .. } => false,
        }
    }
}

fn seconds(text: &str) -> std::result::Result<f32, String> {
    match text.parse::<f32>() {
        Ok(s) if s > 0.0 && s <= 86_400.0 => Ok(s),
        _ => Err("must be a number of seconds above 0 and up to 86400".into()),
    }
}

/// What a command prints in the end.
struct Outcome {
    json: String,
    text: String,
}

impl Outcome {
    fn new(json: &impl Serialize, text: String) -> Result<Self> {
        let json = serde_json::to_string_pretty(json)? + "\n";
        Ok(Outcome { json, text })
    }
}

/// What a command that uses mics works with.
struct Session<'a> {
    backend: Option<Box<dyn AudioBackend>>,
    permission: fn() -> PermissionStatus,
    data_dir: PathBuf,
    plan: TestPlan,
    progress: Progress<'a>,
    /// Waits 20 ms and returns true when the user wants to stop.
    wait: &'a mut dyn FnMut() -> bool,
    /// Whether there are keys to stop with.
    has_keys: bool,
}

impl Session<'_> {
    fn backend(&self) -> &dyn AudioBackend {
        self.backend.as_deref().expect("`core` comes last")
    }

    /// Every connected mic.
    fn list(&mut self) -> Result<Vec<MicInfo>> {
        let found = self.backend().list()?;
        for message in &found.skipped {
            self.progress.message(&format!("micky: {message}"));
        }
        Ok(found.mics)
    }

    /// Fails if macOS refuses. If it has not asked yet, opening a mic makes it ask, and this waits
    /// for the first sound, a refusal, or the end of patience.
    fn wait_for_permission(&mut self, mics: &[MicInfo]) -> Result<()> {
        permission::check((self.permission)())?;
        if (self.permission)() != PermissionStatus::NotDetermined {
            return Ok(());
        }
        self.progress
            .message("Waiting for you to answer the macOS prompt.");
        let (mut recorder, _) = MultiRecorder::start(self.backend(), mics)?;
        recorder.keep_audio(false);
        let mut has_signal = false;
        for _ in 0..PERMISSION_WAIT {
            recorder.poll(&mut |_, new| has_signal |= new.iter().any(|s| *s != 0.0));
            if has_signal {
                break;
            }
            permission::check((self.permission)())?;
            if (self.wait)() {
                return Err(MickyError::Cancelled);
            }
        }
        Ok(())
    }

    /// Takes the backend, so call it once, after everything else that needs it.
    fn core(&mut self) -> EngineCore {
        let backend = self.backend.take().expect("called once");
        EngineCore::new(backend, self.permission)
    }
}

/// The engine reports problems as text for the screen.
fn typed(message: String) -> MickyError {
    match message == permission::DENIED_MESSAGE {
        true => MickyError::PermissionDenied,
        false => MickyError::Other(message),
    }
}

/// Runs micky and returns its exit code.
pub fn main() -> u8 {
    let (out, err) = (&mut std::io::stdout(), &mut std::io::stderr());
    let command = match Cli::try_parse() {
        Ok(cli) => cli.command,
        // Help and version count as errors here too, but nobody is wrong then.
        Err(e) if e.use_stderr() && std::env::args().any(|arg| arg == "--json") => {
            let text = e.render().to_string();
            return finish(
                Err(MickyError::Usage(text.trim_end().into())),
                true,
                out,
                err,
            );
        }
        Err(e) => e.exit(),
    };
    let Some(command) = command else {
        let result = match std::io::stdout().is_terminal() {
            true => tui::run(Box::new(CpalBackend)),
            false => Err(MickyError::NotATerminal),
        };
        let nothing = |()| Outcome {
            json: String::new(),
            text: String::new(),
        };
        return finish(result.map(nothing), false, out, err);
    };
    let wants_json = command.wants_json();
    let result = with_terminal(command);
    finish(result, wants_json, out, err)
}

/// The terminal is back to normal when this returns, before anything is printed.
fn with_terminal(command: Command) -> Result<Outcome> {
    let mut controls = match &command {
        Command::Test { .. } | Command::Record { .. } => Some(Controls::new()?),
        _ => None,
    };
    let mut wait = || controls.as_mut().is_some_and(Controls::wait);
    let mut err = std::io::stderr();
    let is_live = err.is_terminal();
    let session = Session {
        backend: Some(Box::new(CpalBackend)),
        permission: permission::status,
        data_dir: paths::data_dir()?,
        plan: TestPlan::default(),
        progress: Progress::new(&mut err, is_live),
        wait: &mut wait,
        has_keys: std::io::stdin().is_terminal(),
    };
    execute(command, session)
}

fn execute(command: Command, mut session: Session) -> Result<Outcome> {
    match command {
        Command::List { all, .. } => list(&session.list()?, all),
        Command::Test {
            mics,
            preset,
            no_save,
            ..
        } => {
            let save = !no_save;
            test::run(&test::Options { mics, preset, save }, session)
        }
        Command::Record {
            mics,
            optimise,
            preset,
            seconds,
            out,
            ..
        } => {
            let options = record::Options {
                mics,
                optimise: optimise.then_some(preset),
                seconds,
                out,
            };
            record::run(&options, session)
        }
        Command::Analyse { silence, speech } => {
            let mut out = Vec::new();
            analyse(&silence, &speech, &mut out)?;
            Ok(plain(out))
        }
        Command::Optimise {
            input,
            output,
            preset,
            silence,
        } => {
            let mut out = Vec::new();
            optimise_file(&input, &output, preset, silence.as_deref(), &mut out)?;
            Ok(plain(out))
        }
    }
}

fn plain(text: Vec<u8>) -> Outcome {
    Outcome {
        json: String::new(),
        text: String::from_utf8_lossy(&text).into_owned(),
    }
}

/// Prints the result and returns the exit code.
fn finish(
    result: Result<Outcome>,
    wants_json: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> u8 {
    #[derive(Serialize)]
    struct Failure<'a> {
        schema: u32,
        error: Details<'a>,
    }
    #[derive(Serialize)]
    struct Details<'a> {
        code: &'a str,
        message: String,
    }
    let (text, code) = match result {
        Ok(outcome) if wants_json => (outcome.json, 0),
        Ok(outcome) => (outcome.text, 0),
        Err(e) => {
            let _ = writeln!(err, "micky: {e}");
            let failure = Failure {
                schema: SCHEMA,
                error: Details {
                    code: e.code(),
                    message: e.to_string(),
                },
            };
            let json = Outcome::new(&failure, String::new());
            let json = json.map_or(String::new(), |outcome| outcome.json);
            (if wants_json { json } else { String::new() }, e.exit_code())
        }
    };
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Ok(()) => code,
        // Whoever reads this has seen enough, for example `head`.
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => code,
        Err(e) => {
            let _ = writeln!(err, "micky: {e}");
            code.max(1)
        }
    }
}

fn list(mics: &[MicInfo], all: bool) -> Result<Outcome> {
    #[derive(Serialize)]
    struct Mics<'a> {
        schema: u32,
        mics: &'a [MicInfo],
    }
    let shown = visible(mics, all);
    let mut text = Vec::new();
    if shown.is_empty() {
        writeln!(text, "No microphones found.")?;
    } else {
        write_table(&shown, &mut text)?;
    }
    let hidden = mics.len() - shown.len();
    if hidden > 0 {
        let inputs = if hidden == 1 { "input" } else { "inputs" };
        writeln!(
            text,
            "\n{hidden} virtual {inputs} hidden. Show with: micky list --all"
        )?;
    }
    let json = Mics {
        schema: SCHEMA,
        mics: &shown,
    };
    Outcome::new(&json, plain(text).text)
}

fn write_table(mics: &[MicInfo], out: &mut dyn Write) -> std::io::Result<()> {
    let name_width = mics.iter().map(|m| m.name.chars().count()).max();
    let name_width = name_width.unwrap_or(0).max("NAME".len());
    writeln!(
        out,
        "  {:name_width$}  {:10}  {:>8}  CHANNELS",
        "NAME", "TYPE", "RATE"
    )?;
    for m in mics {
        let marker = if m.is_default { '*' } else { ' ' };
        let rate = format!("{} Hz", m.sample_rate);
        writeln!(
            out,
            "{marker} {:name_width$}  {:10}  {rate:>8}  {}",
            m.name,
            m.transport.label(),
            m.channels_label()
        )?;
    }
    if mics.iter().any(|m| m.is_default) {
        writeln!(out, "\n* default input")?;
    }
    Ok(())
}

fn analyse(silence: &Path, speech: &Path, out: &mut dyn Write) -> Result<()> {
    let (speech, rate) = read_wav(speech)?;
    let metrics = measure(silence, &speech, rate)?;
    writeln!(out, "{}", serde_json::to_string_pretty(&metrics)?)?;
    Ok(())
}

fn measure(silence: &Path, speech: &[f32], rate: u32) -> Result<MicMetrics> {
    let (silence, silence_rate) = read_wav(silence)?;
    if rate != silence_rate {
        return Err(MickyError::Other(format!(
            "the recordings have different rates ({silence_rate} and {rate} Hz), so they are not \
             from one mic"
        )));
    }
    Ok(analyse_mic(&silence, speech, rate, 0))
}

fn optimise_file(
    input: &Path,
    output: &Path,
    preset: Preset,
    silence: Option<&Path>,
    out: &mut dyn Write,
) -> Result<()> {
    let (x, rate) = read_wav(input)?;
    let tuning = match silence {
        Some(silence) => tune(&measure(silence, &x, rate)?),
        None => MicTuning::default(),
    };
    let y = optimise(&x, rate, preset, &tuning)?;
    write_wav(output, &y, CHAIN_RATE)?;
    writeln!(out, "{tuning:?}")?;
    for (name, x, rate) in [("before", &x, rate), ("after", &y, CHAIN_RATE)] {
        let loudness = match integrated_lufs(x, rate) {
            Some(lufs) => format!("{lufs:.1} LUFS"),
            None => "too quiet to measure".into(),
        };
        let peak = amp_to_db(x.iter().fold(0.0, |peak, s| s.abs().max(peak)));
        writeln!(out, "{name}: {loudness}, peak {peak:.1} dBFS")?;
    }
    Ok(())
}

/// Resolves each query, or picks the default mic if there are none. A mic named twice is used once.
fn choose_mics(mics: &[MicInfo], queries: &[String]) -> Result<Vec<MicInfo>> {
    if queries.is_empty() {
        return Ok(vec![default_mic(mics)?]);
    }
    let mut chosen: Vec<MicInfo> = Vec::new();
    for query in queries {
        let mic = find_mic(mics, query)?;
        if chosen.iter().all(|c| c.id != mic.id) {
            chosen.push(mic);
        }
    }
    Ok(chosen)
}

fn default_mic(mics: &[MicInfo]) -> Result<MicInfo> {
    let default = mics.iter().find(|m| m.is_default);
    default.or(mics.first()).cloned().ok_or(MickyError::NoMics)
}

#[cfg(test)]
pub(crate) mod tests {
    use clap::CommandFactory;
    use serde_json::Value;

    use super::*;
    use crate::capture::MicCapture;
    use crate::capture::fake::FakeBackend;
    use crate::devices::DeviceList;
    use crate::devices::tests::mic;
    use crate::guided::tests::short_plan;
    use crate::synth::{mix, silence, speech_like, voice_like, white_noise};
    use crate::testing::TempDir;
    use crate::types::Transport;

    /// Runs commands on fake mics. Their time moves on by 20 ms with every wait, however long
    /// that really takes.
    pub struct Fakes {
        pub backend: FakeBackend,
        pub permission: fn() -> PermissionStatus,
        pub dir: TempDir,
        pub has_keys: bool,
        /// Waits until the user wants to stop.
        pub stop_after: Option<u32>,
    }

    pub struct Run {
        pub code: u8,
        pub out: String,
        pub err: String,
    }

    impl Run {
        /// Fails unless stdout is exactly one document.
        pub fn json(&self) -> Value {
            serde_json::from_str(&self.out).unwrap_or_else(|e| panic!("{e}: {}", self.out))
        }
    }

    impl Fakes {
        pub fn new(mics: Vec<(MicInfo, Vec<f32>)>) -> Self {
            Fakes {
                backend: FakeBackend::new(mics),
                permission: || PermissionStatus::Authorized,
                dir: TempDir::new(),
                has_keys: false,
                stop_after: None,
            }
        }

        pub fn run(&self, command: &str) -> Run {
            let args = ["micky"].into_iter().chain(command.split(' '));
            let command = Cli::try_parse_from(args).unwrap().command.unwrap();
            let wants_json = command.wants_json();
            let mut waits = 0;
            let mut wait = || {
                waits += 1;
                assert!(waits < 200_000, "it never ends");
                self.backend.pump(960);
                if waits > 300 {
                    // Recording is over, or it hangs on another thread that needs real time.
                    std::thread::sleep(std::time::Duration::from_micros(100));
                }
                self.stop_after.is_some_and(|n| waits >= n)
            };
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let session = Session {
                backend: Some(Box::new(self.backend.clone())),
                permission: self.permission,
                data_dir: self.dir.path().into(),
                plan: short_plan(),
                progress: Progress::new(&mut err, false),
                wait: &mut wait,
                has_keys: self.has_keys,
            };
            let result = execute(command, session);
            let code = finish(result, wants_json, &mut out, &mut err);
            let text = |bytes| String::from_utf8(bytes).unwrap();
            Run {
                code,
                out: text(out),
                err: text(err),
            }
        }

        /// What every command that opens mics has in common. The first fake must be a real mic
        /// and share its name with no other one.
        pub fn check_failures(self, command: &str) {
            let name = self.backend.list().unwrap().mics[0].name.clone();
            let twins = Fakes::new(vec![
                (mic("x", &name, Transport::Usb), vec![]),
                (mic("y", &name, Transport::Usb), vec![]),
            ]);
            let word = name.split(' ').next().unwrap();
            let denied = Fakes {
                permission: || PermissionStatus::Denied,
                ..Fakes::new(vec![(mic("x", "X", Transport::Usb), silence(48_000, 1.0))])
            };
            // macOS may also say no only when the mic is opened.
            let refused = Fakes::new(vec![(mic("x", "X", Transport::Usb), vec![])]);
            let refusal = Some(cpal::ErrorKind::PermissionDenied);
            refused.backend.fail_open(0, refusal);
            for (fakes, command, exit, code) in [
                (&denied, command.to_owned(), 3, "permission_denied"),
                (&refused, command.to_owned(), 3, "permission_denied"),
                (&Fakes::new(vec![]), command.to_owned(), 4, "no_mics"),
                (&self, format!("{command} nonsense"), 4, "mic_not_found"),
                (&twins, format!("{command} {word}"), 1, "ambiguous_mic"),
            ] {
                let run = fakes.run(&format!("{command} --json"));
                let json = run.json();
                assert_eq!((run.code, &json["error"]["code"]), (exit, &code.into()));
                assert_eq!(key_paths(&json), ["error.code", "error.message", "schema"]);
                assert!(
                    run.err.lines().any(|l| l.starts_with("micky: ")),
                    "{}",
                    run.err
                );
                // Without JSON, stdout stays empty.
                let run = fakes.run(&command);
                assert_eq!((run.code, run.out.as_str()), (exit, ""));
            }
        }
    }

    /// The names of all values in a document, sorted. Items of a list count once.
    pub fn key_paths(json: &Value) -> Vec<String> {
        fn collect(json: &Value, path: &str, paths: &mut Vec<String>) {
            match json {
                Value::Object(fields) => {
                    for (name, value) in fields {
                        let dot = if path.is_empty() { "" } else { "." };
                        collect(value, &format!("{path}{dot}{name}"), paths);
                    }
                }
                Value::Array(items) if items.iter().any(Value::is_object) => {
                    items.iter().for_each(|item| collect(item, path, paths));
                }
                _ => paths.push(path.into()),
            }
        }
        let mut paths = Vec::new();
        collect(json, "", &mut paths);
        paths.sort();
        paths.dedup();
        paths
    }

    fn list_output(mics: Vec<MicInfo>, all: bool) -> String {
        list(&mics, all).unwrap().text
    }

    fn desk() -> Vec<MicInfo> {
        vec![
            MicInfo {
                is_default: true,
                ..mic("a", "Mikrofon für Büro", Transport::BuiltIn)
            },
            MicInfo {
                sample_rate: 8_000,
                channels: 2,
                ..mic("b", "Headset", Transport::Bluetooth)
            },
            mic("c", "Teams", Transport::Virtual),
        ]
    }

    #[test]
    fn list_hides_virtual_inputs_and_counts_them() {
        assert_eq!(
            list_output(desk(), false),
            "  NAME               TYPE            RATE  CHANNELS\n\
             * Mikrofon für Büro  Built-in    48000 Hz  mono\n\
             \x20 Headset            Bluetooth    8000 Hz  stereo\n\
             \n* default input\n\
             \n1 virtual input hidden. Show with: micky list --all\n"
        );
    }

    #[test]
    fn list_all_shows_everything() {
        let out = list_output(desk(), true);
        assert!(out.contains("  Teams              Virtual     48000 Hz  mono\n"));
        assert!(!out.contains("hidden"));
    }

    #[test]
    fn an_empty_list_is_a_message_not_an_error() {
        assert_eq!(list_output(vec![], false), "No microphones found.\n");
        let only_virtual = list_output(vec![desk().remove(2)], false);
        assert!(only_virtual.starts_with("No microphones found.\n"));
        assert!(only_virtual.contains("1 virtual input hidden"));
    }

    #[test]
    fn skipped_devices_are_reported_on_stderr_only() {
        struct Broken;
        impl AudioBackend for Broken {
            fn list(&self) -> Result<DeviceList> {
                Ok(DeviceList {
                    mics: vec![],
                    skipped: vec!["skipping Dock: no format".into()],
                })
            }
            fn open(&self, _: &MicInfo) -> Result<MicCapture> {
                unreachable!("listing never opens a mic")
            }
        }
        for json in [false, true] {
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let session = Session {
                backend: Some(Box::new(Broken)),
                permission: || PermissionStatus::Authorized,
                data_dir: PathBuf::new(),
                plan: short_plan(),
                progress: Progress::new(&mut err, false),
                wait: &mut || false,
                has_keys: false,
            };
            let result = execute(Command::List { all: false, json }, session);
            assert_eq!(finish(result, json, &mut out, &mut Vec::new()), 0);
            assert_eq!(err, b"micky: skipping Dock: no format\n");
            match json {
                true => assert!(serde_json::from_slice::<Value>(&out).is_ok()),
                false => assert_eq!(out, b"No microphones found.\n"),
            }
        }
    }

    #[test]
    fn list_json_is_pinned() {
        let json: Value = serde_json::from_str(&list(&desk(), false).unwrap().json).unwrap();
        assert_eq!(json["mics"].as_array().unwrap().len(), 2);
        assert_eq!(
            key_paths(&json),
            [
                "mics.channels",
                "mics.id",
                "mics.is_default",
                "mics.name",
                "mics.sample_rate",
                "mics.transport",
                "schema"
            ]
        );
        let all = list(&desk(), true).unwrap().json;
        assert_eq!(all.matches("\"name\"").count(), 3);
        let none: Value = serde_json::from_str(&list(&[], false).unwrap().json).unwrap();
        assert_eq!(none["mics"], Value::Array(vec![]));
    }

    #[test]
    fn a_prompt_is_waited_for_and_a_refusal_ends_the_wait() {
        use std::sync::atomic::{AtomicU32, Ordering};
        static ASKED: AtomicU32 = AtomicU32::new(0);
        let silent = || vec![(mic("a", "Mic", Transport::BuiltIn), vec![])];
        let mut refused = Fakes::new(silent());
        refused.permission = || match ASKED.fetch_add(1, Ordering::Relaxed) {
            0..50 => PermissionStatus::NotDetermined,
            _ => PermissionStatus::Denied,
        };
        let run = refused.run("record --seconds 1");
        assert_eq!(run.code, 3);
        assert!(run.err.contains("answer the macOS prompt"));

        let sound = vec![(
            mic("a", "Mic", Transport::BuiltIn),
            white_noise(-20.0, 48_000, 3.0, 1),
        )];
        let mut allowed = Fakes::new(sound);
        allowed.permission = || PermissionStatus::NotDetermined;
        assert_eq!(allowed.run("record --seconds 1").code, 0);

        let mut ignored = Fakes::new(silent());
        ignored.permission = || PermissionStatus::NotDetermined;
        ignored.stop_after = Some(100);
        let run = ignored.run("test --json");
        assert_eq!(run.json()["error"]["code"], "cancelled");
    }

    #[test]
    fn analyse_prints_the_metrics_as_json() {
        let dir = TempDir::new();
        let path = |name| dir.path().join(name);
        let room = |secs, seed| white_noise(-60.0, 48_000, secs, seed);
        let speech = mix(&[&room(10.0, 2), &speech_like(-20.0, 48_000, 10.0, 3)]);
        write_wav(&path("silence.wav"), &room(5.0, 1), 48_000).unwrap();
        write_wav(&path("speech.wav"), &speech, 48_000).unwrap();
        write_wav(&path("other.wav"), &speech, 44_100).unwrap();

        let mut out = Vec::new();
        analyse(&path("silence.wav"), &path("speech.wav"), &mut out).unwrap();
        let metrics: MicMetrics = serde_json::from_slice(&out).unwrap();
        assert!((metrics.snr_db.unwrap() - 40.0).abs() < 1.5);

        let mixed = analyse(&path("silence.wav"), &path("other.wav"), &mut Vec::new());
        assert!(mixed.unwrap_err().to_string().contains("different rates"));
    }

    #[test]
    fn optimising_a_file_fits_the_mic_if_it_knows_the_silence() {
        let dir = TempDir::new();
        let path = |name| dir.path().join(name);
        let room = |secs, seed| white_noise(-70.0, 44_100, secs, seed);
        let speech = mix(&[&room(6.0, 2), &voice_like(-40.0, 44_100, 6.0)]);
        write_wav(&path("silence.wav"), &room(3.0, 1), 44_100).unwrap();
        write_wav(&path("speech.wav"), &speech, 44_100).unwrap();
        let run = |silence: Option<&Path>| {
            let mut out = Vec::new();
            let (input, output) = (path("speech.wav"), path("out.wav"));
            optimise_file(&input, &output, Preset::ClearVoice, silence, &mut out).unwrap();
            let (y, rate) = read_wav(&output).unwrap();
            assert_eq!((y.len(), rate), (288_000, 48_000));
            let loudness = integrated_lufs(&y, rate).unwrap();
            let out = String::from_utf8(out).unwrap();
            assert!(out.contains(&format!("after: {loudness:.1} LUFS")), "{out}");
            loudness
        };
        let (plain, fitted) = (run(None), run(Some(&path("silence.wav"))));
        assert!(
            fitted > plain + 5.0 && (fitted + 16.0).abs() < 2.0,
            "{plain} {fitted}"
        );
    }

    #[test]
    fn a_preset_needs_optimising() {
        let parse = |args: &str| Cli::try_parse_from(args.split(' '));
        assert!(parse("micky record --optimise --preset noisy-room").is_ok());
        assert!(parse("micky record --optimise").is_ok());
        assert!(parse("micky record --preset natural").is_err());
        assert!(parse("micky record --seconds 0").is_err());
        assert!(parse("micky test a b --preset natural --no-save").is_ok());
        assert!(parse("micky optimise a b --preset clear-voice").is_ok());
        assert!(parse("micky optimise a b --preset loud").is_err());
        assert!(parse("micky capture").is_err());
    }

    #[test]
    fn command_line_definition_is_valid() {
        Cli::command().debug_assert();
    }
}
