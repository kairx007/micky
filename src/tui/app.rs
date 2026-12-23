//! What the app is showing, and how keys and engine events change it. No input or output here.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::engine::{EngineCmd, EngineEvent, LiveReading};
use crate::types::MicInfo;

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

    pub fn is_available(self) -> bool {
        matches!(self, Screen::Devices | Screen::Live)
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
];

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    None,
    Quit,
    Send(EngineCmd),
}

pub struct App {
    pub screen: Screen,
    pub show_help: bool,
    pub mics: Vec<MicInfo>,
    pub live: Vec<LiveReading>,
    /// Shown above the footer until the next key.
    pub message: Option<String>,
    /// `Stop` commands not yet answered. While there are any, `Live` events are leftovers.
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
            mics: Vec::new(),
            live: Vec::new(),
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
        match key.code {
            KeyCode::Char('q') => return vec![Action::Quit],
            KeyCode::Char('?') => self.show_help = !self.show_help,
            KeyCode::Esc if self.show_help => self.show_help = false,
            // Whatever the help covers must not change unseen.
            _ if self.show_help => {}
            KeyCode::Esc => return self.go_to(Screen::Devices),
            KeyCode::Char(c @ '1'..='6') => {
                return self.go_to(Screen::ALL[c as usize - '1' as usize]);
            }
            _ => {}
        }
        vec![]
    }

    fn go_to(&mut self, screen: Screen) -> Vec<Action> {
        if !screen.is_available() {
            self.message = Some("Not available yet".into());
            return vec![];
        }
        if screen == self.screen {
            return vec![];
        }
        let left = std::mem::replace(&mut self.screen, screen);
        if left == Screen::Live {
            self.live.clear();
            self.pending_stops += 1;
            return vec![Action::Send(EngineCmd::Stop)];
        }
        vec![]
    }

    pub fn on_event(&mut self, event: EngineEvent) -> Vec<Action> {
        match event {
            EngineEvent::Permission(_) => {}
            EngineEvent::Devices(mics) => self.mics = mics,
            EngineEvent::Live(readings) => {
                if self.screen == Screen::Live && self.pending_stops == 0 {
                    self.live = readings;
                }
            }
            EngineEvent::MicFailed { message, .. } | EngineEvent::Error(message) => {
                self.add_message(&message);
            }
            EngineEvent::Stopped if self.pending_stops > 0 => self.pending_stops -= 1,
            EngineEvent::Stopped => {
                // Not asked for, so no mic could be opened.
                self.live.clear();
                self.screen = Screen::Devices;
            }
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
    use crate::types::Transport;

    pub(crate) fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    pub(crate) fn press(app: &mut App, c: char) -> Vec<Action> {
        app.on_key(key(KeyCode::Char(c)))
    }

    fn stop() -> Vec<Action> {
        vec![Action::Send(EngineCmd::Stop)]
    }

    #[test]
    fn every_key_in_the_table_works() {
        for (_, label, _) in KEYS {
            let mut app = App::new();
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
                    for c in '3'..='6' {
                        app.message = None;
                        assert_eq!(press(&mut app, c), []);
                        assert_eq!(app.screen, Screen::Devices);
                        assert_eq!(app.message.as_deref(), Some("Not available yet"));
                    }
                }
                "Esc" => {
                    press(&mut app, '2');
                    press(&mut app, '?');
                    assert_eq!(app.on_key(key(KeyCode::Esc)), []);
                    assert_eq!((app.show_help, app.screen), (false, Screen::Live));
                    assert_eq!(app.on_key(key(KeyCode::Esc)), stop());
                    assert_eq!(app.screen, Screen::Devices);
                }
                other => panic!("no test for {other}"),
            }
        }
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
        let mut app = App::new();
        press(&mut app, '2');
        app.on_event(EngineEvent::Error("no mic".into()));
        app.on_event(EngineEvent::Stopped);
        assert_eq!(app.screen, Screen::Devices);
        assert_eq!(app.message.as_deref(), Some("no mic"));
    }

    #[test]
    fn leaving_live_and_coming_back_quickly_stays_there() {
        let mut app = App::new();
        press(&mut app, '2');
        press(&mut app, '1');
        press(&mut app, '2');
        // The answer to the first visit's stop arrives only now.
        app.on_event(EngineEvent::Stopped);
        assert_eq!(app.screen, Screen::Live);
    }
}
