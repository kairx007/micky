//! Colours and symbols. Only the 16 named terminal colours, so micky follows the user's theme, and
//! never a colour without a word or symbol that says the same.

use ratatui::style::{Color, Modifier, Style};

pub const APP_NAME: Style = Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD);
pub const TAB: Style = Style::new();
pub const TAB_CURRENT: Style = Style::new().add_modifier(Modifier::REVERSED);
pub const DIMMED: Style = Style::new().fg(Color::DarkGray);
pub const KEY: Style = Style::new().fg(Color::Cyan);
pub const TITLE: Style = Style::new().add_modifier(Modifier::BOLD);
pub const CURSOR: Style = Style::new().add_modifier(Modifier::REVERSED);
pub const PROBLEM: Style = Style::new().fg(Color::Red);
pub const LEVEL_GOOD: Style = Style::new().fg(Color::Green);
pub const LEVEL_HIGH: Style = Style::new().fg(Color::Yellow);
pub const LEVEL_TOO_HIGH: Style = Style::new().fg(Color::Red);
pub const CLIP: Style = Style::new()
    .fg(Color::Red)
    .add_modifier(Modifier::BOLD.union(Modifier::REVERSED));
pub const SPECTRUM: Style = Style::new().fg(Color::Cyan);
pub const BEST: Style = Style::new().add_modifier(Modifier::BOLD);
/// One per mic on the Compare screen, with a symbol that says the same.
pub const MICS: [Style; 4] = [
    Style::new().fg(Color::Green),
    Style::new().fg(Color::Magenta),
    Style::new().fg(Color::Yellow),
    Style::new().fg(Color::Blue),
];
pub const MIC_SYMBOLS: [char; 4] = ['●', '▲', '■', '◆'];
pub const PROGRESS: Style = Style::new().fg(Color::Cyan);
pub const MESSAGE: Style = Style::new().fg(Color::Yellow);

pub const ELLIPSIS: char = '…';
