//! Earlier tests, to look at again or delete.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::Line;
use ratatui::widgets::{Cell, Row, Table, TableState};

use crate::history::{Listing, SessionSummary};
use crate::tui::app::App;
use crate::tui::{clip, theme};

const DATE_WIDTH: u16 = 16;
const SCORE_WIDTH: u16 = 5;
const SIZE_WIDTH: u16 = 8;

#[derive(Clone, Debug, Default)]
pub struct HistoryState {
    pub listing: Listing,
    pub cursor: usize,
    /// `d` was pressed and `y` would delete the chosen session.
    pub is_confirming: bool,
}

impl HistoryState {
    pub fn chosen(&self) -> Option<&SessionSummary> {
        self.listing.sessions.get(self.cursor)
    }

    pub fn move_cursor(&mut self, down: bool) {
        self.cursor = match down {
            true => self.cursor + 1,
            false => self.cursor.saturating_sub(1),
        };
        self.stay_inside();
    }

    /// The cursor stays where it is, so after deleting it is on the next one.
    pub fn set_listing(&mut self, listing: Listing) {
        self.listing = listing;
        self.stay_inside();
    }

    fn stay_inside(&mut self) {
        let last = self.listing.sessions.len().saturating_sub(1);
        self.cursor = self.cursor.min(last);
    }
}

pub fn draw(app: &App, frame: &mut Frame, area: Rect) {
    let history = &app.history;
    let Listing { sessions, skipped } = &history.listing;
    let note = match (history.is_confirming, history.chosen(), skipped) {
        (true, Some(session), _) => {
            let date = date(session.created_unix, TimeZone::system());
            let text = format!("Delete the test of {date} and its recordings? Press y to delete.");
            Line::styled(clip(&text, area.width.into()), theme::PROBLEM)
        }
        (_, _, 0) => Line::default(),
        (_, _, 1) => Line::styled("1 folder is not a readable test, left alone", theme::DIMMED),
        (_, _, n) => {
            let text = format!("{n} folders are not readable tests, left alone");
            Line::styled(text, theme::DIMMED)
        }
    };
    let [list, bottom] = Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(area);
    frame.render_widget(note, bottom);
    if sessions.is_empty() {
        frame.render_widget("No saved tests yet. Press 3 to run one.", list);
        return;
    }

    // The marker and an empty cell between columns.
    let fixed = DATE_WIDTH + SCORE_WIDTH + SIZE_WIDTH + 2 + 4;
    let names = area.width.saturating_sub(fixed);
    let pick_width = names * 2 / 5;
    let mics_width = names - pick_width;
    let widths = [DATE_WIDTH, mics_width, pick_width, SCORE_WIDTH, SIZE_WIDTH];
    let right = |text: String| Cell::new(Line::from(text).right_aligned());
    let rows = sessions.iter().map(|s| {
        Row::new([
            Cell::new(date(s.created_unix, TimeZone::system())),
            Cell::new(clip(&s.mic_names.join(", "), mics_width.into())),
            Cell::new(clip(
                s.pick_name.as_deref().unwrap_or("–"),
                pick_width.into(),
            )),
            right(
                s.top_score
                    .map_or("–".into(), |score| format!("{score:.0}")),
            ),
            right(megabytes(s.bytes)),
        ])
    });
    let header = Row::new([
        Cell::new("Date"),
        Cell::new("Mics"),
        Cell::new("Suggested"),
        right("Score".into()),
        right("Size".into()),
    ]);
    let table = Table::new(rows, widths.map(Constraint::Length))
        .column_spacing(1)
        .header(header.style(theme::DIMMED))
        .highlight_symbol("▶ ")
        .row_highlight_style(theme::CURSOR);
    let mut position = TableState::default().with_selected(history.cursor);
    frame.render_stateful_widget(table, list, &mut position);
}

fn date(unix: i64, zone: TimeZone) -> String {
    let time = Timestamp::from_second(unix).map(|t| t.to_zoned_datetime(zone));
    time.map_or("unknown".into(), |t| {
        t.strftime("%Y-%m-%d %H:%M").to_string()
    })
}

fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1e6)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::tui::app::Screen;
    use crate::tui::app::tests::{press, ready};
    use crate::tui::tests::render;

    /// On the History screen with this many tests, a day apart.
    pub(crate) fn with_history(count: i64) -> App {
        let sessions = (0..count).map(|i| SessionSummary {
            id: format!("{}", 1_000 - i),
            created_unix: 1_798_030_800 - i * 86_400,
            mic_names: vec!["MacBook Air Microphone".into(), format!("Mic {i}")],
            pick_name: (i != 1).then(|| format!("Mic {i}")),
            top_score: (i != 1).then_some(87.4),
            bytes: 22_460_000,
        });
        let mut app = ready();
        press(&mut app, '6');
        app.on_history(Ok(Listing {
            sessions: sessions.collect(),
            skipped: 0,
        }));
        app
    }

    #[test]
    fn an_empty_history_says_what_to_do() {
        let mut app = with_history(0);
        for (width, height) in [(80, 24), (120, 40), (60, 16)] {
            let text = render(&app, width, height).join("\n");
            assert!(
                text.contains("No saved tests yet. Press 3 to run one."),
                "{text}"
            );
        }
        app.history.listing.skipped = 2;
        let text = render(&app, 80, 24).join("\n");
        assert!(
            text.contains("2 folders are not readable tests, left alone"),
            "{text}"
        );
    }

    #[test]
    fn every_column_is_there() {
        let app = with_history(2);
        assert_eq!(app.screen, Screen::History);
        for (width, height) in [(80, 24), (120, 40), (60, 16)] {
            let lines = render(&app, width, height);
            assert!(lines[2].starts_with("▶ 2026-12-"), "{}", lines[2]);
            assert!(lines[2].contains("MacBook") && lines[2].contains(" Mic 0 "));
            assert!(lines[2].ends_with(" 87  22.5 MB"), "{}", lines[2]);
            assert!(lines[3].contains(" –") && lines[3].ends_with(" –  22.5 MB"));
        }
    }

    #[test]
    fn a_long_history_scrolls() {
        let mut app = with_history(100);
        let shows = |app: &App, name: &str| {
            let lines = render(app, 80, 24);
            lines.iter().any(|l| l.contains(&format!(" {name} ")))
        };
        assert!(shows(&app, "Mic 0") && !shows(&app, "Mic 99"));
        (0..150).for_each(|_| {
            press(&mut app, 'j');
        });
        assert_eq!(app.history.cursor, 99);
        assert!(!shows(&app, "Mic 0") && shows(&app, "Mic 99"));
        // The last one was deleted.
        let mut listing = app.history.listing.clone();
        listing.sessions.pop();
        app.on_history(Ok(listing));
        assert_eq!(app.history.cursor, 98);
    }

    #[test]
    fn deleting_asks_first_and_names_the_test() {
        let mut app = with_history(3);
        press(&mut app, 'j');
        press(&mut app, 'd');
        let day = date(
            app.history.chosen().unwrap().created_unix,
            TimeZone::system(),
        );
        for (width, height) in [(80, 24), (120, 40), (60, 16)] {
            let text = render(&app, width, height).join("\n");
            assert!(
                text.contains(&format!("Delete the test of {day}")),
                "{text}"
            );
        }
        assert!(
            render(&app, 80, 24)
                .join("\n")
                .contains("Press y to delete.")
        );
        press(&mut app, 'x');
        assert!(!render(&app, 80, 24).join("\n").contains("Delete the test"));
    }

    #[test]
    fn dates_are_local() {
        let date = |zone| date(1_798_030_800, zone);
        assert_eq!(date(TimeZone::UTC), "2026-12-23 13:00");
        let india = jiff::tz::offset(5).to_time_zone();
        assert_eq!(date(india), "2026-12-23 18:00");
    }
}
