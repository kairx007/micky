//! Owns the audio on its own thread, so that a slow terminal cannot cost any audio.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::analysis::levels::LevelMeter;
use crate::capture::multi::MultiRecorder;
use crate::devices::AudioBackend;
use crate::dsp::spectrum::LiveSpectrum;
use crate::error::{MickyError, Result};
use crate::guided::{Advance, GuidedTest, TestPlan, TestProgress, build_session};
use crate::take::{TakeFile, TakeRequest, TakeTrack};
use crate::types::{
    LevelReading, MicInfo, PermissionStatus, Preset, SessionRecord, Spectrum, StreamState,
    ZeroCause,
};
use crate::{history, paths, permission};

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
    /// Open these mics, instead of any that are open, and record them to files.
    StartTake(TakeRequest),
    /// Finish the files and close the mics.
    StopTake,
    /// Open these mics, instead of any that are open, and run the guided test.
    StartTest {
        mics: Vec<MicInfo>,
        preset: Preset,
    },
    /// End the test and delete what there is of it. Answered with `Stopped`.
    CancelTest,
    /// Close all mics. A running take is finished first, a running test is cancelled.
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
    TakeStarted,
    TakeFinished(Vec<TakeFile>),
    /// Takes the place of `Live` during a test.
    Test(TestProgress),
    TestFinished(Box<SessionRecord>),
    /// The mics are closed and nothing was saved.
    TestFailed(String),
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
    /// Where sessions are saved; micky's usual place if `None`.
    data_dir: Option<PathBuf>,
    plan: TestPlan,
    analysis: Option<Analysis>,
}

/// A finished test being measured on a thread of its own.
struct Analysis {
    thread: JoinHandle<Result<SessionRecord>>,
    dir: PathBuf,
}

struct Monitor {
    recorder: MultiRecorder,
    mics: Vec<MicInfo>,
    tracks: Vec<Track>,
    /// The files of each mic while recording, otherwise empty.
    take: Vec<TakeTrack>,
    test: Option<GuidedTest>,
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
            data_dir: None,
            plan: TestPlan::default(),
            analysis: None,
        }
    }

    /// Saves sessions somewhere else, or follows another plan.
    pub fn with(self, data_dir: PathBuf, plan: TestPlan) -> Self {
        EngineCore {
            data_dir: Some(data_dir),
            plan,
            ..self
        }
    }

    pub fn handle(&mut self, cmd: EngineCmd) -> Vec<EngineEvent> {
        match cmd {
            EngineCmd::Refresh => self.refresh(),
            EngineCmd::Monitor(mics) => {
                let mut events = self.close();
                events.extend(self.open(&mics));
                events
            }
            EngineCmd::StartTake(request) => self.start_take(&request),
            EngineCmd::StopTake => self.close(),
            EngineCmd::StartTest { mics, preset } => self.start_test(&mics, preset),
            EngineCmd::CancelTest | EngineCmd::Stop | EngineCmd::Quit => {
                let mut events = self.close();
                events.push(EngineEvent::Stopped);
                events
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

    /// Closes all mics. A take is finished with everything they delivered, a test is deleted.
    fn close(&mut self) -> Vec<EngineEvent> {
        if let Some(analysis) = self.analysis.take() {
            // It has to end first, or it would go on writing files.
            let _ = analysis.thread.join();
            let _ = std::fs::remove_dir_all(analysis.dir);
        }
        let Some(mut monitor) = self.monitor.take() else {
            return vec![];
        };
        if monitor.take.is_empty() {
            return vec![];
        }
        let mut events = monitor.poll();
        let states = monitor.recorder.states();
        let mut files = Vec::new();
        for (i, mut track) in monitor.take.into_iter().enumerate() {
            events.extend(track.close().into_iter().map(EngineEvent::Error));
            files.push(track.into_file(monitor.recorder.dropped_frames(i), states[i]));
        }
        events.push(EngineEvent::TakeFinished(files));
        events
    }

    fn start_take(&mut self, request: &TakeRequest) -> Vec<EngineEvent> {
        let mut events = self.close();
        let mics: Vec<MicInfo> = request.mics.iter().map(|(mic, _)| mic.clone()).collect();
        events.extend(self.open(&mics));
        let Some(monitor) = &mut self.monitor else {
            return events;
        };
        match TakeTrack::create(request, &monitor.mics) {
            Ok((tracks, problems)) => {
                monitor.take = tracks;
                events.extend(problems.into_iter().map(EngineEvent::Error));
                events.push(EngineEvent::TakeStarted);
            }
            Err(e) => {
                self.monitor = None;
                let dir = request.dir.display();
                let message = format!("cannot record to {dir}: {e}");
                events.extend([EngineEvent::Error(message), EngineEvent::Stopped]);
            }
        }
        events
    }

    fn start_test(&mut self, mics: &[MicInfo], preset: Preset) -> Vec<EngineEvent> {
        let mut events = self.close();
        for event in self.open(mics) {
            match event {
                EngineEvent::Error(message) => events.push(EngineEvent::TestFailed(message)),
                EngineEvent::Stopped => {}
                other => events.push(other),
            }
        }
        if let Some(monitor) = &mut self.monitor {
            monitor.recorder.keep_audio(true);
            monitor.test = Some(GuidedTest::new(self.plan.clone(), preset));
        }
        events
    }

    /// Closes the mics and leaves the measuring to another thread.
    fn finish_test(&mut self, monitor: Monitor, test: GuidedTest) -> Vec<EngineEvent> {
        let recordings = monitor.recorder.stop();
        let root = self.data_dir.clone().map_or_else(paths::data_dir, Ok);
        let started = root.and_then(|root| {
            let dir = history::new_session(&root)?;
            Ok((root, dir))
        });
        let (root, dir) = match started {
            Ok(places) => places,
            Err(e) => {
                return vec![EngineEvent::TestFailed(format!(
                    "cannot save the test: {e}"
                ))];
            }
        };
        let (cuts, preset, permission) = (test.cuts(), test.preset, (self.permission)());
        let session_dir = dir.clone();
        let thread = std::thread::spawn(move || {
            let session = build_session(recordings, &cuts, preset, permission, &session_dir)?;
            history::save(&root, &session)?;
            Ok(session)
        });
        self.analysis = Some(Analysis { thread, dir });
        vec![EngineEvent::Test(test.progress(vec![]))]
    }

    fn poll_analysis(&mut self) -> Vec<EngineEvent> {
        let Some(analysis) = self.analysis.take_if(|a| a.thread.is_finished()) else {
            return vec![];
        };
        let result = analysis
            .thread
            .join()
            .unwrap_or_else(|_| Err(MickyError::Other("measuring the recordings failed".into())));
        vec![match result {
            Ok(session) => EngineEvent::TestFinished(Box::new(session)),
            Err(e) => {
                let _ = std::fs::remove_dir_all(analysis.dir);
                EngineEvent::TestFailed(e.to_string())
            }
        }]
    }

    /// Everything must be closed already: a mic must not be opened twice.
    fn open(&mut self, mics: &[MicInfo]) -> Vec<EngineEvent> {
        match MultiRecorder::start(self.backend.as_ref(), mics) {
            Ok((mut recorder, failed)) => {
                recorder.keep_audio(false);
                let mics = recorder.mics();
                self.monitor = Some(Monitor {
                    tracks: mics.iter().map(|m| Track::new(m.sample_rate)).collect(),
                    mics,
                    recorder,
                    take: vec![],
                    test: None,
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
            return self.poll_analysis();
        };
        let mut events = monitor.poll();
        let test = monitor.test.as_mut();
        match test.map(|test| test.advance(&monitor.recorder)) {
            None | Some(Advance::Running) => {}
            Some(Advance::Failed(why)) => {
                self.monitor = None;
                events.push(EngineEvent::TestFailed(why.into()));
                return events;
            }
            Some(Advance::Done) => {
                if let Some(mut monitor) = self.monitor.take()
                    && let Some(test) = monitor.test.take()
                {
                    events.extend(self.finish_test(monitor, test));
                }
                return events;
            }
        }
        monitor.steps += 1;
        if monitor.steps == LIVE_EVERY {
            monitor.steps = 0;
            let live = monitor.readings(self.permission);
            events.push(match &monitor.test {
                Some(test) => EngineEvent::Test(test.progress(live)),
                None => EngineEvent::Live(live),
            });
        }
        events
    }
}

impl Monitor {
    /// Reads all mics into the meters and the files.
    fn poll(&mut self) -> Vec<EngineEvent> {
        // Asked before reading: whatever a lost mic delivered is then sure to be read below.
        let states = self.recorder.states();
        let (tracks, take) = (&mut self.tracks, &mut self.take);
        let mut problems = Vec::new();
        self.recorder.poll(&mut |i, new| {
            tracks[i].push(new);
            if let Some(files) = take.get_mut(i) {
                problems.extend(files.push(new));
            }
        });
        for (files, state) in take.iter_mut().zip(states) {
            if state != StreamState::Running && files.is_open() {
                problems.extend(files.close());
            }
        }
        problems.into_iter().map(EngineEvent::Error).collect()
    }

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
            Ok(EngineCmd::Quit) | Err(RecvTimeoutError::Disconnected) => {
                // Nobody listens any more, but a take must still be finished.
                core.handle(EngineCmd::Quit);
                return;
            }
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
    use crate::testing::TempDir;
    use crate::types::{MicTuning, Preset, Transport};
    use crate::wav::read_wav;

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

    /// `two()` in a take, with a directory for it.
    fn take(preset: Option<Preset>) -> (FakeBackend, EngineCore, TempDir, TakeRequest) {
        let (fake, mics, mut core) = two();
        let dir = TempDir::new();
        let request = TakeRequest {
            mics: mics
                .into_iter()
                .map(|m| (m, MicTuning::default()))
                .collect(),
            preset,
            dir: dir.path().join("new/take"),
        };
        let events = core.handle(EngineCmd::StartTake(request.clone()));
        assert_eq!(events, [EngineEvent::TakeStarted]);
        (fake, core, dir, request)
    }

    fn stop_take(core: &mut EngineCore) -> Vec<TakeFile> {
        match &mut core.handle(EngineCmd::StopTake)[..] {
            [EngineEvent::TakeFinished(files)] => std::mem::take(files),
            other => panic!("{other:?}"),
        }
    }

    /// What `two()` plays.
    fn played() -> [Vec<f32>; 2] {
        [
            sine(1000.0, -20.0, 48_000, 5.0),
            white_noise(-40.0, 48_000, 5.0, 1),
        ]
    }

    #[test]
    fn originals_are_exact_with_and_without_optimising() {
        for preset in [None, Some(Preset::ClearVoice)] {
            let (fake, mut core, _dir, request) = take(preset);
            // `Live` goes on during a take.
            assert_eq!(live(&fake, &mut core, 2.0).len(), 50);
            fake.pump(1_234); // left for the final drain
            let files = stop_take(&mut core);
            assert!(!fake.is_open(0) && !fake.is_open(1));
            assert_eq!(core.step(), []);
            for (i, name) in ["mic-a", "mic-b"].iter().enumerate() {
                let file = &files[i];
                assert_eq!(file.mic, request.mics[i].0);
                assert_eq!(file.original, request.dir.join(format!("{name}.wav")));
                assert_eq!((file.dropped_frames, file.state), (0, StreamState::Running));
                assert_eq!(file.secs, 97_234.0 / 48_000.0);
                let (samples, rate) = read_wav(&file.original).unwrap();
                assert_eq!(rate, 48_000);
                assert!(samples == played()[i][..97_234]);

                let want = preset.map(|_| request.dir.join(format!("{name}.optimised.wav")));
                assert_eq!(file.optimised, want);
                if let Some(path) = want {
                    let (optimised, rate) = read_wav(&path).unwrap();
                    assert_eq!((optimised.len(), rate), (97_234, 48_000));
                    assert!(optimised != samples);
                }
            }
            assert_eq!(
                std::fs::read_dir(&request.dir).unwrap().count(),
                if preset.is_some() { 4 } else { 2 }
            );
        }
    }

    #[test]
    fn a_mic_lost_during_a_take_keeps_what_it_had() {
        let (fake, mut core, _dir, request) = take(Some(Preset::Natural));
        live(&fake, &mut core, 1.0);
        fake.pump(500);
        fake.set_state(0, StreamState::Lost);
        live(&fake, &mut core, 0.04);
        // Its files are complete already, while the other mic goes on.
        let early = read_wav(&request.dir.join("mic-a.optimised.wav"))
            .unwrap()
            .0;
        assert_eq!(early.len(), 48_500);
        live(&fake, &mut core, 1.0);
        let files = stop_take(&mut core);
        assert_eq!(files[0].state, StreamState::Lost);
        assert_eq!(files[0].secs, 48_500.0 / 48_000.0);
        assert!(read_wav(&files[0].original).unwrap().0 == played()[0][..48_500]);
        assert_eq!(files[1].state, StreamState::Running);
        assert!(read_wav(&files[1].original).unwrap().0 == played()[1][..48_500 + 49_920]);
    }

    #[test]
    fn a_failing_optimiser_never_costs_the_original() {
        // At the start: a directory is in the way of one file.
        let (fake, mics, mut core) = two();
        let dir = TempDir::new();
        std::fs::create_dir(dir.path().join("mic-a.optimised.wav")).unwrap();
        let request = TakeRequest {
            mics: mics
                .into_iter()
                .map(|m| (m, MicTuning::default()))
                .collect(),
            preset: Some(Preset::Natural),
            dir: dir.path().into(),
        };
        match &core.handle(EngineCmd::StartTake(request))[..] {
            [EngineEvent::Error(message), EngineEvent::TakeStarted] => {
                assert!(message.starts_with("Mic A: no optimised file"), "{message}");
            }
            other => panic!("{other:?}"),
        }
        live(&fake, &mut core, 0.5);
        let files = stop_take(&mut core);
        assert!(files[0].optimised.is_none() && files[1].optimised.is_some());
        assert!(read_wav(&files[0].original).unwrap().0 == played()[0][..24_000]);

        // Midway.
        let (fake, mut core, _dir, request) = take(Some(Preset::Natural));
        let a = request.dir.join("mic-a.wav");
        core.monitor.as_mut().unwrap().take[0].break_optimised(&a);
        let mut errors = Vec::new();
        for _ in 0..100 {
            fake.pump(960);
            errors.extend(
                core.step()
                    .into_iter()
                    .filter(|e| !matches!(e, EngineEvent::Live(_))),
            );
        }
        assert!(
            matches!(&errors[..], [EngineEvent::Error(m)] if m.starts_with("Mic A: no")),
            "{errors:?}"
        );
        let files = stop_take(&mut core);
        assert!(files[0].optimised.is_none() && files[1].optimised.is_some());
        assert!(!request.dir.join("mic-a.optimised.wav").exists());
        assert!(read_wav(&files[0].original).unwrap().0 == played()[0][..96_000]);
    }

    #[test]
    fn a_failing_original_stops_only_its_mic() {
        let (fake, mut core, _dir, request) = take(None);
        let a = request.dir.join("mic-a.wav");
        core.monitor.as_mut().unwrap().take[0].break_original(&a);
        let mut errors = Vec::new();
        for _ in 0..100 {
            fake.pump(960);
            errors.extend(
                core.step()
                    .into_iter()
                    .filter(|e| !matches!(e, EngineEvent::Live(_))),
            );
        }
        let stopped = |e: &EngineEvent| matches!(e, EngineEvent::Error(m) if m.starts_with("Mic A: recording stopped"));
        assert!(
            !errors.is_empty() && errors.iter().all(stopped),
            "{errors:?}"
        );
        let files = stop_take(&mut core);
        assert!(files[0].secs < 1.1 && files[1].secs == 2.0);
    }

    #[test]
    fn an_unwritable_directory_is_an_error_and_closes_the_mics() {
        let (fake, mics, mut core) = two();
        let dir = TempDir::new();
        let file = dir.path().join("file");
        std::fs::write(&file, "x").unwrap();
        let request = TakeRequest {
            mics: vec![(mics[0].clone(), MicTuning::default())],
            preset: None,
            dir: file.join("take"),
        };
        match &core.handle(EngineCmd::StartTake(request))[..] {
            [EngineEvent::Error(message), EngineEvent::Stopped] => {
                assert!(message.starts_with("cannot record to "), "{message}");
            }
            other => panic!("{other:?}"),
        }
        assert!(!fake.is_open(0));
        assert_eq!(core.handle(EngineCmd::StopTake), []);
    }

    #[test]
    fn two_mics_of_one_name_get_their_own_files_and_tuning() {
        let audio = sine(1000.0, -30.0, 48_000, 2.0);
        let twin = |id| (mic(id, "USB Mic", Transport::Usb), audio.clone());
        let (fake, mics, mut core) = core(FakeBackend::new(vec![twin("a"), twin("b")]), authorized);
        let dir = TempDir::new();
        let tuned = |gain_db| MicTuning {
            gain_db,
            ..MicTuning::default()
        };
        let request = TakeRequest {
            mics: mics.into_iter().zip([tuned(0.0), tuned(-10.0)]).collect(),
            preset: Some(Preset::Natural),
            dir: dir.path().into(),
        };
        core.handle(EngineCmd::StartTake(request));
        live(&fake, &mut core, 0.2);
        let files = stop_take(&mut core);
        assert_eq!(files[0].original, dir.path().join("usb-mic.wav"));
        assert_eq!(files[1].original, dir.path().join("usb-mic-2.wav"));
        let level = |file: &TakeFile| {
            let (x, _) = read_wav(file.optimised.as_ref().unwrap()).unwrap();
            crate::dsp::rms_db(&x[..4_000])
        };
        assert!(level(&files[0]) > level(&files[1]) + 5.0);
    }

    #[test]
    fn whatever_ends_a_take_finishes_its_files() {
        let (fake, mics, mut core) = two();
        for end in [EngineCmd::Stop, EngineCmd::Monitor(mics.clone())] {
            let dir = TempDir::new();
            core.handle(EngineCmd::StartTake(TakeRequest {
                mics: vec![(mics[0].clone(), MicTuning::default())],
                preset: Some(Preset::Natural),
                dir: dir.path().into(),
            }));
            live(&fake, &mut core, 0.1);
            let events = core.handle(end);
            assert!(matches!(&events[0], EngineEvent::TakeFinished(f) if f[0].secs == 0.1));
            let optimised = read_wav(&dir.path().join("mic-a.optimised.wav")).unwrap().0;
            assert_eq!(optimised.len(), 4_800);
        }

        // Even dropping the engine.
        let dir = TempDir::new();
        let engine = Engine::spawn(Box::new(fake.clone()));
        engine.send(EngineCmd::StartTake(TakeRequest {
            mics: vec![(mics[0].clone(), MicTuning::default())],
            preset: Some(Preset::Natural),
            dir: dir.path().into(),
        }));
        wait_until(|| engine.try_events().contains(&EngineEvent::TakeStarted));
        fake.pump(4_800);
        drop(engine);
        for name in ["mic-a.wav", "mic-a.optimised.wav"] {
            assert_eq!(
                read_wav(&dir.path().join(name)).unwrap().0.len(),
                4_800,
                "{name}"
            );
        }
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

    use crate::analysis::analyse_mic;
    use crate::guided::TestStep;
    use crate::guided::tests::{heard, short_plan};
    use crate::synth::mix;
    use crate::types::MicId;

    /// Starts a test on mics that hear the given audio.
    fn test(
        audio: Vec<(&str, Vec<f32>)>,
        permission: fn() -> PermissionStatus,
    ) -> (FakeBackend, EngineCore, TempDir) {
        let mics = audio.into_iter();
        let mics = mics.map(|(name, audio)| (mic(name, name, Transport::Usb), audio));
        let (fake, mics, engine) = core(FakeBackend::new(mics.collect()), permission);
        let dir = TempDir::new();
        let mut engine = engine.with(dir.path().into(), short_plan());
        let preset = Preset::Natural;
        assert_eq!(engine.handle(EngineCmd::StartTest { mics, preset }), []);
        (fake, engine, dir)
    }

    /// Runs until an event other than progress, or until `until` begins.
    fn run_test(
        fake: &FakeBackend,
        core: &mut EngineCore,
        until: Option<TestStep>,
    ) -> Option<EngineEvent> {
        for _ in 0..3_000 {
            fake.pump(960);
            for event in core.step() {
                match event {
                    EngineEvent::Test(p) if Some(p.step) == until => return None,
                    EngineEvent::Test(p) if p.step == TestStep::Analysing => {
                        assert!(!fake.is_open(0), "mics close before measuring");
                    }
                    EngineEvent::Test(_) => {}
                    other => return Some(other),
                }
            }
            if core.analysis.is_some() {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        panic!("the test never ended");
    }

    fn finished(event: Option<EngineEvent>) -> SessionRecord {
        match event {
            Some(EngineEvent::TestFinished(session)) => *session,
            other => panic!("{other:?}"),
        }
    }

    fn sessions(dir: &TempDir) -> usize {
        std::fs::read_dir(dir.path().join("sessions")).map_or(0, Iterator::count)
    }

    #[test]
    fn a_guided_test_picks_the_clean_mic_and_saves() {
        let (fake, mut core, dir) = test(
            vec![
                ("Noisy", heard(-25.0, -42.0, 48_000, 1)),
                ("Clean", heard(-25.0, -65.0, 48_000, 2)),
            ],
            authorized,
        );
        let session = finished(run_test(&fake, &mut core, None));
        assert_eq!(session.suggestion.pick, Some(MicId("Clean".into())));
        for (mic, noise_db, seed) in [(0, -42.0, 1), (1, -65.0, 2)] {
            // Exactly what the plan says, because the fakes deliver on the sample.
            let x = heard(-25.0, noise_db, 48_000, seed);
            let want = analyse_mic(&x[24_000..144_000], &x[168_000..312_000], 48_000, 0);
            assert_eq!(session.mics[mic].metrics, want);
        }
        let saved = dir
            .path()
            .join("sessions")
            .join(&session.id)
            .join("session.json");
        let saved: SessionRecord = serde_json::from_slice(&std::fs::read(saved).unwrap()).unwrap();
        assert_eq!(saved, session);
        assert_eq!(core.step(), []);
    }

    #[test]
    fn a_test_can_be_cancelled_at_every_step() {
        use TestStep::*;
        for step in [Countdown, Silence, GetReady, Speech, Analysing] {
            let audio = vec![("A", heard(-25.0, -60.0, 48_000, 1))];
            let (fake, mut core, dir) = test(audio, authorized);
            assert_eq!(run_test(&fake, &mut core, Some(step)), None);
            assert_eq!(core.handle(EngineCmd::CancelTest), [EngineEvent::Stopped]);
            assert!(!fake.is_open(0));
            assert_eq!((core.step(), sessions(&dir)), (vec![], 0), "{step:?}");
        }
    }

    #[test]
    fn a_mic_lost_while_speaking_has_no_score_and_the_test_goes_on() {
        // The lost one is the better one and the first, which sets the pace.
        let (fake, mut core, _dir) = test(
            vec![
                ("Lost", heard(-25.0, -70.0, 48_000, 1)),
                ("Kept", heard(-25.0, -50.0, 48_000, 2)),
            ],
            authorized,
        );
        run_test(&fake, &mut core, Some(TestStep::Speech));
        (0..100).for_each(|_| {
            fake.pump(960);
            core.step();
        });
        fake.set_state(0, StreamState::Lost);
        let session = finished(run_test(&fake, &mut core, None));
        let [lost, kept] = &session.mics[..] else {
            panic!()
        };
        assert_eq!((lost.state, &lost.score), (StreamState::Lost, &None));
        assert!(lost.metrics.speech_db.is_some());
        assert!(kept.score.is_some());
        assert_eq!(session.suggestion.pick, Some(kept.mic.id.clone()));
    }

    #[test]
    fn losing_every_mic_ends_the_test() {
        let (fake, mut core, dir) = test(vec![("A", vec![])], authorized);
        run_test(&fake, &mut core, Some(TestStep::Silence));
        fake.set_state(0, StreamState::Lost);
        let end = run_test(&fake, &mut core, None);
        assert!(matches!(end, Some(EngineEvent::TestFailed(_))), "{end:?}");
        assert!(!fake.is_open(0) && sessions(&dir) == 0);
    }

    #[test]
    fn silent_mics_are_explained_or_end_the_test() {
        let voice = || heard(-25.0, -60.0, 48_000, 1);
        let unknown = || PermissionStatus::Unknown;
        let (fake, mut core, _dir) = test(vec![("Zero", vec![]), ("Fine", voice())], unknown);
        let session = finished(run_test(&fake, &mut core, None));
        assert_eq!(session.mics[0].zero_cause, Some(ZeroCause::MutedOrHardware));
        assert_eq!(
            (&session.mics[0].score, session.mics[1].zero_cause),
            (&None, None)
        );

        let (fake, mut core, dir) = test(vec![("A", vec![]), ("B", vec![])], || {
            PermissionStatus::Denied
        });
        let end = run_test(&fake, &mut core, None);
        assert_eq!(
            end,
            Some(EngineEvent::TestFailed(permission::DENIED_MESSAGE.into()))
        );
        assert_eq!(sessions(&dir), 0);
    }

    #[test]
    fn a_test_without_speech_is_saved_without_a_pick() {
        let room = mix(&[&white_noise(-60.0, 48_000, 7.0, 1)]);
        let (fake, mut core, dir) = test(vec![("A", room)], authorized);
        let session = finished(run_test(&fake, &mut core, None));
        assert_eq!(
            (session.suggestion.pick, &session.mics[0].score),
            (None, &None)
        );
        assert_eq!(sessions(&dir), 1);
    }

    #[test]
    fn a_test_that_cannot_start_or_save_says_why() {
        let (fake, mics, core) = two();
        let dir = TempDir::new();
        let file = dir.path().join("file");
        std::fs::write(&file, "x").unwrap();
        let mut core = core.with(file, short_plan());
        fake.fail_open(0, Some(cpal::ErrorKind::DeviceBusy));
        fake.fail_open(1, Some(cpal::ErrorKind::DeviceBusy));
        let start = || EngineCmd::StartTest {
            mics: mics.clone(),
            preset: Preset::Natural,
        };
        let events = core.handle(start());
        assert!(
            matches!(&events[..], [EngineEvent::TestFailed(_)]),
            "{events:?}"
        );

        fake.fail_open(1, None);
        let events = core.handle(start());
        assert!(
            matches!(&events[..], [EngineEvent::MicFailed { .. }]),
            "{events:?}"
        );
        match run_test(&fake, &mut core, None) {
            Some(EngineEvent::TestFailed(m)) => {
                assert!(m.starts_with("cannot save the test"), "{m}")
            }
            other => panic!("{other:?}"),
        }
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
