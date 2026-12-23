//! The help overlay: every key in `KEYS`, by screen.

use ratatui::Frame;
use ratatui::layout::{Constraint, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};

use crate::tui::app::{KEYS, Screen};
use crate::tui::theme;

pub fn draw(frame: &mut Frame, area: Rect) {
    let lines = lines();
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

fn lines() -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let places = [None].into_iter().chain(Screen::ALL.map(Some));
    for place in places {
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
    fn help_lists_exactly_the_keys_in_the_table() {
        let headings: Vec<&str> = ["Everywhere"]
            .into_iter()
            .chain(Screen::ALL.map(Screen::name))
            .collect();
        let text: Vec<String> = lines().iter().map(Line::to_string).collect();
        let mut shown: Vec<&str> = text
            .iter()
            .filter(|line| !headings.contains(&line.as_str()))
            .map(|line| line.trim())
            .collect();
        for (_, key, what) in KEYS {
            let row = format!("{key:<9}{what}");
            let at = shown.iter().position(|line| *line == row);
            shown.remove(at.unwrap_or_else(|| panic!("{row} is not in {text:?}")));
        }
        assert!(shown.is_empty(), "{shown:?}");
    }
}
