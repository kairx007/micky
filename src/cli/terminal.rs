//! Stopping by key or signal, and showing progress, while a command runs in a terminal.

use std::io::{IsTerminal, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::crossterm::terminal;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::flag;

use crate::error::Result;

const POLL: Duration = Duration::from_millis(20);

/// Watches for the wish to stop. In a terminal it reads keys, and `Ctrl-C` is one of them.
/// Dropping it gives the terminal back.
pub struct Controls {
    reads_keys: bool,
    stop: Arc<AtomicBool>,
}

impl Controls {
    pub fn new() -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        for signal in [SIGINT, SIGTERM, SIGHUP] {
            // The first signal lets the files be finished, a second one ends micky at once.
            flag::register_conditional_shutdown(signal, 1, stop.clone())?;
            flag::register(signal, stop.clone())?;
        }
        let reads_keys = std::io::stdin().is_terminal();
        if reads_keys {
            terminal::enable_raw_mode()?;
        }
        Ok(Controls { reads_keys, stop })
    }

    /// Waits 20 ms. Returns true when it is time to stop.
    pub fn wait(&mut self) -> bool {
        let end = Instant::now() + POLL;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if self.stop.load(Ordering::Relaxed) {
                return true;
            }
            if left.is_zero() {
                return false;
            }
            if !self.reads_keys {
                std::thread::sleep(left);
                continue;
            }
            match event::poll(left).and_then(|ready| ready.then(event::read).transpose()) {
                Ok(Some(Event::Key(key))) if stops(key) => return true,
                Ok(_) => {}
                // The terminal is gone, so nobody can press a key any more.
                Err(_) => return true,
            }
        }
    }
}

impl Drop for Controls {
    fn drop(&mut self) {
        if self.reads_keys {
            let _ = terminal::disable_raw_mode();
        }
    }
}

fn stops(key: KeyEvent) -> bool {
    let is_ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    key.is_press()
        && match key.code {
            KeyCode::Char('c' | 'd') => is_ctrl,
            KeyCode::Enter | KeyCode::Esc | KeyCode::Char('q') => true,
            _ => false,
        }
}

/// Messages and one line of progress that keeps changing. While keys are read, a line feed alone
/// would not go back to the first column, so every line ends in both.
pub struct Progress<'a> {
    out: &'a mut dyn Write,
    /// Whether anybody can see a line change. Otherwise there are only messages.
    is_live: bool,
    has_line: bool,
}

impl<'a> Progress<'a> {
    pub fn new(out: &'a mut dyn Write, is_live: bool) -> Self {
        Progress {
            out,
            is_live,
            has_line: false,
        }
    }

    /// Problems with writing progress are no reason to lose a recording.
    pub fn message(&mut self, text: &str) {
        self.clear();
        let end = if self.is_live { "\r\n" } else { "\n" };
        for line in text.lines() {
            let _ = write!(self.out, "{line}{end}");
        }
        let _ = self.out.flush();
    }

    pub fn line(&mut self, text: &str) {
        if !self.is_live {
            return;
        }
        let width = terminal::size().map_or(80, |(width, _)| width);
        // A full line would wrap, and then it could not be replaced.
        let text = crate::tui::clip(text, usize::from(width.max(20)) - 1);
        let _ = write!(self.out, "\r{text}\x1b[K");
        let _ = self.out.flush();
        self.has_line = true;
    }

    pub fn clear(&mut self) {
        if std::mem::take(&mut self.has_line) {
            let _ = write!(self.out, "\r\x1b[K");
            let _ = self.out.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_promised_keys_stop() {
        let key = |code, modifiers| stops(KeyEvent::new(code, modifiers));
        for code in [KeyCode::Enter, KeyCode::Esc, KeyCode::Char('q')] {
            assert!(key(code, KeyModifiers::NONE));
        }
        assert!(key(KeyCode::Char('c'), KeyModifiers::CONTROL));
        for code in [KeyCode::Char('c'), KeyCode::Char(' '), KeyCode::Up] {
            assert!(!key(code, KeyModifiers::NONE));
        }
    }

    #[test]
    fn progress_is_one_line_and_only_where_it_can_change() {
        let show = |is_live| {
            let mut out = Vec::new();
            let mut progress = Progress::new(&mut out, is_live);
            progress.line("0:01");
            progress.line("0:02");
            progress.message("a\nb");
            progress.clear();
            String::from_utf8(out).unwrap()
        };
        let live = "\r0:01\x1b[K\r0:02\x1b[K\r\x1b[Ka\r\nb\r\n";
        assert_eq!(
            (show(true).as_str(), show(false).as_str()),
            (live, "a\nb\n")
        );
    }
}
