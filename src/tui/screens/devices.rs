//! Choosing mics.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::Line;
use ratatui::widgets::{Block, Cell, Paragraph, Row, Table, TableState, Wrap};

use crate::devices::visible;
use crate::permission;
use crate::tui::{app::App, clip, theme, wrap};
use crate::types::{MicId, MicInfo};

/// More panels than this cannot be read on the Live screen.
pub const MAX_SELECTED: usize = 4;

pub const BLUETOOTH_NOTE: &str = "Bluetooth: call quality while the mic is on";

/// The list of mics. The selection and the cursor follow the mic, not the row, so they survive a
/// refresh.
#[derive(Clone, Debug, Default)]
pub struct DevicesState {
    /// All mics, or `None` before the first list has arrived.
    mics: Option<Vec<MicInfo>>,
    show_virtual: bool,
    selected: Vec<MicId>,
    cursor: Option<MicId>,
}

impl DevicesState {
    /// The mics on screen.
    pub fn rows(&self) -> Vec<MicInfo> {
        visible(self.mics.as_deref().unwrap_or_default(), self.show_virtual)
    }

    fn hidden(&self) -> usize {
        self.mics.as_ref().map_or(0, Vec::len) - self.rows().len()
    }

    pub fn is_selected(&self, id: &MicId) -> bool {
        self.selected.contains(id)
    }

    fn cursor_row(&self) -> Option<usize> {
        let cursor = self.cursor.as_ref()?;
        self.rows().iter().position(|m| m.id == *cursor)
    }

    /// Takes a new list. The default mic starts selected.
    pub fn set_mics(&mut self, mics: Vec<MicInfo>) {
        let is_first = self.mics.is_none();
        let row = self.cursor_row();
        self.mics = Some(mics);
        self.keep_to_rows(row);
        if is_first {
            let default = self.rows().into_iter().find(|m| m.is_default);
            self.selected.extend(default.map(|m| m.id));
        }
    }

    /// Shows or hides virtual inputs. Hiding also unselects them, so nothing invisible is recorded.
    pub fn toggle_virtual(&mut self) {
        let row = self.cursor_row();
        self.show_virtual = !self.show_virtual;
        self.keep_to_rows(row);
    }

    /// Drops what is no longer on screen. The cursor stays near its old row.
    fn keep_to_rows(&mut self, old_row: Option<usize>) {
        let rows = self.rows();
        self.selected.retain(|id| rows.iter().any(|m| m.id == *id));
        if self.cursor_row().is_none() {
            let row = old_row.unwrap_or(0).min(rows.len().saturating_sub(1));
            self.cursor = rows.get(row).map(|m| m.id.clone());
        }
    }

    pub fn move_cursor(&mut self, down: bool) {
        let rows = self.rows();
        let Some(row) = self.cursor_row() else {
            return;
        };
        let row = match down {
            true => (row + 1).min(rows.len() - 1),
            false => row.saturating_sub(1),
        };
        self.cursor = Some(rows[row].id.clone());
    }

    /// Returns false when too many mics are selected already.
    pub fn toggle_selected(&mut self) -> bool {
        let Some(id) = self.cursor.clone() else {
            return true;
        };
        if self.is_selected(&id) {
            self.selected.retain(|s| *s != id);
        } else if self.selected.len() < MAX_SELECTED {
            self.selected.push(id);
        } else {
            return false;
        }
        true
    }

    /// The mics of an earlier test that are connected now, with their present rates.
    pub fn connected<'a>(&self, wanted: impl Iterator<Item = &'a MicId>) -> Vec<MicInfo> {
        let mics = self.mics.as_deref().unwrap_or_default();
        let find = |id: &MicId| mics.iter().find(|m| m.id == *id).cloned();
        wanted.filter_map(find).collect()
    }

    /// The selected mics from top to bottom, or the one under the cursor if none is selected.
    pub fn chosen(&self) -> Vec<MicInfo> {
        let is_chosen = |m: &MicInfo| match self.selected.is_empty() {
            true => self.cursor.as_ref() == Some(&m.id),
            false => self.is_selected(&m.id),
        };
        self.rows().into_iter().filter(is_chosen).collect()
    }
}

pub fn draw(app: &App, frame: &mut Frame, area: Rect) {
    let mut list_area = area;
    if permission::check(app.permission).is_err() {
        let lines = wrap(permission::DENIED_MESSAGE, area.width.saturating_sub(2));
        let height = lines.len() as u16 + 2;
        let block = Block::bordered().title(" No microphone access ");
        let banner = Paragraph::new(lines).style(theme::PROBLEM).block(block);
        let [top, rest] =
            Layout::vertical([Constraint::Length(height), Constraint::Fill(1)]).areas(area);
        frame.render_widget(banner, top);
        list_area = rest;
    }

    let state = &app.devices;
    let title = match state.hidden() {
        0 => " Microphones ".into(),
        1 => " Microphones (1 virtual input hidden) ".into(),
        n => format!(" Microphones ({n} virtual inputs hidden) "),
    };
    let mut block = Block::bordered().title(title).title_style(theme::TITLE);
    let rows = state.rows();
    if rows.iter().any(MicInfo::is_bluetooth) {
        let note = Line::styled(format!(" {BLUETOOTH_NOTE} "), theme::MESSAGE);
        block = block.title_bottom(note);
    }
    if rows.is_empty() {
        let text = match (&state.mics, state.hidden()) {
            (None, _) => "Looking for microphones…",
            (_, 0) => "No microphones found. Connect one and press r to look again.",
            _ => {
                "No microphones found. Connect one and press r to look again, or press v to show \
                 virtual inputs."
            }
        };
        let text = Paragraph::new(text).wrap(Wrap { trim: true }).block(block);
        frame.render_widget(text, list_area);
        return;
    }

    const MARKER: &str = "> ";
    // Selection box, type, rate, channels and default marker.
    const FIXED: [u16; 5] = [3, 10, 8, 8, 7];
    let taken = FIXED.iter().sum::<u16>() + FIXED.len() as u16 + MARKER.len() as u16 + 2;
    let name_width = list_area.width.saturating_sub(taken);
    let [select, kind, rate, channels, default] = FIXED;
    let widths = [select, name_width, kind, rate, channels, default].map(Constraint::Length);
    let table = Table::new(
        rows.iter().map(|m| {
            Row::new([
                if state.is_selected(&m.id) {
                    "[x]"
                } else {
                    "[ ]"
                }
                .into(),
                clip(&m.name, name_width as usize),
                m.transport.label().into(),
                format!("{:>8}", format!("{} Hz", m.sample_rate)),
                m.channels_label(),
                if m.is_default { "default" } else { "" }.into(),
            ])
        }),
        widths,
    )
    .header(
        Row::new([
            Cell::new(""),
            Cell::new("Name"),
            Cell::new("Type"),
            Cell::new(Line::from("Rate").right_aligned()),
            Cell::new("Channels"),
            Cell::new(""),
        ])
        .style(theme::DIMMED),
    )
    .highlight_symbol(MARKER)
    .row_highlight_style(theme::CURSOR)
    .block(block);
    let mut position = TableState::default().with_selected(state.cursor_row());
    frame.render_stateful_widget(table, list_area, &mut position);
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::devices::tests::mic;
    use crate::engine::EngineEvent;
    use crate::tui::app::tests::press;
    use crate::tui::tests::render;
    use crate::types::{PermissionStatus, Transport};

    /// What this Mac has.
    pub(crate) fn desk() -> Vec<MicInfo> {
        vec![
            MicInfo {
                is_default: true,
                ..mic("mac", "MacBook Air Microphone", Transport::BuiltIn)
            },
            mic("usb", "USB2.0 Device", Transport::Usb),
            mic("teams", "Microsoft Teams Audio", Transport::Virtual),
            MicInfo {
                sample_rate: 44_100,
                channels: 2,
                ..mic("rec", "Speaker Audio Recorder", Transport::Virtual)
            },
        ]
    }

    #[test]
    fn bluetooth_mics_come_with_a_note() {
        let show = |mics| {
            render(&app(mics), 80, 24)
                .join("\n")
                .contains(BLUETOOTH_NOTE)
        };
        assert!(!show(desk()));
        assert!(show(
            [desk(), vec![mic("h", "AirPods", Transport::Bluetooth)]].concat()
        ));
    }

    fn state(mics: Vec<MicInfo>) -> DevicesState {
        let mut state = DevicesState::default();
        state.set_mics(mics);
        state
    }

    fn chosen(state: &DevicesState) -> Vec<String> {
        state.chosen().into_iter().map(|m| m.id.0).collect()
    }

    fn app(mics: Vec<MicInfo>) -> App {
        let mut app = App::new();
        app.on_event(EngineEvent::Devices(mics));
        app
    }

    #[test]
    fn the_default_mic_starts_selected_but_only_the_first_time() {
        let mut s = state(desk());
        assert_eq!(chosen(&s), ["mac"]);
        s.toggle_selected();
        s.move_cursor(true);
        s.set_mics(desk());
        assert_eq!(s.selected, []);
        // With nothing selected, the cursor decides.
        assert_eq!(chosen(&s), ["usb"]);
    }

    #[test]
    fn a_hidden_default_is_not_selected() {
        let mut mics = desk();
        mics[0].is_default = false;
        mics[2].is_default = true;
        let s = state(mics);
        assert_eq!((s.selected.len(), chosen(&s)), (0, vec!["mac".into()]));
    }

    #[test]
    fn selection_and_cursor_survive_a_refresh_in_another_order() {
        let mut s = state(desk());
        s.move_cursor(true);
        s.toggle_selected();
        let mut mics = desk();
        mics.reverse();
        mics.insert(0, mic("new", "New", Transport::Usb));
        s.set_mics(mics);
        assert_eq!(chosen(&s), ["usb", "mac"]);
        assert_eq!(s.cursor, Some(MicId("usb".into())));
    }

    #[test]
    fn a_vanished_mic_is_unselected_and_the_cursor_stays_close() {
        let mut s = state(desk());
        s.move_cursor(true);
        s.toggle_selected();
        s.set_mics(desk()[..1].to_vec());
        assert_eq!(chosen(&s), ["mac"]);
        assert_eq!(s.cursor, Some(MicId("mac".into())));
        // Coming back does not select it again.
        s.set_mics(desk());
        assert_eq!(chosen(&s), ["mac"]);
        s.set_mics(vec![]);
        assert_eq!((s.cursor.clone(), chosen(&s).len()), (None, 0));
        s.move_cursor(true);
        assert!(s.toggle_selected());
        s.set_mics(desk());
        assert_eq!(s.cursor, Some(MicId("mac".into())));
    }

    #[test]
    fn hiding_virtual_inputs_unselects_them() {
        let mut s = state(desk());
        assert_eq!((s.rows().len(), s.hidden()), (2, 2));
        s.toggle_virtual();
        assert_eq!((s.rows().len(), s.hidden()), (4, 0));
        (0..9).for_each(|_| s.move_cursor(true));
        s.toggle_selected();
        assert_eq!(chosen(&s), ["mac", "rec"]);
        s.toggle_virtual();
        assert_eq!(chosen(&s), ["mac"]);
        assert_eq!(s.cursor, Some(MicId("usb".into())));
        s.toggle_virtual();
        assert_eq!(chosen(&s), ["mac"]);
    }

    #[test]
    fn at_most_four_can_be_selected() {
        let mics = (0..6).map(|i| mic(&i.to_string(), "Mic", Transport::Usb));
        let mut s = state(mics.collect());
        for _ in 0..4 {
            assert!(s.toggle_selected());
            s.move_cursor(true);
        }
        assert!(!s.toggle_selected());
        assert_eq!(chosen(&s), ["0", "1", "2", "3"]);
        s.move_cursor(false);
        assert!(s.toggle_selected());
        assert_eq!(chosen(&s), ["0", "1", "2"]);
    }

    #[test]
    fn the_list_on_screen() {
        let mut app = app(desk());
        let lines = render(&app, 80, 24);
        let show = lines.join("\n");
        assert!(lines[1].contains("Microphones (2 virtual inputs hidden)"));
        assert!(
            lines[3].contains("> [x] MacBook Air Microphone") && lines[3].contains("Built-in"),
            "{show}"
        );
        assert!(lines[3].contains("48000 Hz mono     default"), "{show}");
        assert!(lines[4].contains("  [ ] USB2.0 Device"), "{show}");
        assert!(!show.contains("Teams"), "{show}");

        press(&mut app, 'v');
        press(&mut app, 'j');
        let show = render(&app, 80, 24).join("\n");
        assert!(show.contains(" Microphones ─"), "{show}");
        assert!(show.contains("> [ ] USB2.0 Device"), "{show}");
        assert!(show.contains("Microsoft Teams Audio"), "{show}");
        assert!(show.contains("44100 Hz stereo"), "{show}");
    }

    #[test]
    fn empty_lists_say_what_to_do() {
        assert!(
            render(&App::new(), 80, 24)
                .join("\n")
                .contains("Looking for microphones…")
        );
        let show = render(&app(vec![]), 80, 24).join("\n");
        assert!(show.contains("press r to look again."), "{show}");
        let show = render(&app(desk()[2..].to_vec()), 80, 24).join("\n");
        assert!(
            show.contains("press r") && show.contains("press v"),
            "{show}"
        );
    }

    #[test]
    fn denied_permission_shows_a_banner_and_the_list() {
        for status in [PermissionStatus::Denied, PermissionStatus::Restricted] {
            let mut app = app(desk());
            app.on_event(EngineEvent::Permission(status));
            for (width, height) in [(80, 24), (60, 16)] {
                let show = render(&app, width, height).join("\n");
                assert!(show.contains("No microphone access"), "{show}");
                let words = show.replace('│', " ");
                let words: Vec<&str> = words.split_whitespace().collect();
                assert!(
                    words.join(" ").contains(permission::DENIED_MESSAGE),
                    "{show}"
                );
                assert!(show.contains("USB2.0 Device"), "{show}");
            }
            app.on_event(EngineEvent::Permission(PermissionStatus::Authorized));
            assert!(
                !render(&app, 80, 24)
                    .join("\n")
                    .contains("No microphone access")
            );
        }
    }

    #[test]
    fn long_names_are_clipped_and_other_columns_stay() {
        let name = "Røde Wireless GO II Transmitter with a very long name マイク";
        let app = app(vec![mic("a", name, Transport::Bluetooth)]);
        for width in [60, 80, 120] {
            let line = &render(&app, width, 24)[3];
            let clipped = width < 120;
            assert_eq!(line.contains('…'), clipped, "{line}");
            assert!(line.contains("Bluetooth  48000 Hz mono"), "{line}");
        }
    }

    #[test]
    fn a_long_list_scrolls_with_the_cursor() {
        let mics = (0..40).map(|i| mic(&i.to_string(), &format!("Mic {i}"), Transport::Usb));
        let mut app = app(mics.collect());
        (0..30).for_each(|_| drop(press(&mut app, 'j')));
        let show = render(&app, 60, 16).join("\n");
        assert!(show.contains("> [ ] Mic 30"), "{show}");
    }
}
