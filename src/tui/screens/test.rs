//! The guided test, before and while it runs.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, LineGauge, Paragraph};

use crate::engine::LiveReading;
use crate::guided::{READING_TEXT, TestPlan, TestProgress, TestStep};
use crate::tui::app::{App, TestState};
use crate::tui::widgets::{BIG_ROWS, Meter, big_number};
use crate::tui::{clip, theme, wrap};
use crate::types::StreamState;

pub fn draw(app: &App, frame: &mut Frame, area: Rect) {
    match &app.test {
        TestState::Ready => draw_ready(app, frame, area),
        TestState::Starting => frame.render_widget("Opening the mics…", area),
        TestState::Running(progress) => draw_running(progress, frame, area),
    }
}

fn draw_ready(app: &App, frame: &mut Frame, area: Rect) {
    let block = Block::bordered()
        .title(" Guided test ")
        .title_style(theme::TITLE);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let names: Vec<String> = app.devices.chosen().into_iter().map(|m| m.name).collect();
    let mics = match names.is_empty() {
        true => "no mic (select some on Devices)".into(),
        false => names.join(", "),
    };
    let plan = TestPlan::default();
    let steps = format!(
        "First stay silent for {} seconds, then read a text aloud for {} seconds. All mics record \
         at the same time.",
        plan.silence, plan.speech
    );
    let field = |name: &'static str, value: String| {
        let width = usize::from(inner.width).saturating_sub(name.len());
        Line::from(vec![
            Span::styled(name, theme::DIMMED),
            Span::raw(clip(&value, width)),
        ])
    };
    let mut lines = vec![
        field("Mics    ", mics),
        field("Preset  ", app.preset.label().into()),
        Line::default(),
    ];
    for text in [
        steps.as_str(),
        "Put the mics at the same distance from your mouth, or the nearer one wins.",
    ] {
        lines.extend(wrap(text, inner.width));
        lines.push(Line::default());
    }
    lines.push(Line::styled("Press Enter to start.", theme::TITLE));
    frame.render_widget(Paragraph::new(lines), inner);
}

fn draw_running(progress: &TestProgress, frame: &mut Frame, area: Rect) {
    if progress.step == TestStep::Waiting {
        let what = format!("Waiting for {}", progress.waiting_for.join(", "));
        let mut lines = wrap(&what, area.width);
        lines
            .iter_mut()
            .for_each(|l| *l = l.clone().style(theme::TITLE));
        lines.extend(wrap(
            "A Bluetooth mic needs a moment to switch to call mode.",
            area.width,
        ));
        let [text, _, meters] = Layout::vertical([
            Constraint::Length(lines.len() as u16),
            Constraint::Length(1),
            Constraint::Fill(1),
        ])
        .areas(area);
        frame.render_widget(Paragraph::new(lines), text);
        for (reading, row) in progress.live.iter().zip(meters.rows()) {
            draw_meter(reading, frame, row);
        }
        return;
    }
    let what = match progress.step {
        TestStep::Countdown => "Get comfortable. Next: stay silent",
        TestStep::Silence => "Stay silent",
        TestStep::GetReady => "Get ready to read this aloud",
        TestStep::Speech => "Read aloud. Finished early? Keep talking",
        TestStep::Waiting | TestStep::Analysing => "Analysing the recordings…",
    };
    if progress.step == TestStep::Analysing {
        frame.render_widget(Line::styled(what, theme::TITLE), area);
        return;
    }
    let seconds = progress.remaining_secs.ceil().max(0.0) as u32;
    let text = wrap(READING_TEXT, area.width);
    let mics = progress.live.len() as u16;
    let rows = text.len() as u16 + mics;
    // Title, gauge and two empty rows.
    let is_big = area.height >= rows + BIG_ROWS + 4;
    let [title, digits, gauge, _, reading, _, meters] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(if is_big { BIG_ROWS } else { 0 }),
        Constraint::Length(1),
        Constraint::Max(1),
        Constraint::Length(text.len() as u16),
        Constraint::Max(1),
        Constraint::Length(mics),
    ])
    .areas(area);

    let heading = match is_big {
        true => what.into(),
        false => format!("{what} ({seconds})"),
    };
    frame.render_widget(Line::styled(heading, theme::TITLE), title);
    frame.render_widget(Paragraph::new(big_number(seconds)), digits);
    let done = 1.0 - f64::from(progress.remaining_secs / progress.step_secs.max(f32::MIN_POSITIVE));
    let bar = LineGauge::default()
        .ratio(done.clamp(0.0, 1.0))
        .filled_symbol("█")
        .unfilled_symbol("░")
        .filled_style(theme::PROGRESS)
        .unfilled_style(theme::DIMMED)
        .label("");
    frame.render_widget(bar, gauge);
    // Shown early, so it can be read through once.
    let style = match progress.step {
        TestStep::Speech => theme::TITLE,
        TestStep::GetReady => theme::TAB,
        _ => theme::DIMMED,
    };
    frame.render_widget(Paragraph::new(text).style(style), reading);
    for (reading, row) in progress.live.iter().zip(meters.rows()) {
        draw_meter(reading, frame, row);
    }
}

fn draw_meter(reading: &LiveReading, frame: &mut Frame, row: Rect) {
    let [name, rest] =
        Layout::horizontal([Constraint::Percentage(30), Constraint::Fill(1)]).areas(row);
    let text = clip(&reading.mic.name, usize::from(name.width).saturating_sub(1));
    frame.render_widget(text, name);
    let problem = match reading.state {
        StreamState::Running if reading.zero_cause.is_some() => "completely silent",
        StreamState::Running => {
            let reading = &reading.level;
            frame.render_widget(Meter { reading }, rest);
            return;
        }
        StreamState::Lost => "UNPLUGGED",
        StreamState::Invalidated => "RATE CHANGED",
    };
    frame.render_widget(Line::styled(problem, theme::PROBLEM), rest);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::EngineEvent;
    use crate::tui::app::Screen;
    use crate::tui::app::tests::{key, press, ready};
    use crate::tui::screens::live::tests::reading;
    use crate::tui::tests::render;
    use crate::types::ZeroCause;
    use ratatui::crossterm::event::KeyCode;

    fn running(step: TestStep, remaining_secs: f32, live: Vec<LiveReading>) -> App {
        let mut app = ready();
        press(&mut app, '3');
        app.on_key(key(KeyCode::Enter));
        app.on_event(EngineEvent::Test(TestProgress {
            step,
            remaining_secs,
            step_secs: 10.0,
            live,
            waiting_for: vec!["AirPods".into()],
        }));
        app
    }

    fn words(app: &App, width: u16, height: u16) -> String {
        let text = render(app, width, height).join(" ");
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn before_the_start_it_says_what_will_happen() {
        let mut app = ready();
        press(&mut app, '3');
        assert_eq!(app.screen, Screen::Test);
        for (width, height) in [(80, 24), (60, 16)] {
            let text = render(&app, width, height).join("\n");
            for part in [
                "Mics    MacBook Air Microphone",
                "Preset  Clear Voice",
                "silent for 5 seconds",
                "same distance",
                "Press Enter to start.",
            ] {
                assert!(text.contains(part), "{part}:\n{text}");
            }
        }
        let mut empty = App::new();
        press(&mut empty, '3');
        assert!(
            render(&empty, 80, 24)
                .join("\n")
                .contains("select some on Devices")
        );
    }

    #[test]
    fn every_step_fits_with_four_mics() {
        let mics = || {
            ["One", "Two", "Three", "Four"]
                .map(|n| reading(n, 48_000))
                .to_vec()
        };
        for (step, title) in [
            (TestStep::Countdown, "Next: stay silent"),
            (TestStep::Silence, "Stay silent"),
            (TestStep::GetReady, "Get ready"),
            (TestStep::Speech, "Keep talking"),
        ] {
            let app = running(step, 6.2, mics());
            for (width, height) in [(80, 24), (120, 40), (60, 16)] {
                let text = words(&app, width, height);
                assert!(text.contains(title), "{text}");
                assert!(text.contains(READING_TEXT), "{text}");
                assert_eq!(text.matches("dB peak").count(), 4, "{text}");
            }
            assert!(words(&app, 60, 16).contains("(7)"));
        }
    }

    #[test]
    fn the_bar_shows_how_much_is_done() {
        let filled = |remaining| {
            let app = running(TestStep::Speech, remaining, vec![]);
            let lines = render(&app, 80, 24);
            let is_bar = |l: &&String| l.len() > 200 && l.trim().chars().all(|c| "█░".contains(c));
            let bar = lines.iter().find(is_bar).unwrap();
            bar.matches('█').count()
        };
        assert_eq!(filled(10.0), 0);
        assert!((38..=41).contains(&filled(5.0)), "{}", filled(5.0));
        assert!(filled(0.0) >= 78);
    }

    #[test]
    fn waiting_names_the_mic() {
        let app = running(TestStep::Waiting, 0.0, vec![reading("AirPods", 16_000)]);
        for (width, height) in [(80, 24), (60, 16)] {
            let text = words(&app, width, height);
            assert!(
                text.contains("Waiting for AirPods A Bluetooth mic"),
                "{text}"
            );
            assert!(text.contains("dB peak"), "{text}");
        }
    }

    #[test]
    fn mics_in_trouble_say_so() {
        let mut lost = reading("Gone", 48_000);
        lost.state = StreamState::Lost;
        let mut silent = reading("Mute", 48_000);
        silent.zero_cause = Some(ZeroCause::MutedOrHardware);
        let app = running(TestStep::Silence, 3.0, vec![lost, silent]);
        let text = words(&app, 80, 24);
        assert!(
            text.contains("Gone UNPLUGGED") && text.contains("Mute completely silent"),
            "{text}"
        );
        let app = running(TestStep::Analysing, 0.0, vec![]);
        assert!(words(&app, 80, 24).contains("Analysing the recordings"));
    }
}
