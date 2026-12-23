//! Command line types and handlers.

use std::io::Write;
use std::time::{Duration, Instant};

use clap::{CommandFactory, Parser, Subcommand};

use crate::capture::{MicCapture, is_all_zero};
use crate::devices::{AudioBackend, CpalBackend, find_mic, visible};
use crate::error::{MickyError, Result};
use crate::permission;
use crate::types::{MicInfo, PermissionStatus, StreamState, ZeroCause};

const POLL: Duration = Duration::from_millis(20);
/// How long the user gets to answer the macOS permission prompt.
const PERMISSION_WAIT: Duration = Duration::from_secs(30);
/// How long a mic may take to deliver its first audio.
const START_WAIT: Duration = Duration::from_secs(3);

#[derive(Debug, Parser)]
#[command(name = "micky", version, about)]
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
    },
    /// Record briefly and report what arrived, for testing
    #[command(hide = true)]
    Capture {
        /// Id or part of the name; the default mic if left out
        mic: Option<String>,
        #[arg(long, default_value_t = 5.0, value_parser = seconds)]
        seconds: f32,
    },
}

fn seconds(text: &str) -> std::result::Result<f32, String> {
    match text.parse::<f32>() {
        Ok(s) if s > 0.0 && s <= 3600.0 => Ok(s),
        _ => Err("must be a number of seconds above 0 and up to 3600".into()),
    }
}

pub fn run(cli: Cli) -> Result<()> {
    let (out, err) = (&mut std::io::stdout(), &mut std::io::stderr());
    match cli.command {
        Some(Command::List { all }) => list(&CpalBackend, all, out, err),
        Some(Command::Capture { mic, seconds }) => {
            capture(&CpalBackend, mic.as_deref(), seconds, out)
        }
        None => Ok(Cli::command().print_help()?),
    }
}

fn list(
    backend: &dyn AudioBackend,
    all: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<()> {
    let found = backend.list()?;
    for message in &found.skipped {
        writeln!(err, "micky: {message}")?;
    }
    let mics = found.mics;
    let shown = visible(&mics, all);
    if shown.is_empty() {
        writeln!(out, "No microphones found.")?;
    } else {
        write_table(&shown, out)?;
    }
    let hidden = mics.len() - shown.len();
    if hidden > 0 {
        let inputs = if hidden == 1 { "input" } else { "inputs" };
        writeln!(
            out,
            "\n{hidden} virtual {inputs} hidden. Show with: micky list --all"
        )?;
    }
    Ok(())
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
        let channels = match m.channels {
            1 => "mono".into(),
            2 => "stereo".into(),
            n => n.to_string(),
        };
        writeln!(
            out,
            "{marker} {:name_width$}  {:10}  {rate:>8}  {channels}",
            m.name,
            m.transport.label()
        )?;
    }
    if mics.iter().any(|m| m.is_default) {
        writeln!(out, "\n* default input")?;
    }
    Ok(())
}

fn capture(
    backend: &dyn AudioBackend,
    query: Option<&str>,
    seconds: f32,
    out: &mut dyn Write,
) -> Result<()> {
    let mics = backend.list()?.mics;
    let mic = match query {
        Some(query) => find_mic(&mics, query)?,
        None => default_mic(&mics)?,
    };
    let status = permission::status();
    writeln!(out, "permission: {status:?}")?;
    let mut capture = backend.open(&mic)?;
    if status == PermissionStatus::NotDetermined {
        writeln!(out, "waiting for you to answer the macOS prompt")?;
        wait_for_permission(&mut capture)?;
    }

    let samples = record(&mut capture, Duration::from_secs_f32(seconds));
    let (mic, source) = (&capture.mic, &capture.source);
    writeln!(
        out,
        "{}: {} frames at {} Hz = {:.3} s, {} dropped, {} xruns, RMS {:.1} dBFS, {:?}",
        mic.name,
        samples.len(),
        mic.sample_rate,
        samples.len() as f64 / f64::from(mic.sample_rate),
        source.dropped_frames(),
        source.xruns(),
        rms_db(&samples),
        source.state(),
    )?;
    if samples.is_empty() {
        return Err(MickyError::Other(format!("{}: no audio arrived", mic.name)));
    }
    if is_all_zero(&samples, mic.sample_rate) {
        // Asked again, because the user may have just answered the prompt.
        let cause = permission::diagnose_zeros(permission::status(), mic.transport, false);
        if cause == ZeroCause::PermissionDenied {
            return Err(MickyError::PermissionDenied);
        }
        writeln!(out, "all zero: {}", permission::zero_message(cause))?;
    }
    Ok(())
}

fn default_mic(mics: &[MicInfo]) -> Result<MicInfo> {
    let default = mics.iter().find(|m| m.is_default);
    default.or(mics.first()).cloned().ok_or(MickyError::NoMics)
}

/// Until the first non-zero sample, a refusal, or the end of `PERMISSION_WAIT`.
fn wait_for_permission(capture: &mut MicCapture) -> Result<()> {
    let start = Instant::now();
    let (mut audio, mut marks) = (Vec::new(), Vec::new());
    while start.elapsed() < PERMISSION_WAIT {
        audio.clear();
        marks.clear();
        capture.source.drain(&mut audio, &mut marks);
        if audio.iter().any(|s| *s != 0.0) {
            break;
        }
        permission::check(permission::status())?;
        std::thread::sleep(POLL);
    }
    Ok(())
}

/// Records for `length` of wall time, counted from the first audio, so that the number of frames
/// shows whether the mic really delivered everything.
fn record(capture: &mut MicCapture, length: Duration) -> Vec<f32> {
    let (mut audio, mut marks) = (Vec::new(), Vec::new());
    // Audio queued while waiting for the prompt does not belong to the recording.
    capture.source.drain(&mut audio, &mut marks);
    audio.clear();
    let opened = Instant::now();
    let mut first_audio = None;
    while capture.source.state() == StreamState::Running {
        capture.source.drain(&mut audio, &mut marks);
        if first_audio.is_none() && !audio.is_empty() {
            first_audio = Some(Instant::now());
        }
        match first_audio {
            Some(start) if start.elapsed() >= length => break,
            None if opened.elapsed() >= START_WAIT => break,
            _ => std::thread::sleep(POLL),
        }
    }
    capture.source.drain(&mut audio, &mut marks);
    audio
}

fn rms_db(x: &[f32]) -> f64 {
    let power = x.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / x.len().max(1) as f64;
    (10.0 * power.log10()).max(-120.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::DeviceList;
    use crate::devices::tests::mic;
    use crate::types::Transport;

    struct Fixed(Vec<MicInfo>);

    impl AudioBackend for Fixed {
        fn list(&self) -> Result<DeviceList> {
            Ok(DeviceList {
                mics: self.0.clone(),
                skipped: vec![],
            })
        }

        fn open(&self, _: &MicInfo) -> Result<MicCapture> {
            unreachable!("listing never opens a mic")
        }
    }

    fn list_output(mics: Vec<MicInfo>, all: bool) -> String {
        let mut out = Vec::new();
        list(&Fixed(mics), all, &mut out, &mut Vec::new()).unwrap();
        String::from_utf8(out).unwrap()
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
        let (mut out, mut err) = (Vec::new(), Vec::new());
        list(&Broken, false, &mut out, &mut err).unwrap();
        assert_eq!(out, b"No microphones found.\n");
        assert_eq!(err, b"micky: skipping Dock: no format\n");
    }

    #[test]
    fn command_line_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn wrong_usage_exits_with_2() {
        let e = Cli::try_parse_from(["micky", "--nonsense"]).unwrap_err();
        assert_eq!(e.exit_code(), 2);
    }
}
