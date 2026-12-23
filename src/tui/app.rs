//! What the app is showing, and how keys and engine events change it. No input or output here.

use std::hash::{BuildHasher, Hasher, RandomState};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::engine::{EngineCmd, EngineEvent, LIVE_PER_SEC, LiveReading, MicEvent};
use crate::guided::TestProgress;
use crate::history::Listing;
use crate::tui::screens::compare::ranked_positions;
use crate::tui::screens::devices::{DevicesState, MAX_SELECTED};
use crate::tui::screens::history::HistoryState;
use crate::tui::screens::listen::{ListenState, ListenStatus, Playable};
use crate::tui::sound::PlayerCmd;
use crate::types::{MicInfo, PermissionStatus, Preset, SessionRecord};

/// A mic below this level for this many `Live` events, which is 5 s, gets a hint.
const QUIET_DB: f32 = -50.0;
const QUIET_EVENTS: u32 = 5 * LIVE_PER_SEC;
const SKIP_SECS: f64 = 2.0;

/// Different every time, which is all a blind test needs.
fn random() -> u64 {
    RandomState::new().build_hasher().finish()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    Devices,
    Live,
    Test,
    Compare,
    Listen,
    History,
}

impl Screen {
    /// In the order of their number keys.
    pub const ALL: [Screen; 6] = [
        Screen::Devices,
        Screen::Live,
        Screen::Test,
        Screen::Compare,
        Screen::Listen,
        Screen::History,
    ];

    /// Whether mics that come and go are shown on it.
    pub fn watches(self) -> bool {
        matches!(self, Screen::Devices | Screen::Live)
    }

    pub fn name(self) -> &'static str {
        match self {
            Screen::Devices => "Devices",
            Screen::Live => "Live",
            Screen::Test => "Test",
            Screen::Compare => "Compare",
            Screen::Listen => "Listen",
            Screen::History => "History",
        }
    }
}

/// Every key: the screen it works on (all if `None`), its label and what it does. The footer and
/// the help are both made from this table, so they cannot disagree.
pub const KEYS: &[(Option<Screen>, &str, &str)] = &[
    (None, "?", "Help"),
    (None, "q", "Quit"),
    (None, "1-6", "Switch screen"),
    (None, "Esc", "Close help or go back to Devices"),
    (None, "Ctrl-C", "Quit"),
    (Some(Screen::Devices), "↑↓ kj", "Move"),
    (Some(Screen::Devices), "Space", "Select"),
    (Some(Screen::Devices), "Enter", "Live"),
    (Some(Screen::Devices), "v", "Virtual mics"),
    (Some(Screen::Devices), "r", "Refresh"),
    (Some(Screen::Test), "Enter", "Start"),
    (Some(Screen::Test), "Esc", "Cancel"),
    (Some(Screen::Test), "p", "Preset"),
    (Some(Screen::Compare), "← →", "Choose mic"),
    (Some(Screen::Compare), "Enter", "Listen"),
    (Some(Screen::Compare), "t", "Test again"),
    (Some(Screen::Listen), "↑↓", "Switch mic"),
    (Some(Screen::Listen), "o", "Original/optimised"),
    (Some(Screen::Listen), "Space", "Play/pause"),
    (Some(Screen::Listen), "← →", "Skip 2 s"),
    (Some(Screen::Listen), "b", "Blind test"),
    (Some(Screen::History), "↑↓ kj", "Move"),
    (Some(Screen::History), "Enter", "Compare"),
    (Some(Screen::History), "d y", "Delete"),
];

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    None,
    Quit,
    Send(EngineCmd),
    /// Get the recordings of this session ready to play. Answered by `App::on_loaded`.
    Load(Box<SessionRecord>),
    CloseSound,
    Player(PlayerCmd),
    /// Answered by `App::on_history`.
    ListSessions,
    /// Answered by `App::on_session`.
    OpenSession(String),
    /// Answered by `App::on_history`.
    DeleteSession(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum TestState {
    Ready,
    /// The mics are being opened.
    Starting,
    Running(TestProgress),
}

pub struct App {
    pub screen: Screen,
    pub show_help: bool,
    pub permission: PermissionStatus,
    pub devices: DevicesState,
    pub live: Vec<LiveReading>,
    /// For each open mic, how many `Live` events in a row it has been quiet.
    quiet: Vec<u32>,
    pub test: TestState,
    pub preset: Preset,
    /// The test shown on Compare: the last one, or one from History.
    pub session: Option<SessionRecord>,
    /// Position of the chosen mic in the order on screen.
    pub compare_cursor: usize,
    pub listen: ListenState,
    pub history: HistoryState,
    /// Shown above the footer until the next key.
    pub message: Option<String>,
    /// `Stop` and `CancelTest` commands not yet answered. While there are any, what else arrives
    /// from an open mic is left over from before.
    pending_stops: u32,
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl App {
    pub fn new() -> Self {
        App {
            screen: Screen::Devices,
            show_help: false,
            permission: PermissionStatus::Unknown,
            devices: DevicesState::default(),
            live: Vec::new(),
            quiet: Vec::new(),
            test: TestState::Ready,
            preset: Preset::default(),
            session: None,
            compare_cursor: 0,
            listen: ListenState::default(),
            history: HistoryState::default(),
            message: None,
            pending_stops: 0,
        }
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Vec<Action> {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return match key.code {
                KeyCode::Char('c') => vec![Action::Quit],
                _ => vec![],
            };
        }
        if key.modifiers.contains(KeyModifiers::ALT) {
            return vec![];
        }
        self.message = None;
        // Only the very next key can confirm.
        let is_confirming = std::mem::take(&mut self.history.is_confirming);
        match key.code {
            KeyCode::Char('q') => return vec![Action::Quit],
            KeyCode::Char('?') => self.show_help = !self.show_help,
            KeyCode::Esc if self.show_help => self.show_help = false,
            // Whatever the help covers must not change unseen.
            _ if self.show_help => {}
            KeyCode::Esc if self.is_testing() => {
                self.test = TestState::Ready;
                self.pending_stops += 1;
                return vec![Action::Send(EngineCmd::CancelTest)];
            }
            KeyCode::Char('1'..='6') if self.is_testing() => {
                self.message = Some("Press Esc to cancel the test first".into());
            }
            KeyCode::Esc if is_confirming => {}
            KeyCode::Esc => return self.go_to(Screen::Devices),
            KeyCode::Char(c @ '1'..='6') => {
                return self.go_to(Screen::ALL[c as usize - '1' as usize]);
            }
            code => {
                return match self.screen {
                    Screen::Devices => self.on_devices_key(code),
                    Screen::Test => self.on_test_key(code),
                    Screen::Compare => self.on_compare_key(code),
                    Screen::Listen => self.on_listen_key(code),
                    Screen::History => self.on_history_key(code, is_confirming),
                    Screen::Live => vec![],
                };
            }
        }
        vec![]
    }

    fn on_devices_key(&mut self, code: KeyCode) -> Vec<Action> {
        match code {
            KeyCode::Up | KeyCode::Char('k') => self.devices.move_cursor(false),
            KeyCode::Down | KeyCode::Char('j') => self.devices.move_cursor(true),
            KeyCode::Char(' ') => {
                if !self.devices.toggle_selected() {
                    self.message = Some(format!("At most {MAX_SELECTED} mics can be selected"));
                }
            }
            KeyCode::Enter => return self.go_to(Screen::Live),
            KeyCode::Char('v') => self.devices.toggle_virtual(),
            KeyCode::Char('r') => return vec![Action::Send(EngineCmd::Refresh)],
            _ => {}
        }
        vec![]
    }

    fn is_testing(&self) -> bool {
        self.test != TestState::Ready
    }

    fn on_test_key(&mut self, code: KeyCode) -> Vec<Action> {
        if self.is_testing() {
            return vec![];
        }
        match code {
            KeyCode::Char('p') => self.preset = self.preset.next(),
            KeyCode::Enter => return self.start_test(self.devices.chosen()),
            _ => {}
        }
        vec![]
    }

    fn on_compare_key(&mut self, code: KeyCode) -> Vec<Action> {
        let Some(session) = &self.session else {
            return vec![];
        };
        match code {
            KeyCode::Left => self.compare_cursor = self.compare_cursor.saturating_sub(1),
            KeyCode::Right => {
                let last = session.mics.len().saturating_sub(1);
                self.compare_cursor = (self.compare_cursor + 1).min(last);
            }
            KeyCode::Enter => return self.go_to(Screen::Listen),
            KeyCode::Char('t') => {
                let mics = self
                    .devices
                    .connected(session.mics.iter().map(|m| &m.mic.id));
                if mics.is_empty() {
                    self.message = Some("None of these mics is connected now".into());
                    return vec![];
                }
                self.preset = session.preset;
                self.screen = Screen::Test;
                return self.start_test(mics);
            }
            _ => {}
        }
        vec![]
    }

    fn on_listen_key(&mut self, code: KeyCode) -> Vec<Action> {
        let listen = &mut self.listen;
        if listen.status != ListenStatus::Ready {
            return vec![];
        }
        let before = listen.selected();
        match code {
            KeyCode::Up => listen.move_cursor(false),
            KeyCode::Down => listen.move_cursor(true),
            KeyCode::Char('o') => listen.wants_optimised = !listen.wants_optimised,
            KeyCode::Char('b') => listen.toggle_blind(random()),
            KeyCode::Char(' ') => {
                listen.is_playing = !listen.is_playing;
                return vec![Action::Player(PlayerCmd::Play(listen.is_playing))];
            }
            KeyCode::Left => return vec![Action::Player(PlayerCmd::Skip(-SKIP_SECS))],
            KeyCode::Right => return vec![Action::Player(PlayerCmd::Skip(SKIP_SECS))],
            _ => {}
        }
        match listen.selected() {
            Some((track, version)) if listen.selected() != before => {
                vec![Action::Player(PlayerCmd::Select(track, version))]
            }
            _ => vec![],
        }
    }

    fn on_history_key(&mut self, code: KeyCode, is_confirming: bool) -> Vec<Action> {
        let Some(chosen) = self.history.chosen().map(|s| s.id.clone()) else {
            return vec![];
        };
        if is_confirming {
            if code != KeyCode::Char('y') {
                return vec![];
            }
            // Its recordings are gone, so there is nothing left to listen to.
            self.session.take_if(|s| s.id == chosen);
            return vec![Action::DeleteSession(chosen)];
        }
        match code {
            KeyCode::Up | KeyCode::Char('k') => self.history.move_cursor(false),
            KeyCode::Down | KeyCode::Char('j') => self.history.move_cursor(true),
            KeyCode::Enter => return vec![Action::OpenSession(chosen)],
            KeyCode::Char('d') => self.history.is_confirming = true,
            _ => {}
        }
        vec![]
    }

    pub fn on_history(&mut self, result: Result<Listing, String>) {
        match result {
            Ok(listing) => self.history.set_listing(listing),
            Err(message) => {
                self.history.set_listing(Listing::default());
                self.add_message(&message);
            }
        }
    }

    pub fn on_session(&mut self, result: Result<SessionRecord, String>) {
        match result {
            Ok(session) => {
                self.session = Some(session);
                self.compare_cursor = 0;
                self.screen = Screen::Compare;
            }
            Err(message) => self.add_message(&message),
        }
    }

    /// Starts loading once all mics are closed.
    fn load_if_possible(&mut self) -> Vec<Action> {
        match &self.session {
            Some(session)
                if self.pending_stops == 0
                    && self.listen.status == ListenStatus::WaitingForMics =>
            {
                self.listen.status = ListenStatus::Loading;
                vec![Action::Load(Box::new(session.clone()))]
            }
            _ => vec![],
        }
    }

    /// The player is ready, and paused, or there is a reason why it is not.
    pub fn on_loaded(&mut self, result: Result<Playable, String>) -> Vec<Action> {
        let Some(session) = &self.session else {
            return vec![];
        };
        let playable = match result {
            Ok(playable) => playable,
            Err(message) => {
                self.listen.status = ListenStatus::Failed(message);
                return vec![];
            }
        };
        let ranked = ranked_positions(session);
        let chosen = ranked.get(self.compare_cursor);
        let track_of = |mic: &usize| playable.tracks.iter().position(|(m, _)| m == mic);
        let order: Vec<usize> = ranked.iter().filter_map(track_of).collect();
        let chosen = chosen.and_then(track_of);
        self.listen = ListenState {
            status: ListenStatus::Ready,
            cursor: order.iter().position(|t| Some(*t) == chosen).unwrap_or(0),
            order,
            playable,
            ..ListenState::default()
        };
        let selected = self.listen.selected();
        let select = |(track, version)| Action::Player(PlayerCmd::Select(track, version));
        selected.map(select).into_iter().collect()
    }

    fn start_test(&mut self, mics: Vec<MicInfo>) -> Vec<Action> {
        if mics.is_empty() {
            self.message = Some("There is no mic to test".into());
            return vec![];
        }
        self.test = TestState::Starting;
        let preset = self.preset;
        vec![Action::Send(EngineCmd::StartTest { mics, preset })]
    }

    fn go_to(&mut self, screen: Screen) -> Vec<Action> {
        let before = self.screen;
        let mut actions = self.change_screen(screen);
        // Looking for mics could disturb the audio of a Bluetooth headset, so not on Listen.
        match (before.watches(), self.screen.watches()) {
            (true, false) => actions.insert(0, Action::Send(EngineCmd::Watch(false))),
            (false, true) => actions.push(Action::Send(EngineCmd::Watch(true))),
            _ => {}
        }
        actions
    }

    fn change_screen(&mut self, screen: Screen) -> Vec<Action> {
        if screen == self.screen {
            return vec![];
        }
        if screen == Screen::Live {
            let mics = self.devices.chosen();
            if mics.is_empty() {
                self.message = Some("There is no mic to listen to".into());
                return vec![];
            }
            // Before the mics are opened, or they would hear it.
            let mut actions = self.leave();
            self.screen = screen;
            self.quiet.clear();
            actions.push(Action::Send(EngineCmd::Monitor(mics)));
            return actions;
        }
        let mut actions = self.leave();
        self.screen = screen;
        if screen == Screen::Listen && self.session.is_some() {
            self.listen.status = ListenStatus::WaitingForMics;
            actions.extend(self.load_if_possible());
        }
        if screen == Screen::History {
            actions.push(Action::ListSessions);
        }
        actions
    }

    /// Ends what only the current screen needs.
    fn leave(&mut self) -> Vec<Action> {
        match self.screen {
            Screen::Live => {
                self.live.clear();
                self.pending_stops += 1;
                vec![Action::Send(EngineCmd::Stop)]
            }
            Screen::Listen => {
                self.listen = ListenState::default();
                vec![Action::CloseSound]
            }
            _ => vec![],
        }
    }

    /// Whether an open mic has been very quiet for a while.
    pub fn is_quiet(&self, mic: usize) -> bool {
        self.quiet.get(mic).is_some_and(|n| *n >= QUIET_EVENTS)
    }

    pub fn on_event(&mut self, event: EngineEvent) -> Vec<Action> {
        match event {
            EngineEvent::Permission(status) => self.permission = status,
            EngineEvent::Devices(mics) => self.devices.set_mics(mics),
            EngineEvent::Live(readings) => {
                if self.screen == Screen::Live && self.pending_stops == 0 {
                    self.quiet.resize(readings.len(), 0);
                    for (count, reading) in self.quiet.iter_mut().zip(&readings) {
                        let is_quiet = reading.level.rms_db < QUIET_DB;
                        *count = if is_quiet { *count + 1 } else { 0 };
                    }
                    self.live = readings;
                }
            }
            // The newest is what counts, and several would only push each other out of the line.
            EngineEvent::MicChanged(change) => {
                self.message = Some(match change {
                    MicEvent::Appeared(mic) => format!("{} is connected", mic.name),
                    MicEvent::Vanished(mic) => format!("{} was disconnected", mic.name),
                });
            }
            EngineEvent::Reopened(mic) => {
                self.message = Some(format!("{} runs again at {} Hz", mic.name, mic.sample_rate));
            }
            EngineEvent::MicFailed { message, .. } | EngineEvent::Error(message) => {
                self.add_message(&message);
            }
            EngineEvent::Test(_) | EngineEvent::TestFinished(_) | EngineEvent::TestFailed(_)
                if !self.is_testing() || self.pending_stops > 0 => {}
            EngineEvent::Test(progress) => self.test = TestState::Running(progress),
            EngineEvent::TestFinished(session) => {
                self.test = TestState::Ready;
                self.session = Some(*session);
                self.compare_cursor = 0;
                self.screen = Screen::Compare;
            }
            EngineEvent::TestFailed(message) => {
                self.test = TestState::Ready;
                self.add_message(&message);
            }
            // No screen starts takes yet.
            EngineEvent::TakeStarted | EngineEvent::TakeFinished(_) => {}
            EngineEvent::Stopped if self.pending_stops > 0 => {
                self.pending_stops -= 1;
                return self.load_if_possible();
            }
            EngineEvent::Stopped if self.screen == Screen::Live => {
                // Not asked for, so no mic could be opened.
                self.live.clear();
                self.screen = Screen::Devices;
            }
            EngineEvent::Stopped => {}
        }
        vec![]
    }

    /// Several mics can fail at once, and every one of them should be seen.
    fn add_message(&mut self, new: &str) {
        match &mut self.message {
            Some(message) if message.contains(new) => {}
            Some(message) => *message = format!("{message} | {new}"),
            None => self.message = Some(new.into()),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::devices::tests::mic;
    use crate::guided::TestStep;
    use crate::playback::Version;
    use crate::tui::screens::compare::tests::{comparing, result, session};
    use crate::tui::screens::devices::tests::desk;
    use crate::tui::screens::history::tests::with_history;
    use crate::tui::screens::listen::tests::listening;
    use crate::types::Transport;

    pub(crate) fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    pub(crate) fn press(app: &mut App, c: char) -> Vec<Action> {
        app.on_key(key(KeyCode::Char(c)))
    }

    /// An app that has the usual mics.
    pub(crate) fn ready() -> App {
        let mut app = App::new();
        app.on_event(EngineEvent::Devices(desk()));
        app
    }

    fn stop() -> Vec<Action> {
        vec![Action::Send(EngineCmd::Stop)]
    }

    #[test]
    fn every_key_in_the_table_works() {
        for (screen, label, _) in KEYS {
            let mut app = ready();
            match screen {
                Some(Screen::Test) => {
                    check_test_key(label);
                    continue;
                }
                Some(Screen::Compare) => {
                    check_compare_key(label);
                    continue;
                }
                Some(Screen::Listen) => {
                    check_listen_key(label);
                    continue;
                }
                Some(Screen::History) => {
                    check_history_key(label);
                    continue;
                }
                _ => {}
            }
            match *label {
                "?" => {
                    press(&mut app, '?');
                    assert!(app.show_help);
                    press(&mut app, '?');
                    assert!(!app.show_help);
                }
                "q" => assert_eq!(press(&mut app, 'q'), [Action::Quit]),
                "Ctrl-C" => {
                    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
                    assert_eq!(app.on_key(ctrl_c), [Action::Quit]);
                    app.show_help = true;
                    assert_eq!(app.on_key(ctrl_c), [Action::Quit]);
                }
                "1-6" => {
                    press(&mut app, '2');
                    assert_eq!(app.screen, Screen::Live);
                    assert_eq!(press(&mut app, '1'), stop());
                    assert_eq!(app.screen, Screen::Devices);
                    press(&mut app, '3');
                    assert_eq!(app.screen, Screen::Test);
                    press(&mut app, '4');
                    assert_eq!(app.screen, Screen::Compare);
                    press(&mut app, '5');
                    assert_eq!(app.screen, Screen::Listen);
                    press(&mut app, '1');
                    let unwatch = Action::Send(EngineCmd::Watch(false));
                    assert_eq!(press(&mut app, '6'), [unwatch, Action::ListSessions]);
                    assert_eq!(app.screen, Screen::History);
                }
                "Esc" => {
                    press(&mut app, '2');
                    press(&mut app, '?');
                    assert_eq!(app.on_key(key(KeyCode::Esc)), []);
                    assert_eq!((app.show_help, app.screen), (false, Screen::Live));
                    assert_eq!(app.on_key(key(KeyCode::Esc)), stop());
                    assert_eq!(app.screen, Screen::Devices);
                }
                "↑↓ kj" => {
                    for (down, up) in [
                        (KeyCode::Down, KeyCode::Up),
                        (KeyCode::Char('j'), KeyCode::Char('k')),
                    ] {
                        app.on_key(key(down));
                        press(&mut app, ' ');
                        press(&mut app, ' ');
                        app.on_key(key(up));
                    }
                    app.on_key(key(KeyCode::Down));
                    press(&mut app, ' ');
                    assert_eq!(app.devices.chosen(), desk()[..2]);
                }
                "Space" => {
                    press(&mut app, ' ');
                    assert!(!app.devices.is_selected(&desk()[0].id));
                    press(&mut app, ' ');
                    assert!(app.devices.is_selected(&desk()[0].id));
                }
                "Enter" => {
                    let monitor = Action::Send(EngineCmd::Monitor(desk()[..1].to_vec()));
                    assert_eq!(app.on_key(key(KeyCode::Enter)), [monitor]);
                    assert_eq!(app.screen, Screen::Live);
                }
                "v" => {
                    press(&mut app, 'v');
                    assert_eq!(app.devices.rows(), desk());
                    press(&mut app, 'v');
                    assert_eq!(app.devices.rows(), desk()[..2]);
                }
                "r" => {
                    let refresh = Action::Send(EngineCmd::Refresh);
                    assert_eq!(press(&mut app, 'r'), [refresh]);
                }
                other => panic!("no test for {other}"),
            }
        }
    }

    /// An app in which a test was just started.
    fn testing() -> App {
        let mut app = ready();
        press(&mut app, '3');
        let mics = desk()[..1].to_vec();
        let preset = Preset::ClearVoice;
        let start = Action::Send(EngineCmd::StartTest { mics, preset });
        assert_eq!(app.on_key(key(KeyCode::Enter)), [start]);
        app
    }

    fn check_test_key(label: &str) {
        let mut app = testing();
        match label {
            "Enter" => assert_eq!(app.on_key(key(KeyCode::Enter)), [], "only once"),
            "Esc" => {
                let cancel = Action::Send(EngineCmd::CancelTest);
                assert_eq!(app.on_key(key(KeyCode::Esc)), [cancel]);
                assert_eq!((&app.test, app.screen), (&TestState::Ready, Screen::Test));
                let watch = Action::Send(EngineCmd::Watch(true));
                assert_eq!(app.on_key(key(KeyCode::Esc)), [watch]);
                assert_eq!(app.screen, Screen::Devices);
            }
            "p" => {
                press(&mut app, 'p');
                assert_eq!(app.preset, Preset::ClearVoice, "not during a test");
                app.on_event(EngineEvent::TestFailed("no".into()));
                for next in [Preset::NoisyRoom, Preset::Natural, Preset::ClearVoice] {
                    press(&mut app, 'p');
                    assert_eq!(app.preset, next);
                }
            }
            other => panic!("no test for {other}"),
        }
    }

    fn check_compare_key(label: &str) {
        let names = ["mac", "usb", "gone"];
        let mics = names.map(|name| result(name, -25.0, -60.0, false));
        let mut app = comparing(mics.to_vec());
        match label {
            "← →" => {
                for (code, want) in [
                    (KeyCode::Left, 0),
                    (KeyCode::Right, 1),
                    (KeyCode::Right, 2),
                    (KeyCode::Right, 2),
                    (KeyCode::Left, 1),
                ] {
                    app.on_key(key(code));
                    assert_eq!(app.compare_cursor, want);
                }
            }
            "Enter" => {
                let session = app.session.clone().unwrap();
                app.compare_cursor = 1;
                let load = Action::Load(Box::new(session));
                assert_eq!(app.on_key(key(KeyCode::Enter)), [load]);
                assert_eq!(app.screen, Screen::Listen);
                app.on_loaded(Ok(Playable {
                    tracks: vec![(0, true), (1, true), (2, true)],
                    duration: 9.0,
                }));
                let chosen = ranked_positions(app.session.as_ref().unwrap())[1];
                assert_eq!(app.listen.selected(), Some((chosen, Version::Original)));
            }
            "t" => {
                // With the test's own preset, and the mics that are still there.
                let mics = desk()[..2].to_vec();
                let preset = Preset::Natural;
                let start = Action::Send(EngineCmd::StartTest { mics, preset });
                assert_eq!(press(&mut app, 't'), [start]);
                assert_eq!((app.screen, app.test), (Screen::Test, TestState::Starting));

                let mut app = comparing(vec![result("gone", -25.0, -60.0, false)]);
                assert_eq!(press(&mut app, 't'), []);
                assert!(app.message.is_some() && app.screen == Screen::Compare);
            }
            other => panic!("no test for {other}"),
        }
    }

    fn check_listen_key(label: &str) {
        let mut app = listening(&["Good", "Fair", "Poor"]);
        let player = |cmd| vec![Action::Player(cmd)];
        let select = |track, version| player(PlayerCmd::Select(track, version));
        match label {
            "↑↓" => {
                let mut on = |code| app.on_key(key(code));
                assert_eq!(on(KeyCode::Up), []);
                assert_eq!(on(KeyCode::Down), select(1, Version::Original));
                assert_eq!(on(KeyCode::Down), select(2, Version::Original));
                assert_eq!(on(KeyCode::Down), []);
                assert_eq!(on(KeyCode::Up), select(1, Version::Original));
            }
            "o" => {
                assert_eq!(press(&mut app, 'o'), select(0, Version::Optimised));
                app.on_key(key(KeyCode::Down));
                // The last one has none, and the wish is kept for the others.
                assert_eq!(app.on_key(key(KeyCode::Down)), select(2, Version::Original));
                assert_eq!(app.on_key(key(KeyCode::Up)), select(1, Version::Optimised));
                assert_eq!(press(&mut app, 'o'), select(1, Version::Original));
            }
            "Space" => {
                assert_eq!(press(&mut app, ' '), player(PlayerCmd::Play(true)));
                assert_eq!(press(&mut app, ' '), player(PlayerCmd::Play(false)));
            }
            "← →" => {
                let skip = |secs| player(PlayerCmd::Skip(secs));
                assert_eq!(app.on_key(key(KeyCode::Left)), skip(-2.0));
                assert_eq!(app.on_key(key(KeyCode::Right)), skip(2.0));
            }
            "b" => {
                press(&mut app, 'b');
                assert!(app.listen.is_blind);
                assert_eq!(press(&mut app, 'b'), []);
                assert!(!app.listen.is_blind);
            }
            other => panic!("no test for {other}"),
        }
    }

    fn check_history_key(label: &str) {
        let mut app = with_history(3);
        let id = |app: &App| app.history.chosen().unwrap().id.clone();
        let first = id(&app);
        match label {
            "↑↓ kj" => {
                for (down, up) in [
                    (KeyCode::Down, KeyCode::Up),
                    (KeyCode::Char('j'), KeyCode::Char('k')),
                ] {
                    app.on_key(key(down));
                    assert_eq!(app.history.cursor, 1);
                    app.on_key(key(up));
                    app.on_key(key(up));
                    assert_eq!(app.history.cursor, 0);
                }
            }
            "Enter" => {
                assert_eq!(
                    app.on_key(key(KeyCode::Enter)),
                    [Action::OpenSession(first)]
                );
                app.compare_cursor = 2;
                let session = session(vec![result("mac", -25.0, -60.0, false)]);
                app.on_session(Ok(session.clone()));
                assert_eq!((app.screen, app.compare_cursor), (Screen::Compare, 0));
                assert_eq!(app.session, Some(session));
            }
            "d y" => {
                assert_eq!(press(&mut app, 'y'), []);
                // Every other key keeps it, and a later y does nothing.
                for code in [
                    KeyCode::Char('d'),
                    KeyCode::Esc,
                    KeyCode::Enter,
                    KeyCode::Down,
                ] {
                    press(&mut app, 'd');
                    assert!(app.history.is_confirming);
                    assert_eq!(app.on_key(key(code)), []);
                    assert_eq!((app.screen, id(&app)), (Screen::History, first.clone()));
                    assert_eq!(press(&mut app, 'y'), []);
                }
                press(&mut app, 'd');
                assert_eq!(press(&mut app, 'y'), [Action::DeleteSession(first)]);
            }
            other => panic!("no test for {other}"),
        }
    }

    #[test]
    fn a_deleted_session_is_not_shown_any_more() {
        let mut app = with_history(2);
        let mut shown = session(vec![result("mac", -25.0, -60.0, false)]);
        app.session = Some(shown.clone());
        press(&mut app, 'd');
        press(&mut app, 'y');
        assert!(app.session.is_some(), "another one");
        shown.id = app.history.chosen().unwrap().id.clone();
        app.session = Some(shown);
        press(&mut app, 'd');
        press(&mut app, 'y');
        assert_eq!(app.session, None);
    }

    #[test]
    fn problems_with_saved_sessions_are_shown() {
        let mut app = with_history(2);
        app.on_session(Err("cannot read it".into()));
        assert_eq!(app.screen, Screen::History);
        app.on_history(Err("no access".into()));
        assert_eq!(app.message.as_deref(), Some("cannot read it | no access"));
        assert!(app.history.chosen().is_none());
        for code in [KeyCode::Enter, KeyCode::Char('d'), KeyCode::Char('y')] {
            assert_eq!(app.on_key(key(code)), []);
        }
    }

    #[test]
    fn playback_never_overlaps_with_open_mics() {
        let mut app = ready();
        app.session = Some(session(vec![result("mac", -25.0, -60.0, false)]));
        let load = Action::Load(Box::new(app.session.clone().unwrap()));
        press(&mut app, '2');
        let unwatch = Action::Send(EngineCmd::Watch(false));
        assert_eq!(press(&mut app, '5'), [vec![unwatch], stop()].concat());
        assert_eq!(app.listen.status, ListenStatus::WaitingForMics);
        assert_eq!(press(&mut app, ' '), []);
        assert_eq!(app.on_event(EngineEvent::Stopped), [load]);
        assert_eq!(app.on_event(EngineEvent::Stopped), [], "only once");
        assert_eq!(app.screen, Screen::Listen);
        // The other way round: first silence, then the mics.
        let actions = press(&mut app, '2');
        assert!(
            matches!(
                actions[..],
                [
                    Action::CloseSound,
                    Action::Send(EngineCmd::Monitor(_)),
                    Action::Send(EngineCmd::Watch(true))
                ]
            ),
            "{actions:?}"
        );
        assert_eq!(app.listen.status, ListenStatus::Closed);

        // Left before the mics were closed: nothing is loaded.
        press(&mut app, '5');
        assert_eq!(press(&mut app, '4'), [Action::CloseSound]);
        assert_eq!(app.on_event(EngineEvent::Stopped), []);
    }

    #[test]
    fn mics_that_come_and_go_are_announced() {
        let mut app = ready();
        let usb = desk()[1].clone();
        let mut shows = |event, text: &str| {
            app.on_event(event);
            assert_eq!(app.message.as_deref(), Some(text));
        };
        let gone = EngineEvent::MicChanged(MicEvent::Vanished(usb.clone()));
        shows(gone, "USB2.0 Device was disconnected");
        let back = EngineEvent::MicChanged(MicEvent::Appeared(usb.clone()));
        shows(back, "USB2.0 Device is connected");
        shows(
            EngineEvent::Reopened(usb),
            "USB2.0 Device runs again at 48000 Hz",
        );
    }

    #[test]
    fn a_finished_test_opens_compare() {
        let mut app = testing();
        app.compare_cursor = 3;
        let session = session(vec![result("mac", -25.0, -60.0, false)]);
        app.on_event(EngineEvent::TestFinished(Box::new(session.clone())));
        assert_eq!((app.screen, app.compare_cursor), (Screen::Compare, 0));
        assert_eq!((app.session, app.test), (Some(session), TestState::Ready));
    }

    fn progress(step: TestStep) -> TestProgress {
        TestProgress {
            step,
            remaining_secs: 1.0,
            step_secs: 3.0,
            live: vec![],
            waiting_for: vec![],
        }
    }

    #[test]
    fn a_running_test_is_not_left_by_accident() {
        let mut app = testing();
        app.on_event(EngineEvent::Test(progress(TestStep::Silence)));
        for c in '1'..='6' {
            assert_eq!(press(&mut app, c), []);
            assert_eq!(app.screen, Screen::Test);
            assert!(app.message.as_ref().unwrap().contains("Esc"));
        }
        app.on_event(EngineEvent::TestFailed("no audio".into()));
        assert_eq!(
            (app.test, app.message.unwrap()),
            (
                TestState::Ready,
                "Press Esc to cancel the test first | no audio".into()
            )
        );
    }

    #[test]
    fn events_of_a_cancelled_test_are_ignored() {
        let mut app = testing();
        app.on_key(key(KeyCode::Esc));
        app.on_event(EngineEvent::Test(progress(TestStep::Silence)));
        assert_eq!(app.test, TestState::Ready);
        // Started again before the first one's cancel was answered.
        app.on_key(key(KeyCode::Enter));
        app.on_event(EngineEvent::Test(progress(TestStep::Speech)));
        assert_eq!(app.test, TestState::Starting);
        app.on_event(EngineEvent::Stopped);
        app.on_event(EngineEvent::Test(progress(TestStep::Countdown)));
        assert_eq!(app.test, TestState::Running(progress(TestStep::Countdown)));
        assert_eq!(app.screen, Screen::Test);
    }

    #[test]
    fn a_test_needs_a_mic() {
        let mut app = App::new();
        press(&mut app, '3');
        assert_eq!(app.on_key(key(KeyCode::Enter)), []);
        assert!(app.message.is_some() && app.test == TestState::Ready);
    }

    #[test]
    fn keys_do_nothing_behind_the_help_or_with_other_modifiers() {
        let mut app = App::new();
        press(&mut app, '?');
        press(&mut app, '2');
        assert_eq!(app.screen, Screen::Devices);
        press(&mut app, '?');
        for modifier in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
            for c in ['q', '2', '?'] {
                assert_eq!(app.on_key(KeyEvent::new(KeyCode::Char(c), modifier)), []);
            }
        }
        assert_eq!((app.screen, app.show_help), (Screen::Devices, false));
    }

    #[test]
    fn a_fifth_mic_is_refused_with_a_message() {
        let mut app = App::new();
        let mics = (0..5).map(|i| mic(&i.to_string(), "Mic", Transport::Usb));
        app.on_event(EngineEvent::Devices(mics.collect()));
        for _ in 0..5 {
            assert_eq!(app.message, None);
            press(&mut app, ' ');
            if app.message.is_none() {
                press(&mut app, 'j');
            }
        }
        assert_eq!(
            app.message.as_deref(),
            Some("At most 4 mics can be selected")
        );
        assert_eq!(app.devices.chosen().len(), 4);
    }

    #[test]
    fn live_needs_a_mic() {
        let mut app = App::new();
        assert_eq!(app.on_key(key(KeyCode::Enter)), []);
        assert_eq!(app.screen, Screen::Devices);
        assert!(app.message.is_some());
    }

    #[test]
    fn messages_add_up_and_the_next_key_clears_them() {
        let mut app = App::new();
        let failed = |name: &str| EngineEvent::MicFailed {
            mic: mic(name, name, Transport::Usb),
            message: format!("{name}: busy"),
        };
        app.on_event(failed("A"));
        app.on_event(failed("B"));
        app.on_event(failed("B"));
        assert_eq!(app.message.as_deref(), Some("A: busy | B: busy"));
        app.on_key(key(KeyCode::Down));
        assert_eq!(app.message, None);
    }

    #[test]
    fn a_stop_nobody_asked_for_leaves_live() {
        let mut app = ready();
        press(&mut app, '2');
        app.on_event(EngineEvent::Error("no mic".into()));
        app.on_event(EngineEvent::Stopped);
        assert_eq!(app.screen, Screen::Devices);
        assert_eq!(app.message.as_deref(), Some("no mic"));
    }

    #[test]
    fn leaving_live_and_coming_back_quickly_stays_there() {
        let mut app = ready();
        press(&mut app, '2');
        press(&mut app, '1');
        press(&mut app, '2');
        // The answer to the first visit's stop arrives only now.
        app.on_event(EngineEvent::Stopped);
        assert_eq!(app.screen, Screen::Live);
    }
}
