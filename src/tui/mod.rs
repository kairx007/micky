//! The terminal app.

pub mod app;
pub mod screens;
pub mod sound;
pub mod theme;
pub mod widgets;

use std::path::Path;
use std::time::Duration;

use ratatui::Frame;
use ratatui::crossterm::event::{self, Event};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

use crate::devices::AudioBackend;
use crate::engine::{self, Engine, EngineCmd};
use crate::error::{MickyError, Result};
use crate::{history, paths};
use app::{Action, App, KEYS, Screen};
use sound::Sound;

const FRAME: Duration = Duration::from_millis(33);
const MIN_SIZE: (u16, u16) = (60, 16);

/// ratatui's panic hook restores the terminal at once. That is right for this thread, but when the
/// engine panics the app is still drawing: then `run` notices, restores the terminal and reports.
fn leave_engine_panics_to_run() {
    let restore_and_report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().name() != Some(engine::THREAD) {
            restore_and_report(info);
        }
    }));
}

/// Restores the terminal however `run` ends. For a panic, ratatui's hook has already done it.
struct Restore;

impl Drop for Restore {
    fn drop(&mut self) {
        ratatui::restore();
    }
}

pub fn run(backend: Box<dyn AudioBackend>) -> Result<()> {
    let mut engine = Engine::spawn(backend);
    // Before `try_init`, which can fail halfway through.
    let _restore = Restore;
    let mut terminal = ratatui::try_init()?;
    leave_engine_panics_to_run();
    let mut app = App::new();
    let mut sound = Sound::default();
    engine.send(EngineCmd::Refresh);
    engine.send(EngineCmd::Watch(true));
    loop {
        for event in engine.try_events() {
            let actions = app.on_event(event);
            if perform(actions, &mut app, &engine, &mut sound) {
                return Ok(());
            }
        }
        let actions = sound.update(&mut app);
        perform(actions, &mut app, &engine, &mut sound);
        if let Some(why) = engine.failure() {
            let message = format!("the audio engine stopped working: {why}");
            return Err(MickyError::Other(message));
        }
        terminal.draw(|frame| draw(&app, frame))?;
        // Every waiting key before the next draw, so holding one down cannot build up a backlog.
        let mut wait = FRAME;
        while event::poll(wait)? {
            wait = Duration::ZERO;
            if let Event::Key(key) = event::read()?
                && key.is_press()
            {
                let actions = app.on_key(key);
                if perform(actions, &mut app, &engine, &mut sound) {
                    return Ok(());
                }
            }
        }
    }
}

/// Returns true when it is time to quit.
fn perform(actions: Vec<Action>, app: &mut App, engine: &Engine, sound: &mut Sound) -> bool {
    for action in actions {
        match action {
            Action::None => {}
            Action::Quit => return true,
            Action::Send(cmd) => engine.send(cmd),
            Action::Load(session) => sound.load(*session),
            Action::CloseSound => sound.close(),
            Action::Player(cmd) => sound.control(cmd),
            Action::ListSessions => app.on_history(with_data_dir(history::list)),
            Action::OpenSession(id) => {
                app.on_session(with_data_dir(|root| history::load(root, &id)));
            }
            Action::DeleteSession(id) => {
                if let Err(message) = with_data_dir(|root| history::delete(root, &id)) {
                    app.message = Some(message);
                }
                app.on_history(with_data_dir(history::list));
            }
        }
    }
    false
}

/// Small files only, so there is no need for another thread.
fn with_data_dir<T>(action: impl FnOnce(&Path) -> Result<T>) -> std::result::Result<T, String> {
    let done = paths::data_dir().and_then(|root| action(&root));
    done.map_err(|e| e.to_string())
}

/// Pure: the same app always gives the same cells.
pub fn draw(app: &App, frame: &mut Frame) {
    let area = frame.area();
    if area.width < MIN_SIZE.0 || area.height < MIN_SIZE.1 {
        let text = "Make the window larger (60×16 or more)";
        frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: true }), area);
        return;
    }
    let [header, body, message, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(area);
    frame.render_widget(header_line(app), header);
    draw_body(app, frame, body);
    if let Some(text) = &app.message {
        let text = clip(text, message.width as usize);
        frame.render_widget(Line::styled(text, theme::MESSAGE), message);
    }
    frame.render_widget(footer_line(app.screen, footer.width as usize), footer);
    if app.show_help {
        screens::help::draw(app.screen, frame, area);
    }
}

fn draw_body(app: &App, frame: &mut Frame, area: Rect) {
    match app.screen {
        Screen::Live => screens::live::draw(app, frame, area),
        Screen::Compare => screens::compare::draw(app, frame, area),
        Screen::Listen => screens::listen::draw(app, frame, area),
        Screen::Test => screens::test::draw(app, frame, area),
        Screen::History => screens::history::draw(app, frame, area),
        Screen::Devices => screens::devices::draw(app, frame, area),
    }
}

fn header_line(app: &App) -> Line<'static> {
    let mut spans = vec![Span::styled("micky ", theme::APP_NAME)];
    for (i, screen) in Screen::ALL.into_iter().enumerate() {
        let style = match screen {
            s if s == app.screen => theme::TAB_CURRENT,
            _ => theme::TAB,
        };
        spans.push(Span::styled(
            format!(" {} {} ", i + 1, screen.name()),
            style,
        ));
    }
    Line::from(spans)
}

/// The keys that work now: help and quit, then the screen's own, then the rest, as far as they fit.
fn footer_line(screen: Screen, width: usize) -> Line<'static> {
    let global = || KEYS.iter().filter(|(place, ..)| place.is_none());
    let own = KEYS.iter().filter(|(place, ..)| *place == Some(screen));
    let mut line = Line::default();
    for (_, key, what) in global().take(2).chain(own).chain(global().skip(2)) {
        let gap = if line.width() == 0 { "" } else { "  " };
        let item = [
            Span::raw(gap),
            Span::styled(*key, theme::KEY),
            Span::raw(" "),
            Span::raw(*what),
        ];
        if line.width() + item.iter().map(Span::width).sum::<usize>() > width {
            break;
        }
        line.extend(item);
    }
    line
}

/// Shortens text that is wider than `width` cells, ending it in `…`.
pub fn clip(text: &str, width: usize) -> String {
    if Span::raw(text).width() <= width {
        return text.into();
    }
    let mut clipped = String::new();
    for c in text.chars() {
        clipped.push(c);
        if Span::raw(clipped.as_str()).width() + 1 > width {
            clipped.pop();
            break;
        }
    }
    if width > 0 {
        clipped.push(theme::ELLIPSIS);
    }
    clipped
}

/// Breaks text into lines of at most `width` cells at spaces. Longer words are left whole.
pub fn wrap(text: &str, width: u16) -> Vec<Line<'static>> {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        match lines.last_mut() {
            Some(line) if Span::raw(format!("{line} {word}")).width() <= width as usize => {
                line.push(' ');
                line.push_str(word);
            }
            _ => lines.push(word.into()),
        }
    }
    lines.into_iter().map(Line::from).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use app::tests::{press, ready};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;

    pub(crate) fn render_buffer(app: &App, width: u16, height: u16) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| draw(app, frame)).unwrap();
        terminal.backend().buffer().clone()
    }

    /// The screen as lines of text.
    pub(crate) fn render(app: &App, width: u16, height: u16) -> Vec<String> {
        let buffer = render_buffer(app, width, height);
        let row = |y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        };
        (0..height).map(|y| row(y).trim_end().to_owned()).collect()
    }

    #[test]
    fn header_message_and_footer_are_in_place() {
        for (width, height) in [(80, 24), (120, 40), (60, 16)] {
            let mut app = ready();
            app.message = Some("A message".into());
            let lines = render(&app, width, height);
            assert_eq!(
                lines[0],
                "micky  1 Devices  2 Live  3 Test  4 Compare  5 Listen  6 History"
                    .get(..width as usize)
                    .unwrap_or("micky  1 Devices  2 Live  3 Test  4 Compare  5 Listen  6 History")
                    .trim_end()
            );
            let last = lines.len() - 1;
            assert_eq!(lines[last - 1], "A message");
            assert!(lines[last].starts_with("? Help  q Quit"), "{}", lines[last]);
        }
    }

    #[test]
    fn the_current_tab_stands_out() {
        let mut app = ready();
        press(&mut app, '2');
        let buffer = render_buffer(&app, 80, 24);
        let style_at = |word: &str| {
            let line = &render(&app, 80, 24)[0];
            buffer[(line.find(word).unwrap() as u16, 0)].style()
        };
        assert_eq!(
            style_at("Live").add_modifier,
            theme::TAB_CURRENT.add_modifier
        );
        assert!(style_at("Devices").add_modifier.is_empty());
    }

    #[test]
    fn help_covers_the_screen_completely() {
        let mut app = ready();
        press(&mut app, '?');
        for screen in Screen::ALL {
            app.screen = screen;
            for (width, height) in [(80, 24), (60, 16)] {
                let text = render(&app, width, height).join("\n");
                for (_, key, what) in KEYS.iter().filter(|k| k.0.is_none_or(|s| s == screen)) {
                    assert!(text.contains(&format!("{key:<9}{what}")), "{key}:\n{text}");
                }
            }
        }
    }

    #[test]
    fn a_small_window_says_so() {
        for (width, height) in [(59, 15), (59, 40), (200, 15)] {
            let lines = render(&ready(), width, height);
            assert_eq!(lines[0], "Make the window larger (60×16 or more)");
            assert!(lines[1..].iter().all(String::is_empty));
        }
    }

    #[test]
    fn no_size_panics() {
        let mut app = ready();
        app.message = Some("x".repeat(300));
        for help in [false, true] {
            app.show_help = help;
            for screen in Screen::ALL {
                app.screen = screen;
                for width in (1..=64).chain([80, 300]) {
                    for height in (1..=20).chain([60]) {
                        render_buffer(&app, width, height);
                    }
                }
            }
        }
    }

    #[test]
    fn wrapping_keeps_every_word() {
        let wrapped = |width| -> Vec<String> {
            let lines = wrap("one two  three four", width);
            lines.iter().map(Line::to_string).collect()
        };
        assert_eq!(wrapped(80), ["one two three four"]);
        assert_eq!(wrapped(9), ["one two", "three", "four"]);
        assert_eq!(wrapped(3), ["one", "two", "three", "four"]);
        assert!(wrap("", 5).is_empty());
    }

    #[test]
    fn clipping_counts_cells_not_characters() {
        assert_eq!(clip("Microphone", 10), "Microphone");
        assert_eq!(clip("Microphone", 5), "Micr…");
        assert_eq!(clip("マイクロホン", 5), "マイ…");
        assert_eq!(clip("マイクロホン", 6), "マイ…");
        assert_eq!(clip("Microphone", 1), "…");
        assert_eq!(clip("Microphone", 0), "");
    }
}
