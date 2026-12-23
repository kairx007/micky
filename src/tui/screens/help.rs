//! The help overlay: the keys in `KEYS` that work now. All of them would not fit a small window.

use ratatui::Frame;
use ratatui::layout::{Constraint, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};

use crate::tui::app::{KEYS, Screen};
use crate::tui::theme;

pub fn draw(screen: Screen, frame: &mut Frame, area: Rect) {
    let lines = lines(screen);
    let widest = lines.iter().map(Line::width).max().unwrap_or(0);
    let area = area.centered(
        Constraint::Length(widest as u16 + 4),
        Constraint::Length(lines.len() as u16 + 2),
    );
    let block = Block::bordered()
        .title(" Help ")
        .title_style(theme::TITLE)
        .padding(ratatui::widgets::Padding::horizontal(1));
    frame.render_widget(Clear, area);
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

fn lines(current: Screen) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for place in [None, Some(current)] {
        let mut keys = KEYS
            .iter()
            .filter(|(screen, ..)| *screen == place)
            .peekable();
        if keys.peek().is_none() {
            continue;
        }
        let heading = place.map_or("Everywhere", Screen::name);
        lines.push(Line::styled(heading, theme::TITLE));
        lines.extend(keys.map(|(_, key, what)| {
            Line::from(vec![
                Span::styled(format!("  {key:<9}"), theme::KEY),
                Span::raw(*what),
            ])
        }));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_lists_exactly_the_keys_that_work_on_each_screen() {
        for screen in Screen::ALL {
            let keys = KEYS
                .iter()
                .filter(|(place, ..)| place.is_none_or(|s| s == screen));
            let want: Vec<String> = keys
                .map(|(_, key, what)| format!("  {key:<9}{what}"))
                .collect();
            let shown = lines(screen)
                .iter()
                .map(Line::to_string)
                .collect::<Vec<_>>();
            let shown: Vec<&String> = shown.iter().filter(|l| l.starts_with(' ')).collect();
            assert_eq!(shown, want.iter().collect::<Vec<_>>());
        }
    }
}
