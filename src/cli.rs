//! Command line types and handlers.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};

use crate::analysis::analyse_mic;
use crate::capture::clock::fit_clock;
use crate::capture::is_all_zero;
use crate::capture::multi::MultiRecorder;
use crate::devices::{AudioBackend, CpalBackend, find_mic, visible};
use crate::dsp::loudness::integrated_lufs;
use crate::dsp::{amp_to_db, rms_db};
use crate::engine::{EngineCmd, EngineCore, EngineEvent};
use crate::error::{MickyError, Result};
use crate::optimiser::presets::tune;
use crate::optimiser::{CHAIN_RATE, optimise};
use crate::paths::slugs;
use crate::permission;
use crate::take::{TakeFile, TakeRequest};
use crate::tui;
use crate::types::{
    MicInfo, MicMetrics, MicTuning, PermissionStatus, Preset, Recording, StreamState, ZeroCause,
};
use crate::wav::{read_wav, write_wav};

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
        /// Ids or parts of names; the default mic if left out
        mics: Vec<String>,
        #[arg(long, default_value_t = 5.0, value_parser = seconds)]
        seconds: f32,
        /// Save a WAV per mic here, replacing earlier ones
        #[arg(long, value_name = "DIR")]
        out: Option<PathBuf>,
        /// Record straight to disk and save a cleaned-up copy as well
        #[arg(long, requires = "out")]
        optimise: bool,
        #[arg(long, value_enum, default_value_t, requires = "optimise")]
        preset: Preset,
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
        Some(Command::Capture {
            mics,
            seconds,
            out: out_dir,
            optimise: true,
            preset,
        }) => {
            let request = TakeRequest {
                mics: choose_mics(&CpalBackend.list()?.mics, &mics)?
                    .into_iter()
                    .map(|mic| (mic, MicTuning::default()))
                    .collect(),
                preset: Some(preset),
                dir: out_dir.expect("clap requires it"),
            };
            let core = EngineCore::new(Box::new(CpalBackend), permission::status);
            take(core, request, Duration::from_secs_f32(seconds), out, err)
        }
        Some(Command::Capture {
            mics,
            seconds,
            out: out_dir,
            ..
        }) => {
            let options = CaptureOptions {
                mics,
                length: Duration::from_secs_f32(seconds),
                out_dir,
            };
            capture(&CpalBackend, permission::status, &options, out, err)
        }
        Some(Command::Analyse { silence, speech }) => analyse(&silence, &speech, out),
        Some(Command::Optimise {
            input,
            output,
            preset,
            silence,
        }) => optimise_file(&input, &output, preset, silence.as_deref(), out),
        None if std::io::stdout().is_terminal() => tui::run(Box::new(CpalBackend)),
        None => Err(MickyError::NotATerminal),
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

/// Records to files for `length`, and reports silence from a mic when it starts and ends.
fn take(
    mut core: EngineCore,
    request: TakeRequest,
    length: Duration,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<()> {
    let begun = Instant::now();
    let mut silent: Vec<Option<ZeroCause>> = Vec::new();
    let mut events = core.handle(EngineCmd::StartTake(request));
    let mut stopping = false;
    loop {
        for event in events {
            match event {
                EngineEvent::MicFailed { message, .. } | EngineEvent::Error(message) => {
                    writeln!(err, "micky: {message}")?;
                }
                EngineEvent::Live(readings) => {
                    silent.resize(readings.len(), None);
                    for (was, now) in silent.iter_mut().zip(readings) {
                        if *was != now.zero_cause {
                            *was = now.zero_cause;
                            let (at, name) = (begun.elapsed().as_secs_f32(), &now.mic.name);
                            let what = now.zero_cause.map_or("has sound", permission::zero_message);
                            writeln!(out, "{at:.1} s: {name}: {what}")?;
                            out.flush()?;
                        }
                    }
                }
                EngineEvent::TakeFinished(files) => {
                    for file in files {
                        write_take_file(&file, out)?;
                    }
                    return Ok(());
                }
                EngineEvent::Stopped => {
                    return Err(MickyError::Other("nothing was recorded".into()));
                }
                _ => {}
            }
        }
        if stopping {
            return Ok(());
        }
        stopping = begun.elapsed() >= length;
        events = match stopping {
            true => core.handle(EngineCmd::StopTake),
            false => {
                std::thread::sleep(POLL);
                core.step()
            }
        };
    }
}

fn write_take_file(file: &TakeFile, out: &mut dyn Write) -> Result<()> {
    writeln!(
        out,
        "{}: {:.3} s, {} dropped, {:?}",
        file.mic.name, file.secs, file.dropped_frames, file.state
    )?;
    for path in [Some(&file.original), file.optimised.as_ref()]
        .into_iter()
        .flatten()
    {
        writeln!(out, "wrote {}", path.display())?;
    }
    Ok(())
}

struct CaptureOptions {
    mics: Vec<String>,
    length: Duration,
    out_dir: Option<PathBuf>,
}

fn capture(
    backend: &dyn AudioBackend,
    permission: fn() -> PermissionStatus,
    options: &CaptureOptions,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<()> {
    let mics = choose_mics(&backend.list()?.mics, &options.mics)?;
    let status = permission();
    writeln!(out, "permission: {status:?}")?;
    let (mut recorder, failed) = MultiRecorder::start(backend, &mics)?;
    for (mic, e) in &failed {
        writeln!(err, "micky: {} did not open: {e}", mic.name)?;
    }
    if status == PermissionStatus::NotDetermined {
        writeln!(out, "waiting for you to answer the macOS prompt")?;
        wait_for_permission(&mut recorder, permission)?;
    }

    record(&mut recorder, options.length);
    let xruns: Vec<u32> = (0..recorder.mics().len())
        .map(|i| recorder.xruns(i))
        .collect();
    let recordings = recorder.stop();
    for (recording, xruns) in recordings.iter().zip(xruns) {
        report(recording, xruns, out)?;
    }
    if recordings.iter().all(|r| r.samples.is_empty()) {
        return Err(MickyError::Other("no audio arrived".into()));
    }

    // Asked again, because the user may have just answered the prompt.
    let status = permission();
    for recording in &recordings {
        let mic = &recording.mic;
        if !is_all_zero(&recording.samples, mic.sample_rate) {
            continue;
        }
        let other_has_signal = recordings.iter().any(|r| {
            r.mic.id != mic.id
                && !r.mic.transport.is_virtual()
                && r.samples.iter().any(|s| *s != 0.0)
        });
        let cause = permission::diagnose_zeros(status, mic.transport, other_has_signal);
        if cause == ZeroCause::PermissionDenied {
            return Err(MickyError::PermissionDenied);
        }
        let message = permission::zero_message(cause);
        writeln!(out, "{}: all zero. {message}", mic.name)?;
    }

    if let Some(dir) = &options.out_dir {
        std::fs::create_dir_all(dir)?;
        let names = slugs(recordings.iter().map(|r| r.mic.name.as_str()));
        for (recording, name) in recordings.iter().zip(names) {
            let path = dir.join(name).with_extension("wav");
            write_wav(&path, &recording.samples, recording.sample_rate())?;
            writeln!(out, "wrote {}", path.display())?;
        }
    }
    Ok(())
}

fn report(recording: &Recording, xruns: u32, out: &mut dyn Write) -> Result<()> {
    let nominal = f64::from(recording.sample_rate());
    let frames = recording.samples.len();
    let clock = fit_clock(&recording.marks, recording.sample_rate());
    let rate = if clock.reliable {
        let ppm = (clock.rate_hz / nominal - 1.0) * 1e6;
        format!("measured {:.3} Hz ({ppm:+.1} ppm)", clock.rate_hz)
    } else {
        "rate not measured (needs 5 s or more)".into()
    };
    writeln!(
        out,
        "{}: {frames} frames at {nominal} Hz = {:.3} s, {rate}, {} dropped, {xruns} xruns, \
         RMS {:.1} dBFS, {:?}",
        recording.mic.name,
        frames as f64 / nominal,
        recording.dropped_frames,
        rms_db(&recording.samples),
        recording.state,
    )?;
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

/// Until the first non-zero sample, a refusal, or the end of `PERMISSION_WAIT`.
fn wait_for_permission(
    recorder: &mut MultiRecorder,
    permission: fn() -> PermissionStatus,
) -> Result<()> {
    recorder.keep_audio(false);
    let start = Instant::now();
    let mut signal = false;
    while start.elapsed() < PERMISSION_WAIT {
        recorder.poll(&mut |_, new| signal |= new.iter().any(|s| *s != 0.0));
        if signal {
            break;
        }
        permission::check(permission())?;
        std::thread::sleep(POLL);
    }
    Ok(())
}

/// Records for `length` of wall time, counted from when every running mic has delivered audio, so
/// that the number of frames shows whether the mics really delivered everything.
fn record(recorder: &mut MultiRecorder, length: Duration) {
    recorder.keep_audio(true);
    let begun = Instant::now();
    let mut all_started = None;
    loop {
        recorder.poll(&mut |_, _| {});
        let states = recorder.states();
        let running = |i: usize| states[i] == StreamState::Running;
        if !(0..states.len()).any(running) {
            break;
        }
        if all_started.is_none()
            && ((0..states.len()).all(|i| !running(i) || recorder.frames(i) > 0)
                || begun.elapsed() >= START_WAIT)
        {
            all_started = Some(Instant::now());
        }
        if all_started.is_some_and(|start| start.elapsed() >= length) {
            break;
        }
        std::thread::sleep(POLL);
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;
    use crate::capture::MicCapture;
    use crate::capture::fake::FakeBackend;
    use crate::devices::DeviceList;
    use crate::devices::tests::mic;
    use crate::synth::{mix, speech_like, voice_like, white_noise};
    use crate::testing::TempDir;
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

    /// Runs `capture` on fakes that deliver audio four times faster than real time. Audio follows
    /// the clock, not the number of sleeps, so a slow machine gets the same amount.
    fn capture_fakes(
        mics: Vec<(MicInfo, Vec<f32>)>,
        permission: fn() -> PermissionStatus,
        queries: &[&str],
        out_dir: Option<&std::path::Path>,
    ) -> (Result<()>, String) {
        let fake = FakeBackend::new(mics);
        let options = CaptureOptions {
            mics: queries.iter().map(|q| q.to_string()).collect(),
            length: Duration::from_millis(400),
            out_dir: out_dir.map(Into::into),
        };
        while_pumping(&fake, |out| {
            capture(&fake, permission, &options, out, &mut Vec::new())
        })
    }

    fn while_pumping(
        fake: &FakeBackend,
        run: impl FnOnce(&mut dyn Write) -> Result<()>,
    ) -> (Result<()>, String) {
        let pump = fake.clone();
        let done = std::sync::Arc::new(());
        let running = std::sync::Arc::downgrade(&done);
        let pumping = std::thread::spawn(move || {
            let start = Instant::now();
            let mut pumped = 0;
            while running.strong_count() > 0 {
                let due = (start.elapsed().as_secs_f64() * 4.0 * 48_000.0) as u64;
                // Less than the rings hold, even after a long stall.
                let step = (due - pumped).min(48_000);
                pump.pump(step);
                pumped += step;
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        let mut out = Vec::new();
        let result = run(&mut out);
        drop(done);
        pumping.join().unwrap();
        (result, String::from_utf8(out).unwrap())
    }

    fn noise(seed: u64) -> Vec<f32> {
        white_noise(-20.0, 48_000, 10.0, seed)
    }

    #[test]
    fn capture_writes_one_wav_per_mic() {
        let dir = TempDir::new();
        let dest = dir.path().join("new/folder");
        let mics = vec![
            (mic("a", "USB Mic", Transport::Usb), noise(1)),
            (mic("b", "USB Mic", Transport::Usb), noise(2)),
        ];
        let (result, out) = capture_fakes(
            mics,
            || PermissionStatus::Authorized,
            &["a", "b", "a"],
            Some(&dest),
        );
        result.unwrap();
        assert_eq!(out.matches("0 dropped").count(), 2, "{out}");
        for (file, seed) in [("usb-mic.wav", 1), ("usb-mic-2.wav", 2)] {
            let (samples, rate) = read_wav(&dest.join(file)).unwrap();
            assert_eq!(rate, 48_000);
            // The recording starts a little after the mic does.
            let all = noise(seed);
            let start = all.windows(8).position(|w| *w == samples[..8]).unwrap();
            let end = all.len().min(start + samples.len());
            assert_eq!(samples[..end - start], all[start..end]);
        }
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
    fn a_take_saves_both_files_and_reports_silence() {
        let dir = TempDir::new();
        let fake = FakeBackend::new(vec![
            (mic("a", "Mic A", Transport::Usb), noise(1)),
            (mic("s", "Silent", Transport::Usb), vec![]),
        ]);
        let request = |fail: bool| TakeRequest {
            mics: fake
                .list()
                .unwrap()
                .mics
                .into_iter()
                .map(|m| (m, MicTuning::default()))
                .collect(),
            preset: Some(Preset::Natural),
            dir: dir.path().join(if fail { "mic-a.wav/no" } else { "" }),
        };
        let core = || EngineCore::new(Box::new(fake.clone()), || PermissionStatus::Authorized);
        let length = Duration::from_millis(400);
        let (result, out) = while_pumping(&fake, |out| {
            take(core(), request(false), length, out, &mut Vec::new())
        });
        result.unwrap();
        assert!(out.contains(" s: Silent: The mic is on but"), "{out}");
        assert_eq!(out.matches("0 dropped, Running").count(), 2, "{out}");
        assert_eq!(out.matches("wrote ").count(), 4, "{out}");
        let (samples, _) = read_wav(&dir.path().join("mic-a.wav")).unwrap();
        assert!(samples.len() > 48_000 && samples == noise(1)[..samples.len()]);
        assert!(dir.path().join("silent.optimised.wav").exists());

        let mut err = Vec::new();
        let result = take(core(), request(true), length, &mut Vec::new(), &mut err);
        assert!(result.is_err());
        assert!(String::from_utf8(err).unwrap().contains("cannot record to"));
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
    fn presets_need_optimising_and_that_needs_a_place() {
        let parse = |args: &str| Cli::try_parse_from(args.split(' '));
        assert!(parse("micky capture --optimise --out x --preset noisy-room").is_ok());
        assert!(parse("micky capture --out x").is_ok());
        assert!(parse("micky capture --optimise").is_err());
        assert!(parse("micky capture --out x --preset natural").is_err());
        assert!(parse("micky optimise a b --preset clear-voice").is_ok());
        assert!(parse("micky optimise a b --preset loud").is_err());
    }

    #[test]
    fn silent_mics_are_explained() {
        let silent = |t| (mic("s", "Silent", t), vec![]);
        let working = (mic("w", "Working", Transport::BuiltIn), noise(1));
        let denied = || PermissionStatus::Unknown;

        let (result, _) = capture_fakes(vec![silent(Transport::Usb)], denied, &[], None);
        assert_eq!(result.unwrap_err().exit_code(), 3);

        let both = vec![silent(Transport::Usb), working];
        let (result, out) = capture_fakes(both, denied, &["silent", "working"], None);
        result.unwrap();
        assert!(out.contains("Silent: all zero. The mic is on but"), "{out}");

        let idle = vec![silent(Transport::Virtual)];
        let (result, out) = capture_fakes(idle, denied, &[], None);
        result.unwrap();
        assert!(out.contains("virtual input"), "{out}");
    }

    #[test]
    fn a_refused_prompt_ends_the_wait() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static ASKED: AtomicBool = AtomicBool::new(false);
        let status = || match ASKED.swap(true, Ordering::Relaxed) {
            false => PermissionStatus::NotDetermined,
            true => PermissionStatus::Denied,
        };
        let mics = vec![(mic("a", "Mic", Transport::BuiltIn), vec![])];
        let (result, out) = capture_fakes(mics, status, &[], None);
        assert_eq!(result.unwrap_err().exit_code(), 3);
        assert!(out.contains("answer the macOS prompt"));
    }

    #[test]
    fn capture_needs_a_mic() {
        let (result, _) = capture_fakes(vec![], || PermissionStatus::Authorized, &[], None);
        assert_eq!(result.unwrap_err().exit_code(), 4);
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
