//! The level meter and the spectrum.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;

use crate::dsp::spectrum::centers;
use crate::tui::theme;
use crate::types::{LevelReading, Spectrum};

const METER_DB: (f32, f32) = (-60.0, 0.0);
const METER_YELLOW_DB: f32 = -18.0;
const METER_RED_DB: f32 = -6.0;
const SPECTRUM_DB: (f32, f32) = (-90.0, -20.0);

/// Filled from the left, by eighths of a cell.
const ACROSS: [&str; 9] = [" ", "▏", "▎", "▍", "▌", "▋", "▊", "▉", "█"];
/// Filled from the bottom, by eighths of a cell.
const UP: [&str; 9] = [" ", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];

pub const BIG_ROWS: u16 = 5;

/// A number that can be read from across a desk.
pub fn big_number(n: u32) -> Vec<Line<'static>> {
    const DIGITS: [[&str; BIG_ROWS as usize]; 10] = [
        ["███", "█ █", "█ █", "█ █", "███"],
        ["  █", "  █", "  █", "  █", "  █"],
        ["███", "  █", "███", "█  ", "███"],
        ["███", "  █", "███", "  █", "███"],
        ["█ █", "█ █", "███", "  █", "  █"],
        ["███", "█  ", "███", "  █", "███"],
        ["███", "█  ", "███", "█ █", "███"],
        ["███", "  █", "  █", "  █", "  █"],
        ["███", "█ █", "███", "█ █", "███"],
        ["███", "█ █", "███", "  █", "███"],
    ];
    // Every cell doubled, because cells are about twice as high as they are wide.
    let digits: Vec<usize> = n
        .to_string()
        .bytes()
        .map(|b| usize::from(b - b'0'))
        .collect();
    let row = |y: usize| {
        let parts: Vec<&str> = digits.iter().map(|d| DIGITS[*d][y]).collect();
        let row = parts.join(" ");
        Line::from(row.chars().flat_map(|c| [c, c]).collect::<String>())
    };
    (0..usize::from(BIG_ROWS)).map(row).collect()
}

/// Where a level lies between two limits, within 0..=1.
pub fn db_to_ratio(db: f32, min_db: f32, max_db: f32) -> f64 {
    let [db, min_db, max_db] = [db, min_db, max_db].map(f64::from);
    // `max` before `min`, so that NaN becomes 0.
    #[allow(clippy::manual_clamp)]
    let ratio = ((db - min_db) / (max_db - min_db)).max(0.0).min(1.0);
    ratio
}

/// One row: a bar for the RMS level with a mark at the peak hold, then the numbers.
pub struct Meter<'a> {
    pub reading: &'a LevelReading,
}

impl Widget for Meter<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if area.is_empty() {
            return;
        }
        let r = self.reading;
        let numbers = Line::from(vec![
            Span::raw(format!(" {:>6.1} dB  peak {:>6.1} ", r.rms_db, r.peak_db)),
            Span::styled(if r.clipping { "CLIP" } else { "    " }, theme::CLIP),
        ]);
        let bar = area.width.saturating_sub(numbers.width() as u16);
        let numbers_width = area.width - bar;
        buf.set_line(area.x + bar, area.y, &numbers, numbers_width);
        if bar == 0 {
            return;
        }

        let (min, max) = METER_DB;
        let style = |cell: u16| level_style(min + (max - min) * f32::from(cell) / f32::from(bar));
        let eighths = (db_to_ratio(r.rms_db, min, max) * f64::from(bar) * 8.0).round() as usize;
        for cell in 0..bar {
            let fill = eighths.saturating_sub(usize::from(cell) * 8).min(8);
            buf[(area.x + cell, area.y)]
                .set_symbol(ACROSS[fill])
                .set_style(style(cell));
        }
        let hold = db_to_ratio(r.peak_hold_db, min, max);
        if hold > 0.0 {
            let cell = ((hold * f64::from(bar)) as u16).min(bar - 1);
            buf[(area.x + cell, area.y)]
                .set_symbol("│")
                .set_style(style(cell));
        }
    }
}

fn level_style(db: f32) -> Style {
    match db {
        db if db < METER_YELLOW_DB => theme::LEVEL_GOOD,
        db if db < METER_RED_DB => theme::LEVEL_HIGH,
        _ => theme::LEVEL_TOO_HIGH,
    }
}

/// One column group per third-octave band, with frequencies below if there are two rows or more.
/// The axis is the same for every mic, so one with a low rate visibly ends early.
pub struct SpectrumBars<'a> {
    pub spectrum: &'a Spectrum,
}

impl Widget for SpectrumBars<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        // At a rate this high every band fits.
        let axis = centers(u32::MAX);
        let group = (area.width / axis.len() as u16).max(1);
        let bar = if group > 2 { group - 1 } else { group };
        let labelled = area.height >= 2;
        let rows = area.height - u16::from(labelled);

        for (i, hz) in axis.iter().enumerate() {
            let x = area.x + i as u16 * group;
            let label = match *hz {
                100.0 => "100",
                1000.0 => "1k",
                10_000.0 => "10k",
                _ => "",
            };
            if labelled && x < area.right() {
                let width = usize::from(area.right() - x);
                buf.set_stringn(x, area.bottom() - 1, label, width, theme::DIMMED);
            }
            let Some(band) = self.spectrum.centers_hz.iter().position(|c| c == hz) else {
                continue;
            };
            let (min, max) = SPECTRUM_DB;
            let ratio = db_to_ratio(self.spectrum.levels_db[band], min, max);
            let eighths = (ratio * f64::from(rows) * 8.0).round() as usize;
            for row in 0..rows {
                let fill = eighths.saturating_sub(usize::from(row) * 8).min(8);
                // A band that is there but quiet differs from one the mic does not have.
                let (symbol, style) = match fill {
                    0 if row == 0 => (UP[1], theme::DIMMED),
                    fill => (UP[fill], theme::SPECTRUM),
                };
                for x in (x..x + bar).take_while(|x| *x < area.right()) {
                    buf[(x, area.y + rows - 1 - row)]
                        .set_symbol(symbol)
                        .set_style(style);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draw(widget: impl Widget, width: u16, height: u16) -> (Vec<String>, Buffer) {
        let area = Rect::new(0, 0, width, height);
        let mut buf = Buffer::empty(area);
        widget.render(area, &mut buf);
        let row = |y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>();
        ((0..height).map(row).collect(), buf)
    }

    fn reading(rms_db: f32, peak_db: f32, peak_hold_db: f32) -> LevelReading {
        LevelReading {
            rms_db,
            peak_db,
            peak_hold_db,
            clipping: false,
        }
    }

    /// The numbers take 28 cells, so this leaves a bar of 60 cells: 1 per dB.
    fn meter(r: LevelReading) -> (Vec<char>, String, Buffer) {
        let (lines, buf) = draw(Meter { reading: &r }, 88, 1);
        let bar = lines[0].chars().take(60).collect();
        (bar, lines[0].chars().skip(60).collect(), buf)
    }

    #[test]
    fn levels_map_to_ratios_within_limits() {
        let ratio = |db| db_to_ratio(db, -60.0, 0.0);
        assert_eq!(ratio(-120.0), 0.0);
        assert_eq!(ratio(-60.0), 0.0);
        assert!((ratio(-18.0) - 0.7).abs() < 1e-6);
        assert_eq!(ratio(0.0), 1.0);
        assert_eq!(ratio(12.0), 1.0);
        assert_eq!(ratio(f32::NAN), 0.0);
    }

    #[test]
    fn the_meter_fills_in_eighths() {
        for (db, full, part) in [
            (-120.0, 0, ' '),
            (-60.0, 0, ' '),
            (-59.5, 0, '▌'),
            (-18.0, 42, ' '),
            (-17.875, 42, '▏'),
            (0.0, 60, '\0'),
            (6.0, 60, '\0'),
        ] {
            let (bar, ..) = meter(reading(db, -120.0, -120.0));
            assert!(bar[..full].iter().all(|c| *c == '█'), "{db}: {bar:?}");
            assert!(full == 60 || bar[full] == part, "{db}: {bar:?}");
            assert!(
                bar.iter().skip(full + 1).all(|c| *c == ' '),
                "{db}: {bar:?}"
            );
        }
    }

    #[test]
    fn the_meter_marks_the_peak_hold_and_shows_numbers() {
        let (bar, numbers, _) = meter(reading(-40.0, -12.5, -10.0));
        assert_eq!(bar[50], '│');
        assert_eq!(bar.iter().filter(|c| **c == '│').count(), 1);
        assert_eq!(numbers.trim_end(), "  -40.0 dB  peak  -12.5");
        assert_eq!(meter(reading(-40.0, 3.0, 3.0)).0[59], '│');
        assert!(!meter(reading(-90.0, -80.0, -80.0)).0.contains(&'│'));
    }

    #[test]
    fn meter_colours_change_at_18_and_6_db() {
        let (.., buf) = meter(reading(0.0, -120.0, -120.0));
        let colour = |db: i16| buf[((60 + db) as u16, 0)].style().fg;
        assert_eq!(colour(-60), theme::LEVEL_GOOD.fg);
        assert_eq!(colour(-19), theme::LEVEL_GOOD.fg);
        assert_eq!(colour(-18), theme::LEVEL_HIGH.fg);
        assert_eq!(colour(-7), theme::LEVEL_HIGH.fg);
        assert_eq!(colour(-6), theme::LEVEL_TOO_HIGH.fg);
    }

    #[test]
    fn clipping_is_a_word() {
        let mut r = reading(-3.0, 0.0, 0.0);
        assert!(!meter(r.clone()).1.contains("CLIP"));
        r.clipping = true;
        assert!(meter(r).1.contains("CLIP"));
    }

    fn flat(rate: u32, db: f32) -> Spectrum {
        let centers_hz = centers(rate);
        Spectrum {
            levels_db: vec![db; centers_hz.len()],
            centers_hz,
        }
    }

    #[test]
    fn bars_grow_from_the_bottom() {
        let bars = |db| {
            let spectrum = flat(48_000, db);
            draw(
                SpectrumBars {
                    spectrum: &spectrum,
                },
                27,
                3,
            )
            .0
        };
        let all = |c: &str| c.repeat(27);
        // Two rows of bars and one of labels.
        assert_eq!(bars(-20.0)[..2], [all("█"), all("█")]);
        assert_eq!(bars(-55.0)[..2], [all(" "), all("█")]);
        assert_eq!(bars(-37.5)[..2], [all("▄"), all("█")]);
        assert_eq!(bars(-90.0)[..2], [all(" "), all("▁")]);
        assert_eq!(bars(-120.0)[..2], [all(" "), all("▁")]);
    }

    #[test]
    fn labels_sit_under_their_bands_and_the_axis_is_shared() {
        let mut spectrum = flat(48_000, -120.0);
        spectrum.levels_db[13] = -20.0; // 1 kHz
        let (lines, _) = draw(
            SpectrumBars {
                spectrum: &spectrum,
            },
            81,
            2,
        );
        assert_eq!(lines[0].chars().position(|c| c == '█'), Some(39));
        assert_eq!(lines[1].find("1k"), Some(39));
        assert_eq!(lines[1].find("100"), Some(9));
        assert_eq!(lines[1].find("10k"), Some(69));

        // 16 kHz ends at the 6.3 kHz band, the 22nd of 27.
        let narrow = flat(16_000, -20.0);
        let (lines, _) = draw(SpectrumBars { spectrum: &narrow }, 81, 2);
        assert_eq!(lines[0].trim_end().chars().count(), 21 * 3 + 2);
        assert_eq!(lines[1].find("10k"), Some(69));
    }

    #[test]
    fn big_numbers() {
        let lines = big_number(10)
            .iter()
            .map(Line::to_string)
            .collect::<Vec<_>>();
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0], "    ██  ██████");
        assert_eq!(lines[1], "    ██  ██  ██");
    }

    #[test]
    fn no_size_panics() {
        let r = reading(-20.0, -10.0, -5.0);
        let spectrum = flat(48_000, -40.0);
        for width in 0..90 {
            for height in 0..5 {
                draw(Meter { reading: &r }, width, height);
                draw(
                    SpectrumBars {
                        spectrum: &spectrum,
                    },
                    width,
                    height,
                );
            }
        }
    }
}
