//! Levels and spectrum of the open mics, one panel each.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use crate::engine::LiveReading;
use crate::permission;
use crate::tui::widgets::{Meter, SpectrumBars};
use crate::tui::{app::App, clip, theme, wrap};
use crate::types::StreamState;

/// Panels with fewer rows, borders included, show the meter only.
const ROWS_FOR_SPECTRUM: u16 = 5;
const QUIET_HINT: &str = " very quiet: move closer or raise the input level ";

pub fn draw(app: &App, frame: &mut Frame, area: Rect) {
    if app.live.is_empty() {
        frame.render_widget(Paragraph::new("Opening…"), area);
        return;
    }
    let panels = Layout::vertical(app.live.iter().map(|_| Constraint::Fill(1))).split(area);
    for (i, (reading, area)) in app.live.iter().zip(panels.iter()).enumerate() {
        draw_mic(reading, app.is_quiet(i), frame, *area);
    }
}

fn draw_mic(reading: &LiveReading, is_quiet: bool, frame: &mut Frame, area: Rect) {
    let trouble = trouble(reading);
    let mut block = Block::bordered().title(title(reading, area.width));
    if is_quiet && trouble.is_none() {
        block = block.title_bottom(Line::styled(QUIET_HINT, theme::MESSAGE));
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let has_room = area.height >= ROWS_FOR_SPECTRUM;
    let [top, rest] = Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(inner);
    match trouble {
        Some(text) if has_room => {
            frame.render_widget(
                Meter {
                    reading: &reading.level,
                },
                top,
            );
            let text = Paragraph::new(wrap(text, rest.width)).style(theme::PROBLEM);
            frame.render_widget(text, rest);
        }
        // The reason matters more than a meter that shows nothing.
        Some(text) => {
            let text = clip(text, inner.width as usize);
            frame.render_widget(Line::styled(text, theme::PROBLEM), top);
        }
        None => {
            frame.render_widget(
                Meter {
                    reading: &reading.level,
                },
                top,
            );
            if has_room {
                let spectrum = &reading.spectrum;
                frame.render_widget(SpectrumBars { spectrum }, rest);
            }
        }
    }
}

/// Name, type, rate and state. Only the name gives way when there is little room.
fn title(reading: &LiveReading, width: u16) -> Line<'static> {
    let mic = &reading.mic;
    let (state, style) = match reading.state {
        StreamState::Running => ("running", theme::DIMMED),
        StreamState::Lost => ("UNPLUGGED", theme::PROBLEM),
        StreamState::Invalidated => ("RATE CHANGED", theme::PROBLEM),
    };
    let mut rest = vec![
        Span::raw(format!(
            "  {}  {} Hz  ",
            mic.transport.label(),
            mic.sample_rate
        )),
        Span::styled(state, style),
    ];
    if reading.dropped_frames > 0 {
        let text = format!("  DROPPED {} frames", reading.dropped_frames);
        rest.push(Span::styled(text, theme::PROBLEM));
    }
    rest.push(Span::raw(" "));
    // Two corners and the space before the name.
    let taken = rest.iter().map(Span::width).sum::<usize>() + 3;
    let name = clip(&mic.name, usize::from(width).saturating_sub(taken));
    let mut line = Line::from(vec![Span::raw(" "), Span::styled(name, theme::TITLE)]);
    line.extend(rest);
    line
}

/// What to say instead of showing a spectrum, if something is wrong.
fn trouble(reading: &LiveReading) -> Option<&'static str> {
    match (reading.state, reading.zero_cause) {
        (StreamState::Lost, _) => {
            Some("UNPLUGGED. Connect the mic again, then go back with Esc and reopen it.")
        }
        (StreamState::Invalidated, _) => {
            Some("The mic changed its sample rate. Go back with Esc and reopen it.")
        }
        (StreamState::Running, cause) => cause.map(permission::zero_message),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::devices::tests::mic;
    use crate::dsp::spectrum::centers;
    use crate::engine::EngineEvent;
    use crate::tui::app::tests::{press, ready};
    use crate::tui::tests::render;
    use crate::types::{LevelReading, Spectrum, Transport, ZeroCause};

    pub(crate) fn reading(name: &str, rate: u32) -> LiveReading {
        let centers_hz = centers(rate);
        LiveReading {
            mic: crate::types::MicInfo {
                sample_rate: rate,
                ..mic(name, name, Transport::Usb)
            },
            level: LevelReading {
                rms_db: -20.0,
                peak_db: -12.0,
                peak_hold_db: -10.0,
                clipping: false,
            },
            spectrum: Spectrum {
                levels_db: vec![-20.0; centers_hz.len()],
                centers_hz,
            },
            state: StreamState::Running,
            zero_cause: None,
            dropped_frames: 0,
        }
    }

    fn live(readings: Vec<LiveReading>) -> App {
        let mut app = ready();
        press(&mut app, '2');
        app.on_event(EngineEvent::Live(readings));
        app
    }

    fn show(readings: Vec<LiveReading>, width: u16, height: u16) -> String {
        render(&live(readings), width, height).join("\n")
    }

    /// Without borders and line breaks.
    fn words(text: &str) -> String {
        let text = text.replace('│', " ");
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn one_two_and_four_mics_share_the_screen() {
        for (width, height) in [(80, 24), (120, 40)] {
            for names in [&["A"][..], &["A", "B"], &["A", "B", "C", "D"]] {
                let mics = names.iter().map(|n| reading(n, 48_000)).collect();
                let text = show(mics, width, height);
                for name in names {
                    let title = format!("┌ {name}  USB  48000 Hz  running ─");
                    assert!(text.contains(&title), "{text}");
                }
                assert_eq!(text.matches("-20.0 dB  peak  -12.0").count(), names.len());
                assert_eq!(text.matches("10k").count(), names.len(), "{text}");
            }
        }
    }

    #[test]
    fn small_panels_keep_the_meter_only() {
        let mics = ["A", "B", "C", "D"].map(|n| reading(n, 48_000));
        let text = show(mics.to_vec(), 60, 16);
        assert_eq!(text.matches("dB  peak").count(), 4, "{text}");
        assert!(!text.contains("10k"), "{text}");
    }

    #[test]
    fn before_the_first_reading() {
        assert!(show(vec![], 80, 24).contains("Opening…"));
    }

    #[test]
    fn clipping_shows_on_its_own_mic() {
        let mut loud = reading("Loud", 48_000);
        loud.level.clipping = true;
        let text = show(vec![reading("Fine", 48_000), loud], 80, 24);
        let (fine, loud) = text.split_at(text.find("Loud").unwrap());
        assert!(!fine.contains("CLIP") && loud.contains("CLIP"), "{text}");
    }

    #[test]
    fn a_lost_mic_says_so_and_the_other_goes_on() {
        let mut lost = reading("Gone", 48_000);
        lost.state = StreamState::Lost;
        for (width, height) in [(80, 24), (60, 16)] {
            let text = show(vec![lost.clone(), reading("Here", 48_000)], width, height);
            assert_eq!(text.matches("UNPLUGGED").count(), 2, "{text}");
            // Only the other mic has a spectrum.
            assert_eq!(text.matches("10k").count(), 1, "{text}");
        }
        lost.state = StreamState::Invalidated;
        assert!(show(vec![lost], 80, 24).contains("RATE CHANGED"));
    }

    #[test]
    fn every_kind_of_silence_is_explained() {
        for cause in [
            ZeroCause::PermissionDenied,
            ZeroCause::VirtualIdle,
            ZeroCause::MutedOrHardware,
        ] {
            let mut silent = reading("Silent", 48_000);
            silent.zero_cause = Some(cause);
            let message = permission::zero_message(cause);
            let text = show(vec![silent.clone()], 80, 24);
            assert!(words(&text).contains(message), "{text}");
            assert!(!text.contains("10k"), "{text}");

            // Four in a small window leave one row each.
            let text = show(vec![silent; 4], 60, 16);
            assert_eq!(text.matches(&message[..30]).count(), 4, "{text}");
        }
    }

    #[test]
    fn dropped_audio_is_counted_next_to_the_spectrum() {
        let mut r = reading("A", 48_000);
        r.dropped_frames = 480;
        let text = show(vec![r], 80, 24);
        assert!(
            text.contains("DROPPED 480 frames") && text.contains("10k"),
            "{text}"
        );
    }

    #[test]
    fn a_16_khz_mic_ends_early_next_to_a_48_khz_one() {
        let lines = render(
            &live(vec![reading("Wide", 48_000), reading("Narrow", 16_000)]),
            80,
            24,
        );
        let ends: Vec<usize> = lines
            .iter()
            .enumerate()
            // The row above each row of labels.
            .filter(|(_, line)| line.contains("10k"))
            .map(|(y, _)| lines[y - 1].matches('█').count())
            .collect();
        assert_eq!(ends, [27 * 2, 22 * 2]);
    }

    #[test]
    fn long_names_give_way_to_the_state() {
        let mut r = reading(&"Very long name ".repeat(9), 48_000);
        r.state = StreamState::Lost;
        r.dropped_frames = 123_456;
        let title = &render(&live(vec![r]), 60, 16)[1];
        assert!(
            title.contains('…') && title.contains("UNPLUGGED"),
            "{title}"
        );
        assert!(title.contains("DROPPED 123456 frames"), "{title}");
    }

    #[test]
    fn the_hint_comes_after_5_quiet_seconds() {
        let mut quiet = reading("Quiet", 48_000);
        quiet.level.rms_db = -50.1;
        let both = || EngineEvent::Live(vec![reading("Fine", 48_000), quiet.clone()]);
        let mut app = live(vec![]);
        let hints = |app: &App| {
            let text = render(app, 80, 24).join("\n");
            text.matches("very quiet: move closer").count()
        };
        // 25 events a second.
        (0..124).for_each(|_| drop(app.on_event(both())));
        assert_eq!(hints(&app), 0);
        app.on_event(both());
        assert_eq!(hints(&app), 1);
        app.on_event(EngineEvent::Live(vec![reading("Quiet", 48_000); 2]));
        assert_eq!(hints(&app), 0);

        // A silent mic has its own message.
        quiet.zero_cause = Some(ZeroCause::MutedOrHardware);
        (0..200).for_each(|_| drop(app.on_event(EngineEvent::Live(vec![quiet.clone()]))));
        assert_eq!(hints(&app), 0);
    }
}
