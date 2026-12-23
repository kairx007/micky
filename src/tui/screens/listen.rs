//! Playing the recordings of a test, switching between the mics.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{LineGauge, Paragraph};

use crate::playback::Version;
use crate::tui::app::App;
use crate::tui::{clip, theme, wrap};

#[derive(Clone, Debug, Default, PartialEq)]
pub enum ListenStatus {
    /// The screen is not open.
    #[default]
    Closed,
    /// For the mics to be closed, or they would hear the playback.
    WaitingForMics,
    Loading,
    Ready,
    Failed(String),
}

/// What there is to play, once it is loaded.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Playable {
    /// For each track of the player, its position in `SessionRecord::mics`, and whether it has an
    /// optimised version.
    pub tracks: Vec<(usize, bool)>,
    pub duration: f64,
}

#[derive(Clone, Debug, Default)]
pub struct ListenState {
    pub status: ListenStatus,
    pub playable: Playable,
    /// Tracks as they are listed.
    pub order: Vec<usize>,
    /// Position in `order`.
    pub cursor: usize,
    pub wants_optimised: bool,
    /// Mic names are hidden.
    pub is_blind: bool,
    pub is_playing: bool,
    /// In seconds.
    pub position: f64,
}

impl ListenState {
    /// The track and version that should be heard.
    pub fn selected(&self) -> Option<(usize, Version)> {
        let track = *self.order.get(self.cursor)?;
        let (_, has_optimised) = self.playable.tracks[track];
        let version = match self.wants_optimised && has_optimised {
            true => Version::Optimised,
            false => Version::Original,
        };
        Some((track, version))
    }

    pub fn move_cursor(&mut self, down: bool) {
        let last = self.order.len().saturating_sub(1);
        self.cursor = match down {
            true => (self.cursor + 1).min(last),
            false => self.cursor.saturating_sub(1),
        };
    }

    /// Hides the names and mixes the mics up, or shows the names again. They then stay in the
    /// same order, so it can be seen which was which.
    pub fn toggle_blind(&mut self, mut random: u64) {
        self.is_blind = !self.is_blind;
        if self.is_blind {
            for i in (1..self.order.len()).rev() {
                let n = i as u64 + 1;
                self.order.swap(i, (random % n) as usize);
                random /= n;
            }
            // Staying on the same mic would give away where it went.
            self.cursor = 0;
        }
    }
}

pub fn draw(app: &App, frame: &mut Frame, area: Rect) {
    let Some(session) = &app.session else {
        frame.render_widget("No test yet. Press 3 to run one.", area);
        return;
    };
    let listen = &app.listen;
    match &listen.status {
        ListenStatus::Ready => {}
        ListenStatus::Failed(why) => {
            let lines = wrap(&format!("Cannot play: {why}"), area.width);
            frame.render_widget(Paragraph::new(lines).style(theme::PROBLEM), area);
            return;
        }
        _ => {
            frame.render_widget("Loading the recordings…", area);
            return;
        }
    }

    let width = usize::from(area.width);
    let mut lines = vec![
        Line::styled("Every version is played equally loud", theme::TITLE),
        Line::default(),
    ];
    for (i, track) in listen.order.iter().enumerate() {
        let mic = &session.mics[listen.playable.tracks[*track].0].mic;
        let is_pick = session.suggestion.pick.as_ref() == Some(&mic.id);
        let label = match listen.is_blind {
            true => format!("Mic {}", char::from(b'A' + i as u8 % 26)),
            false if is_pick => format!("{} (suggested)", mic.name),
            false => mic.name.clone(),
        };
        let is_chosen = i == listen.cursor;
        let (sign, style) = match is_chosen {
            true => ("▶ ", theme::CURSOR),
            false => ("  ", theme::TAB),
        };
        lines.push(Line::from(vec![
            Span::raw(sign),
            Span::styled(clip(&label, width.saturating_sub(2)), style),
        ]));
    }
    lines.push(Line::default());

    let optimised = format!("Optimised ({})", session.preset.label());
    let is_optimised = matches!(listen.selected(), Some((_, Version::Optimised)));
    let version = |name: String, is_chosen: bool| match is_chosen {
        true => Span::styled(format!("[{name}]"), theme::TITLE),
        false => Span::styled(format!(" {name} "), theme::DIMMED),
    };
    lines.push(Line::from(vec![
        version("Original".into(), !is_optimised),
        Span::raw(" "),
        version(optimised, is_optimised),
    ]));
    if listen.wants_optimised && !is_optimised {
        let text = "There is no optimised version of this mic.";
        lines.push(Line::styled(text, theme::MESSAGE));
    }

    let missing = session.mics.iter().enumerate().filter(|(i, _)| {
        let mut tracks = listen.playable.tracks.iter();
        !tracks.any(|(mic, _)| mic == i)
    });
    let missing: Vec<&str> = missing.map(|(_, m)| m.mic.name.as_str()).collect();
    if !missing.is_empty() {
        let text = format!("No recording of {}", missing.join(", "));
        lines.push(Line::styled(clip(&text, width), theme::MESSAGE));
    }

    let [top, _, time, bar, _, hint] = Layout::vertical([
        Constraint::Length(lines.len() as u16),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Max(1),
        Constraint::Fill(1),
    ])
    .areas(area);
    frame.render_widget(Paragraph::new(lines), top);
    let state = if listen.is_playing {
        "Playing"
    } else {
        "Paused"
    };
    let duration = listen.playable.duration;
    let text = format!("{state}  {} / {}", clock(listen.position), clock(duration));
    frame.render_widget(text, time);
    let gauge = LineGauge::default()
        .ratio((listen.position / duration.max(0.001)).clamp(0.0, 1.0))
        .filled_symbol("█")
        .unfilled_symbol("░")
        .filled_style(theme::PROGRESS)
        .unfilled_style(theme::DIMMED)
        .label("");
    frame.render_widget(gauge, bar);
    let text = match listen.is_blind {
        true => "Choose the one you like best, then press b to see which mic it is.",
        false => "Press b to hide the names and mix the mics up.",
    };
    frame.render_widget(
        Paragraph::new(wrap(text, area.width)).style(theme::DIMMED),
        hint,
    );
}

fn clock(secs: f64) -> String {
    let secs = secs.max(0.0) as u64;
    format!("{}:{:02}", secs / 60, secs % 60)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::tui::app::Screen;
    use crate::tui::app::tests::press;
    use crate::tui::screens::compare::tests::{comparing, result};
    use crate::tui::tests::render;

    /// On the Listen screen with these mics loaded. The last one has no optimised version.
    pub(crate) fn listening(names: &[&str]) -> App {
        let noise = |i: usize| -65.0 + 10.0 * i as f32;
        let mics = names.iter().enumerate();
        let mics = mics.map(|(i, name)| result(name, -25.0, noise(i), false));
        let mut app = comparing(mics.collect());
        press(&mut app, '5');
        let tracks = (0..names.len()).map(|i| (i, i + 1 < names.len()));
        app.on_loaded(Ok(Playable {
            tracks: tracks.collect(),
            duration: 75.0,
        }));
        app
    }

    fn text(app: &App) -> String {
        for (width, height) in [(60, 16), (120, 40)] {
            render(app, width, height);
        }
        render(app, 80, 24).join("\n")
    }

    #[test]
    fn shows_mics_version_and_time() {
        let mut app = listening(&["Good", "Fair", "Poor"]);
        app.listen.position = 65.4;
        let screen = text(&app);
        for part in [
            "▶ Good (suggested)",
            "  Fair",
            "[Original]  Optimised (Natural)",
            "Paused  1:05 / 1:15",
        ] {
            assert!(screen.contains(part), "{part}:\n{screen}");
        }
        press(&mut app, 'o');
        press(&mut app, ' ');
        let screen = text(&app);
        assert!(
            screen.contains("Original  [Optimised (Natural)]"),
            "{screen}"
        );
        assert!(screen.contains("Playing"), "{screen}");
        app.listen.cursor = 2;
        let screen = text(&app);
        assert!(screen.contains("[Original]"), "{screen}");
        assert!(screen.contains("There is no optimised version"), "{screen}");
    }

    #[test]
    fn a_blind_test_hides_every_name() {
        let mut app = listening(&["Good", "Fair", "Poor"]);
        press(&mut app, 'b');
        let screen = text(&app);
        for name in ["Good", "Fair", "Poor", "suggested"] {
            assert!(!screen.contains(name), "{screen}");
        }
        assert!(
            screen.contains("▶ Mic A") && screen.contains("Mic C"),
            "{screen}"
        );
        press(&mut app, 'b');
        assert!(text(&app).contains("Good (suggested)"));
    }

    #[test]
    fn blind_orders_are_mixed_but_complete() {
        let mut seen = std::collections::HashSet::new();
        for random in 0..60 {
            let mut listen = ListenState {
                order: vec![0, 1, 2],
                cursor: 2,
                ..ListenState::default()
            };
            listen.toggle_blind(random);
            assert_eq!(listen.cursor, 0);
            let mut sorted = listen.order.clone();
            sorted.sort();
            assert_eq!(sorted, [0, 1, 2]);
            let order = listen.order.clone();
            listen.toggle_blind(random);
            assert_eq!((listen.order, listen.is_blind), (order.clone(), false));
            seen.insert(order);
        }
        assert_eq!(seen.len(), 6, "every order is possible");
    }

    #[test]
    fn other_states_are_explained() {
        let mut app = listening(&["Good", "Fair"]);
        app.on_loaded(Ok(Playable {
            tracks: vec![(1, false)],
            duration: 5.0,
        }));
        let screen = text(&app);
        assert!(
            screen.contains("▶ Fair") && screen.contains("No recording of Good"),
            "{screen}"
        );
        app.on_loaded(Err("the recordings of this test are missing".into()));
        assert!(text(&app).contains("Cannot play: the recordings of this test are missing"));
        app.listen.status = ListenStatus::Loading;
        assert!(text(&app).contains("Loading"));
        let mut app = App::new();
        press(&mut app, '5');
        assert_eq!(app.screen, Screen::Listen);
        assert!(text(&app).contains("No test yet. Press 3 to run one."));
    }
}
