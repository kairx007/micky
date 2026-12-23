//! Owns the audio on its own thread, so that a slow terminal cannot cost any audio.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::analysis::levels::LevelMeter;
use crate::capture::multi::MultiRecorder;
use crate::devices::AudioBackend;
use crate::dsp::spectrum::LiveSpectrum;
use crate::permission;
use crate::types::{LevelReading, MicInfo, PermissionStatus, Spectrum, StreamState, ZeroCause};

/// Name of the engine's thread.
pub const THREAD: &str = "engine";

const POLL: Duration = Duration::from_millis(20);
/// Steps per `Live` event.
const LIVE_EVERY: u32 = 2;
pub const LIVE_PER_SEC: u32 = 1000 / (POLL.as_millis() as u32 * LIVE_EVERY);

#[derive(Clone, Debug, PartialEq)]
pub enum EngineCmd {
    /// Look for mics. Does not disturb monitoring.
    Refresh,
    /// Open these mics and report their levels, instead of any that are open.
    Monitor(Vec<MicInfo>),
    /// Close all mics.
    Stop,
    Quit,
}

#[derive(Clone, Debug, PartialEq)]
pub enum EngineEvent {
    Permission(PermissionStatus),
    Devices(Vec<MicInfo>),
    Live(Vec<LiveReading>),
    MicFailed {
        mic: MicInfo,
        message: String,
    },
    Error(String),
    /// All mics are closed: after `Stop`, or because none could be opened.
    Stopped,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LiveReading {
    pub mic: MicInfo,
    pub level: LevelReading,
    pub spectrum: Spectrum,
    pub state: StreamState,
    pub zero_cause: Option<ZeroCause>,
    pub dropped_frames: u64,
}

/// The engine without its thread: no sleeping and no clock, so tests control it completely.
pub struct EngineCore {
    backend: Box<dyn AudioBackend>,
    permission: fn() -> PermissionStatus,
    monitor: Option<Monitor>,
}

struct Monitor {
    recorder: MultiRecorder,
    mics: Vec<MicInfo>,
    tracks: Vec<Track>,
    steps: u32,
}

struct Track {
    level: LevelMeter,
    spectrum: LiveSpectrum,
    /// Exact zeros at the end of what has been heard so far.
    zeros: u64,
    /// That many zeros make a second.
    second: u64,
    heard_signal: bool,
}

impl EngineCore {
    pub fn new(backend: Box<dyn AudioBackend>, permission: fn() -> PermissionStatus) -> Self {
        EngineCore {
            backend,
            permission,
            monitor: None,
        }
    }

    pub fn handle(&mut self, cmd: EngineCmd) -> Vec<EngineEvent> {
        match cmd {
            EngineCmd::Refresh => self.refresh(),
            EngineCmd::Monitor(mics) => self.start_monitor(&mics),
            EngineCmd::Stop | EngineCmd::Quit => {
                self.monitor = None;
                vec![EngineEvent::Stopped]
            }
        }
    }

    fn refresh(&self) -> Vec<EngineEvent> {
        let mut events = vec![EngineEvent::Permission((self.permission)())];
        match self.backend.list() {
            Ok(found) => {
                events.push(EngineEvent::Devices(found.mics));
                events.extend(found.skipped.into_iter().map(EngineEvent::Error));
            }
            Err(e) => events.push(EngineEvent::Error(e.to_string())),
        }
        events
    }

    fn start_monitor(&mut self, mics: &[MicInfo]) -> Vec<EngineEvent> {
        // Closed first: a mic in both the old and the new set must not be opened twice.
        self.monitor = None;
        match MultiRecorder::start(self.backend.as_ref(), mics) {
            Ok((mut recorder, failed)) => {
                recorder.keep_audio(false);
                let mics = recorder.mics();
                self.monitor = Some(Monitor {
                    tracks: mics.iter().map(|m| Track::new(m.sample_rate)).collect(),
                    mics,
                    recorder,
                    steps: 0,
                });
                failed
                    .into_iter()
                    .map(|(mic, e)| EngineEvent::MicFailed {
                        mic,
                        message: e.to_string(),
                    })
                    .collect()
            }
            Err(e) => vec![EngineEvent::Error(e.to_string()), EngineEvent::Stopped],
        }
    }

    /// Reads all open mics once. Call it about every 20 ms.
    pub fn step(&mut self) -> Vec<EngineEvent> {
        let Some(monitor) = &mut self.monitor else {
            return vec![];
        };
        let tracks = &mut monitor.tracks;
        monitor.recorder.poll(&mut |i, new| tracks[i].push(new));
        monitor.steps += 1;
        if monitor.steps < LIVE_EVERY {
            return vec![];
        }
        monitor.steps = 0;
        vec![EngineEvent::Live(monitor.readings(self.permission))]
    }
}

impl Monitor {
    fn readings(&self, permission: fn() -> PermissionStatus) -> Vec<LiveReading> {
        let states = self.recorder.states();
        let has_signal =
            |i: usize| self.tracks[i].heard_signal && !self.mics[i].transport.is_virtual();
        (0..self.mics.len())
            .map(|i| {
                let (mic, track) = (&self.mics[i], &self.tracks[i]);
                let zero_cause = track.is_all_zero().then(|| {
                    let other = (0..self.mics.len()).any(|j| j != i && has_signal(j));
                    permission::diagnose_zeros(permission(), mic.transport, other)
                });
                LiveReading {
                    mic: mic.clone(),
                    level: track.level.reading(),
                    spectrum: track.spectrum.bands(),
                    state: states[i],
                    zero_cause,
                    dropped_frames: self.recorder.dropped_frames(i),
                }
            })
            .collect()
    }
}

impl Track {
    fn new(rate: u32) -> Self {
        Track {
            level: LevelMeter::new(rate),
            spectrum: LiveSpectrum::new(rate),
            zeros: 0,
            second: u64::from(rate),
            heard_signal: false,
        }
    }

    fn push(&mut self, x: &[f32]) {
        self.level.push(x);
        self.spectrum.push(x);
        match x.iter().rposition(|s| *s != 0.0) {
            Some(last) => {
                self.zeros = (x.len() - 1 - last) as u64;
                self.heard_signal = true;
            }
            None => self.zeros += x.len() as u64,
        }
    }

    fn is_all_zero(&self) -> bool {
        self.zeros >= self.second
    }
}

/// The engine on its own thread. Dropping it closes all mics.
pub struct Engine {
    commands: Sender<EngineCmd>,
    events: Receiver<EngineEvent>,
    thread: Option<JoinHandle<()>>,
}

impl Engine {
    pub fn spawn(backend: Box<dyn AudioBackend>) -> Self {
        let (commands, inbox) = channel();
        let (outbox, events) = channel();
        let mut core = EngineCore::new(backend, permission::status);
        let thread = std::thread::Builder::new()
            .name(THREAD.into())
            .spawn(move || run(&mut core, &inbox, &outbox))
            .expect("the system can start a thread");
        Engine {
            commands,
            events,
            thread: Some(thread),
        }
    }

    pub fn send(&self, cmd: EngineCmd) {
        // Fails only when the thread is gone, which `failure` reports.
        let _ = self.commands.send(cmd);
    }

    pub fn try_events(&self) -> Vec<EngineEvent> {
        self.events.try_iter().collect()
    }

    /// Why the thread ended, if it did: without `Quit` that means it panicked.
    pub fn failure(&mut self) -> Option<String> {
        let thread = self.thread.take_if(|t| t.is_finished())?;
        let payload = thread.join().err()?;
        let text = payload.downcast_ref::<String>().map(String::as_str);
        let text = text.or(payload.downcast_ref::<&str>().copied());
        Some(text.unwrap_or("unknown reason").into())
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.send(EngineCmd::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(core: &mut EngineCore, inbox: &Receiver<EngineCmd>, outbox: &Sender<EngineEvent>) {
    loop {
        let mut events = match inbox.recv_timeout(POLL) {
            Ok(EngineCmd::Quit) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(cmd) => core.handle(cmd),
            Err(RecvTimeoutError::Timeout) => vec![],
        };
        events.extend(core.step());
        for event in events {
            if outbox.send(event).is_err() {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::fake::FakeBackend;
    use crate::devices::tests::mic;
    use crate::synth::{silence, sine, white_noise};
    use crate::types::Transport;

    fn authorized() -> PermissionStatus {
        PermissionStatus::Authorized
    }

    /// A: a -20 dBFS tone. B: noise at -40.
    fn two() -> (FakeBackend, Vec<MicInfo>, EngineCore) {
        let fake = FakeBackend::new(vec![
            (
                mic("a", "Mic A", Transport::Usb),
                sine(1000.0, -20.0, 48_000, 5.0),
            ),
            (
                mic("b", "Mic B", Transport::BuiltIn),
                white_noise(-40.0, 48_000, 5.0, 1),
            ),
        ]);
        core(fake, authorized)
    }

    fn core(
        fake: FakeBackend,
        permission: fn() -> PermissionStatus,
    ) -> (FakeBackend, Vec<MicInfo>, EngineCore) {
        let mics = fake.list().unwrap().mics;
        let core = EngineCore::new(Box::new(fake.clone()), permission);
        (fake, mics, core)
    }

    /// Runs for some seconds of fake time and returns all `Live` events.
    fn live(fake: &FakeBackend, core: &mut EngineCore, secs: f64) -> Vec<Vec<LiveReading>> {
        let mut all = Vec::new();
        for _ in 0..(secs * 50.0).round() as u32 {
            fake.pump(960);
            for event in core.step() {
                match event {
                    EngineEvent::Live(readings) => all.push(readings),
                    other => panic!("{other:?}"),
                }
            }
        }
        all
    }

    #[test]
    fn refresh_lists_mics_and_permission() {
        let (_, mics, mut core) = two();
        assert_eq!(
            core.handle(EngineCmd::Refresh),
            [
                EngineEvent::Permission(PermissionStatus::Authorized),
                EngineEvent::Devices(mics)
            ]
        );
    }

    #[test]
    fn monitoring_reports_25_times_a_second() {
        let (fake, mics, mut core) = two();
        assert_eq!(core.step(), []);
        assert_eq!(core.handle(EngineCmd::Monitor(mics.clone())), []);
        let events = live(&fake, &mut core, 2.0);
        assert_eq!(events.len(), 50);
        let last = events.last().unwrap();
        assert_eq!(last[0].mic, mics[0]);
        assert!((last[0].level.rms_db + 20.0).abs() < 0.2);
        assert!((last[1].level.rms_db + 40.0).abs() < 0.5);
        let kilohertz = last[0]
            .spectrum
            .centers_hz
            .iter()
            .position(|h| *h == 1000.0);
        assert!((last[0].spectrum.levels_db[kilohertz.unwrap()] + 20.0).abs() < 0.3);
        for reading in last {
            assert_eq!(reading.state, StreamState::Running);
            assert_eq!((reading.zero_cause, reading.dropped_frames), (None, 0));
        }
    }

    #[test]
    fn refresh_does_not_disturb_monitoring() {
        let (fake, mics, mut core) = two();
        core.handle(EngineCmd::Monitor(mics));
        let before = live(&fake, &mut core, 1.0).pop().unwrap();
        core.handle(EngineCmd::Refresh);
        assert!(fake.is_open(0) && fake.is_open(1));
        let after = live(&fake, &mut core, 0.04).pop().unwrap();
        assert!((before[0].level.rms_db - after[0].level.rms_db).abs() < 0.1);
    }

    #[test]
    fn stop_and_a_new_selection_close_mics() {
        let (fake, mics, mut core) = two();
        core.handle(EngineCmd::Monitor(mics.clone()));
        assert!(fake.is_open(0) && fake.is_open(1));
        core.handle(EngineCmd::Monitor(mics[1..].to_vec()));
        assert!(!fake.is_open(0) && fake.is_open(1));
        assert_eq!(core.handle(EngineCmd::Stop), [EngineEvent::Stopped]);
        assert!(!fake.is_open(0) && !fake.is_open(1));
        assert_eq!(core.step(), []);
    }

    #[test]
    fn one_failing_mic_is_reported_and_the_other_runs() {
        let (fake, mics, mut core) = two();
        fake.fail_open(0, Some(cpal::ErrorKind::DeviceBusy));
        match &core.handle(EngineCmd::Monitor(mics.clone()))[..] {
            [EngineEvent::MicFailed { mic, message }] => {
                assert_eq!(*mic, mics[0]);
                assert!(message.starts_with("Mic A: "), "{message}");
            }
            other => panic!("{other:?}"),
        }
        let last = live(&fake, &mut core, 0.1).pop().unwrap();
        assert_eq!(last.len(), 1);
        assert_eq!(last[0].mic, mics[1]);
    }

    #[test]
    fn all_mics_failing_is_an_error_and_stops() {
        let (fake, mics, mut core) = two();
        fake.fail_open(0, Some(cpal::ErrorKind::DeviceBusy));
        fake.fail_open(1, Some(cpal::ErrorKind::PermissionDenied));
        let events = core.handle(EngineCmd::Monitor(mics));
        assert_eq!(
            events,
            [
                EngineEvent::Error(permission::DENIED_MESSAGE.into()),
                EngineEvent::Stopped
            ]
        );
        assert_eq!(core.step(), []);
    }

    #[test]
    fn zeros_are_explained_after_a_second_and_forgotten_at_the_first_sound() {
        let quiet_start = [silence(48_000, 1.5), white_noise(-40.0, 48_000, 1.0, 1)].concat();
        let make = |permission| {
            core(
                FakeBackend::new(vec![(mic("a", "A", Transport::Usb), quiet_start.clone())]),
                permission,
            )
        };
        let (fake, mics, mut core) = make(|| PermissionStatus::Unknown);
        core.handle(EngineCmd::Monitor(mics));
        let causes: Vec<_> = live(&fake, &mut core, 2.0)
            .iter()
            .map(|r| r[0].zero_cause)
            .collect();
        // An event every 40 ms: 1 s is the 25th, 1.5 s falls between the 37th and the 38th.
        assert_eq!(causes[..24], [None; 24]);
        assert_eq!(causes[24..37], [Some(ZeroCause::PermissionDenied); 13]);
        assert_eq!(causes[37..], [None; 13]);

        let (fake, mics, mut core) = make(authorized);
        core.handle(EngineCmd::Monitor(mics));
        let last = live(&fake, &mut core, 1.2).pop().unwrap();
        assert_eq!(last[0].zero_cause, Some(ZeroCause::MutedOrHardware));
    }

    #[test]
    fn a_working_mic_rules_out_permission_for_a_silent_one() {
        let (fake, mics, mut core) = core(
            FakeBackend::new(vec![
                (mic("a", "A", Transport::Usb), vec![]),
                (
                    mic("b", "B", Transport::BuiltIn),
                    white_noise(-40.0, 48_000, 2.0, 1),
                ),
                (mic("v", "V", Transport::Virtual), vec![]),
            ]),
            || PermissionStatus::Unknown,
        );
        core.handle(EngineCmd::Monitor(mics));
        let last = live(&fake, &mut core, 1.2).pop().unwrap();
        let causes: Vec<_> = last.iter().map(|r| r.zero_cause).collect();
        let (muted, idle) = (ZeroCause::MutedOrHardware, ZeroCause::VirtualIdle);
        assert_eq!(causes, [Some(muted), None, Some(idle)]);
    }

    #[test]
    fn lost_mics_and_dropped_audio_show_up() {
        let (fake, mics, mut core) = two();
        core.handle(EngineCmd::Monitor(mics));
        live(&fake, &mut core, 0.1);
        fake.set_state(0, StreamState::Lost);
        fake.drop_frames(1, 480);
        let last = live(&fake, &mut core, 0.1).pop().unwrap();
        assert_eq!(last[0].state, StreamState::Lost);
        assert_eq!(last[1].state, StreamState::Running);
        assert_eq!(last[1].dropped_frames, 480);
    }

    #[test]
    fn the_thread_answers_and_closes_mics_when_dropped() {
        let (fake, mics, _) = two();
        let mut engine = Engine::spawn(Box::new(fake.clone()));
        engine.send(EngineCmd::Monitor(mics));
        wait_until(|| {
            let events = engine.try_events();
            events.iter().any(|e| matches!(e, EngineEvent::Live(_)))
        });
        assert!(engine.failure().is_none() && fake.is_open(0));
        drop(engine);
        assert!(!fake.is_open(0) && !fake.is_open(1));
    }

    fn wait_until(mut done: impl FnMut() -> bool) {
        for _ in 0..500 {
            if done() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("nothing happened within 5 s");
    }

    #[test]
    fn a_panic_on_the_thread_is_reported() {
        struct Broken;
        impl AudioBackend for Broken {
            fn list(&self) -> crate::error::Result<crate::devices::DeviceList> {
                panic!("broken driver");
            }
            fn open(&self, _: &MicInfo) -> crate::error::Result<crate::capture::MicCapture> {
                unreachable!()
            }
        }
        let mut engine = Engine::spawn(Box::new(Broken));
        assert_eq!(engine.failure(), None);
        engine.send(EngineCmd::Refresh);
        let mut failure = None;
        wait_until(|| {
            failure = engine.failure();
            failure.is_some()
        });
        assert_eq!(failure.as_deref(), Some("broken driver"));
    }

    #[test]
    fn hum_and_tone_stay_separate_per_mic() {
        // One shared meter or spectrum would blend them.
        let (fake, mics, mut core) = core(
            FakeBackend::new(vec![
                (
                    mic("a", "A", Transport::Usb),
                    sine(125.0, -20.0, 48_000, 2.0),
                ),
                (
                    mic("b", "B", Transport::Usb),
                    sine(8000.0, -30.0, 48_000, 2.0),
                ),
            ]),
            authorized,
        );
        core.handle(EngineCmd::Monitor(mics));
        let last = live(&fake, &mut core, 1.0).pop().unwrap();
        let loudest = |r: &LiveReading| {
            let levels = r.spectrum.levels_db.iter();
            let top = levels
                .zip(&r.spectrum.centers_hz)
                .max_by(|a, b| a.0.total_cmp(b.0));
            *top.unwrap().1
        };
        assert_eq!((loudest(&last[0]), loudest(&last[1])), (125.0, 8000.0));
    }
}
