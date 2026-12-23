//! The results of a guided test side by side.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::symbols::Marker;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Axis, Block, Chart, Dataset, GraphType, Paragraph, Row, Table};

use crate::permission;
use crate::tui::app::App;
use crate::tui::screens::devices::BLUETOOTH_NOTE;
use crate::tui::{clip, theme, wrap};
use crate::types::{MicMetrics, MicResult, SessionRecord, StreamState};

/// Less speech-to-noise than this is clearly audible.
const LOW_SNR_DB: f32 = 15.0;
const MISSING: &str = "–";
const LABEL_WIDTH: u16 = 16;
/// With less room per mic than this, the table is turned on its side.
const MIN_COLUMN: u16 = 15;
const MIN_CHART_ROWS: u16 = 6;

/// The mics of a session, the suggested one first and then by score. Mics without a score come
/// last.
pub fn ranked(session: &SessionRecord) -> Vec<&MicResult> {
    let order = ranked_positions(session).into_iter();
    order.map(|i| &session.mics[i]).collect()
}

/// The same as positions in `SessionRecord::mics`.
pub fn ranked_positions(session: &SessionRecord) -> Vec<usize> {
    let mics = &session.mics;
    let mut order: Vec<usize> = (0..mics.len()).collect();
    let total = |m: &MicResult| m.score.as_ref().map_or(-1.0, |s| s.total);
    let is_pick = |m: &MicResult| session.suggestion.pick.as_ref() == Some(&m.mic.id);
    order.sort_by(|a, b| {
        let (a, b) = (&mics[*a], &mics[*b]);
        let by_score = total(b).total_cmp(&total(a));
        is_pick(b).cmp(&is_pick(a)).then(by_score)
    });
    order
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mark {
    Plain,
    Best,
    Problem,
}

#[derive(Clone, Debug, PartialEq)]
struct Value {
    text: String,
    unit: &'static str,
    mark: Mark,
}

impl Value {
    fn line(&self, with_unit: bool) -> Line<'static> {
        let unit = if with_unit { self.unit } else { "" };
        let (sign, style) = match self.mark {
            Mark::Plain => ("", theme::TAB),
            Mark::Best => ("*", theme::BEST),
            Mark::Problem => ("!", theme::PROBLEM),
        };
        Line::styled(format!("{}{unit}{sign}", self.text), style)
    }
}

/// One measurement of a mic.
struct Reading {
    text: String,
    /// Higher is better. `None` keeps the value out of the choice of the best one.
    merit: Option<f32>,
    is_problem: bool,
}

/// A row of the table.
struct Measure {
    name: &'static str,
    /// For the table on its side.
    short: &'static str,
    unit: &'static str,
    read: fn(&MicResult) -> Option<Reading>,
}

const MEASURES: [Measure; 8] = [
    Measure {
        name: "Score",
        short: "Score",
        unit: "",
        read: |mic| {
            let total = mic.score.as_ref()?.total;
            plain(format!("{total:.0}"), total.round())
        },
    },
    Measure {
        name: "Noise",
        short: "Noise",
        unit: " dB",
        read: |mic| {
            let m = heard(mic)?;
            Some(Reading {
                text: format!("{:.1}", m.noise_db),
                merit: (!m.has_noise_gate()).then_some(-tenths(m.noise_db)),
                is_problem: false,
            })
        },
    },
    Measure {
        name: "Speech level",
        short: "Voice",
        unit: " dB",
        read: |mic| {
            let speech = heard(mic)?.speech_db?;
            Some(Reading {
                text: format!("{speech:.1}"),
                // Louder is not always better, so the points decide.
                merit: mic.score.as_ref().map(|s| tenths(s.level)),
                is_problem: false,
            })
        },
    },
    Measure {
        name: "Speech-to-noise",
        short: "S/N",
        unit: " dB",
        read: |mic| {
            let m = heard(mic)?;
            let snr = m.snr_db?;
            Some(Reading {
                text: format!("{snr:.1}"),
                merit: (!m.has_noise_gate()).then_some(tenths(snr)),
                is_problem: snr < LOW_SNR_DB,
            })
        },
    },
    Measure {
        name: "Clipping",
        short: "Clip",
        unit: "",
        read: |mic| {
            let m = heard(mic)?;
            let text = match m.clip_pct {
                0.0 => "none".into(),
                pct if pct < 0.01 => "<0.01%".into(),
                pct if pct < 10.0 => format!("{pct:.2}%"),
                pct => format!("{pct:.0}%"),
            };
            Some(Reading {
                text,
                merit: Some(-m.clip_pct),
                is_problem: m.clip_events > 0,
            })
        },
    },
    Measure {
        name: "Hum",
        short: "Hum",
        unit: "",
        read: |mic| {
            let hum = &heard(mic)?.hum;
            Some(match hum.present {
                true => Reading {
                    text: format!("{:.0} dB", hum.level_db),
                    merit: Some(-hum.level_db.round()),
                    is_problem: true,
                },
                false => Reading {
                    text: "none".into(),
                    merit: Some(f32::MAX),
                    is_problem: false,
                },
            })
        },
    },
    Measure {
        name: "Voice range",
        short: "Range",
        unit: "Hz",
        read: |mic| {
            let m = heard(mic)?;
            let (low, high) = (m.low_hz?, m.high_hz?);
            plain(format!("{}-{}", hertz(low), hertz(high)), high)
        },
    },
    Measure {
        name: "Dropped audio",
        short: "Drop",
        unit: "",
        read: |mic| {
            let frames = mic.metrics.dropped_frames;
            let ms = frames as f64 * 1000.0 / f64::from(mic.mic.sample_rate);
            Some(Reading {
                text: if frames == 0 {
                    "none".into()
                } else {
                    format!("{:.0} ms", ms.ceil())
                },
                merit: Some(-(frames as f32)),
                is_problem: frames > 0,
            })
        },
    },
];

fn plain(text: String, merit: f32) -> Option<Reading> {
    Some(Reading {
        text,
        merit: Some(merit),
        is_problem: false,
    })
}

/// `None` for a mic that delivered nothing to measure.
fn heard(mic: &MicResult) -> Option<&MicMetrics> {
    (!mic.metrics.all_zero).then_some(&mic.metrics)
}

/// As shown, so that two values that look the same are treated the same.
fn tenths(x: f32) -> f32 {
    (x * 10.0).round()
}

fn hertz(hz: f32) -> String {
    match hz {
        hz if hz < 1000.0 => format!("{hz}"),
        hz => format!("{}k", hz / 1000.0),
    }
}

/// The values of one row. All equally good ones are marked as best, unless nothing is worse.
fn values(measure: &Measure, mics: &[&MicResult]) -> Vec<Value> {
    let readings: Vec<Option<Reading>> = mics.iter().map(|mic| (measure.read)(mic)).collect();
    let merit = |i: usize| {
        // What a lost mic delivered is only a part.
        let is_complete = mics[i].state == StreamState::Running;
        readings[i]
            .as_ref()
            .and_then(|r| r.merit)
            .filter(|_| is_complete)
    };
    let merits = || (0..mics.len()).filter_map(merit);
    let best = merits().reduce(f32::max);
    let worst = merits().reduce(f32::min);
    let value = |(i, reading): (usize, &Option<Reading>)| match reading {
        None => Value {
            text: MISSING.into(),
            unit: "",
            mark: Mark::Plain,
        },
        Some(reading) => Value {
            text: reading.text.clone(),
            unit: measure.unit,
            mark: match merit(i) {
                _ if reading.is_problem => Mark::Problem,
                Some(merit) if Some(merit) == best && best != worst => Mark::Best,
                _ => Mark::Plain,
            },
        },
    };
    readings.iter().enumerate().map(value).collect()
}

/// What the numbers do not say.
fn notes(mic: &MicResult) -> Vec<&'static str> {
    let mut notes = Vec::new();
    match mic.state {
        StreamState::Running => {}
        StreamState::Lost => notes.push("unplugged during the test"),
        StreamState::Invalidated => notes.push("changed its sample rate during the test"),
    }
    if let Some(cause) = mic.zero_cause {
        notes.push(permission::zero_message(cause));
    } else if mic.metrics.speech_db.is_none() {
        notes.push("no speech heard");
    }
    if mic.mic.is_bluetooth() {
        notes.push(BLUETOOTH_NOTE);
    }
    if mic.metrics.has_noise_gate() {
        notes.push("noise gate: background noise may read too low");
    }
    notes
}

pub fn draw(app: &App, frame: &mut Frame, area: Rect) {
    let Some(session) = &app.session else {
        let text = "No test yet. Press 3 to run one.";
        frame.render_widget(text, area);
        return;
    };
    let mics = ranked(session);
    let cursor = app.compare_cursor.min(mics.len().saturating_sub(1));
    let top = summary(session, area.width);
    let measures: Vec<&Measure> = MEASURES
        .iter()
        .filter(|m| m.name != "Dropped audio" || mics.iter().any(|m| m.metrics.dropped_frames > 0))
        .collect();
    let notes = note_lines(&mics, area.width);

    let column = area.width.saturating_sub(LABEL_WIDTH) / mics.len().max(1) as u16;
    let (table, table_rows) = match column >= MIN_COLUMN {
        true => upright(&measures, &mics, cursor, column),
        false => on_its_side(&measures, &mics, cursor, area.width),
    };
    let [top_area, table_area, notes_area, chart_area] = Layout::vertical([
        Constraint::Length(top.len() as u16),
        Constraint::Length(table_rows),
        Constraint::Length(notes.len() as u16),
        Constraint::Fill(1),
    ])
    .areas(area);
    frame.render_widget(Paragraph::new(top), top_area);
    frame.render_widget(table, table_area);
    frame.render_widget(Paragraph::new(notes), notes_area);
    if chart_area.height >= MIN_CHART_ROWS {
        draw_chart(&mics, frame, chart_area);
    }
}

/// The verdict and exactly the reason that was saved with it.
fn summary(session: &SessionRecord, width: u16) -> Vec<Line<'static>> {
    let verdict = clip(&session.verdict(), width.into());
    let mut lines = vec![Line::styled(verdict, theme::TITLE)];
    lines.extend(wrap(&session.suggestion.reason, width));
    lines
}

/// The symbol and colour of a mic, in the table and the chart.
fn symbol(i: usize) -> (char, ratatui::style::Style) {
    let at = i % theme::MICS.len();
    (theme::MIC_SYMBOLS[at], theme::MICS[at])
}

fn heading(i: usize, mic: &MicResult, cursor: usize, width: usize) -> Line<'static> {
    let (symbol, style) = symbol(i);
    let name = clip(&mic.mic.name, width.saturating_sub(2));
    let name_style = if i == cursor {
        theme::CURSOR
    } else {
        theme::TITLE
    };
    Line::from(vec![
        Span::styled(format!("{symbol} "), style),
        Span::styled(name, name_style),
    ])
}

fn upright(
    measures: &[&Measure],
    mics: &[&MicResult],
    cursor: usize,
    column: u16,
) -> (Table<'static>, u16) {
    let names = mics.iter().enumerate();
    let names = names.map(|(i, mic)| heading(i, mic, cursor, usize::from(column) - 1));
    let header = Row::new([Line::default()].into_iter().chain(names));
    let rows = measures.iter().map(|measure| {
        let values = values(measure, mics);
        let label = Line::styled(measure.name, theme::DIMMED);
        Row::new(
            [label]
                .into_iter()
                .chain(values.iter().map(|v| v.line(true))),
        )
    });
    let widths = [LABEL_WIDTH].into_iter().chain(mics.iter().map(|_| column));
    let table = Table::new(rows, widths.map(Constraint::Length)).column_spacing(0);
    (table.header(header), measures.len() as u16 + 1)
}

fn on_its_side(
    measures: &[&Measure],
    mics: &[&MicResult],
    cursor: usize,
    width: u16,
) -> (Table<'static>, u16) {
    let columns: Vec<Vec<Value>> = measures.iter().map(|m| values(m, mics)).collect();
    let widths = measures.iter().zip(&columns).map(|(measure, values)| {
        let widest = values.iter().map(|v| v.line(false).width()).max();
        widest.unwrap_or(0).max(measure.short.len()) as u16
    });
    let widths: Vec<u16> = widths.collect();
    // One empty cell before each column.
    let taken: u16 = widths.iter().map(|w| w + 1).sum();
    let name_width = width.saturating_sub(taken);

    let header = [""].into_iter().chain(measures.iter().map(|m| m.short));
    let header = Row::new(header.map(|name| Line::styled(name, theme::DIMMED)));
    let rows = mics.iter().enumerate().map(|(i, mic)| {
        let name = heading(i, mic, cursor, name_width.into());
        Row::new(
            [name]
                .into_iter()
                .chain(columns.iter().map(|c| c[i].line(false))),
        )
    });
    let widths = [name_width].into_iter().chain(widths);
    let table = Table::new(rows, widths.map(Constraint::Length)).column_spacing(1);
    (table.header(header), mics.len() as u16 + 1)
}

fn note_lines(mics: &[&MicResult], width: u16) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for (i, mic) in mics.iter().enumerate() {
        for note in notes(mic) {
            let (symbol, style) = symbol(i);
            for (n, line) in wrap(note, width.saturating_sub(2)).into_iter().enumerate() {
                let start = if n == 0 {
                    format!("{symbol} ")
                } else {
                    "  ".into()
                };
                let mut line = line.style(theme::MESSAGE);
                line.spans.insert(0, Span::styled(start, style));
                lines.push(line);
            }
        }
    }
    lines
}

/// The speech spectra of all mics that heard any, as points (log10 of Hz, dB), each moved to an
/// average level of 0 over the bands they all have.
fn curves(mics: &[&MicResult]) -> Vec<(usize, Vec<(f64, f64)>)> {
    let speaking = mics
        .iter()
        .enumerate()
        .filter(|(_, m)| m.metrics.speech_db.is_some());
    let spectra: Vec<_> = speaking
        .map(|(i, m)| (i, &m.metrics.speech_spectrum))
        .collect();
    let common = spectra
        .iter()
        .map(|(_, s)| s.levels_db.len())
        .min()
        .unwrap_or(0);
    let curve = |(i, s): (usize, &crate::types::Spectrum)| {
        let mean = s.levels_db[..common].iter().sum::<f32>() / common.max(1) as f32;
        let points = s.centers_hz.iter().zip(&s.levels_db);
        let points = points.map(|(hz, db)| (f64::from(hz.log10()), f64::from(db - mean)));
        (i, points.collect())
    };
    spectra.into_iter().map(curve).collect()
}

fn draw_chart(mics: &[&MicResult], frame: &mut Frame, area: Rect) {
    let curves = curves(mics);
    let levels = || curves.iter().flat_map(|(_, c)| c.iter().map(|(_, db)| *db));
    let Some(top) = levels().reduce(f64::max) else {
        return;
    };
    let bottom = levels().reduce(f64::min).unwrap_or(top).max(top - 60.0);
    let datasets = curves.iter().map(|(i, points)| {
        let (symbol, style) = symbol(*i);
        Dataset::default()
            .marker(Marker::Custom(symbol))
            .graph_type(GraphType::Line)
            .style(style)
            .data(points)
    });
    // The best mic is drawn last, so it is on top.
    let chart = Chart::new(datasets.rev().collect())
        .block(Block::bordered().title(" Tone of your voice, at equal loudness "))
        // 1 kHz is exactly in the middle of these on a log axis.
        .x_axis(
            Axis::default()
                .bounds([50f64.log10(), 20_000f64.log10()])
                .labels(["50 Hz", "1 kHz", "20 kHz"])
                .style(theme::DIMMED),
        )
        .y_axis(
            Axis::default()
                .bounds([bottom - 1.0, top + 1.0])
                .style(theme::DIMMED),
        );
    frame.render_widget(chart, area);
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::analysis::analyse_mic;
    use crate::analysis::score::{score, suggest};
    use crate::devices::tests::mic;
    use crate::synth::{mix, sine, speech_like, white_noise};
    use crate::tui::app::Screen;
    use crate::tui::app::tests::{key, ready};
    use crate::tui::tests::{render, render_buffer};
    use crate::types::{MicTuning, Preset, Transport, ZeroCause};
    use ratatui::crossterm::event::KeyCode;

    /// A measured mic: voice and noise level, then whether there is hum.
    pub(crate) fn result(name: &str, voice_db: f32, noise_db: f32, has_hum: bool) -> MicResult {
        let rate = 48_000;
        let room = |secs, seed| {
            let hum = if has_hum { -45.0 } else { -120.0 };
            mix(&[
                &white_noise(noise_db, rate, secs, seed),
                &sine(50.0, hum, rate, secs),
            ])
        };
        let speech = mix(&[&room(3.0, 2), &speech_like(voice_db, rate, 3.0, 3)]);
        let metrics = analyse_mic(&room(3.0, 1), &speech, rate, 0);
        MicResult {
            mic: mic(name, name, Transport::Usb),
            score: score(&metrics),
            metrics,
            zero_cause: None,
            state: StreamState::Running,
            tuning: MicTuning::default(),
            original_file: format!("{name}.wav"),
            optimised_file: None,
        }
    }

    fn lost(name: &str) -> MicResult {
        MicResult {
            state: StreamState::Lost,
            score: None,
            ..result(name, -25.0, -75.0, false)
        }
    }

    fn silent(name: &str) -> MicResult {
        let zeros = vec![0.0; 48_000];
        MicResult {
            metrics: analyse_mic(&zeros, &zeros, 48_000, 0),
            score: None,
            zero_cause: Some(ZeroCause::MutedOrHardware),
            ..result(name, -25.0, -60.0, false)
        }
    }

    pub(crate) fn session(mics: Vec<MicResult>) -> SessionRecord {
        let scored = mics.iter().filter(|m| m.score.is_some());
        let scored: Vec<_> = scored.map(|m| (m.mic.clone(), m.metrics.clone())).collect();
        SessionRecord {
            schema: 1,
            id: "20261223-130000".into(),
            created_unix: 1_798_030_800,
            preset: Preset::Natural,
            suggestion: suggest(&scored),
            mics,
        }
    }

    pub(crate) fn comparing(mics: Vec<MicResult>) -> App {
        let mut app = ready();
        app.session = Some(session(mics));
        app.screen = Screen::Compare;
        app
    }

    fn two() -> Vec<MicResult> {
        vec![
            result("Noisy", -25.0, -38.0, true),
            result("Clean", -25.0, -65.0, false),
        ]
    }

    /// Without line breaks.
    fn words(app: &App, width: u16, height: u16) -> String {
        let text = render(app, width, height).join(" ");
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    fn marks(name: &str, mics: &[MicResult]) -> Vec<(String, Mark)> {
        let measure = MEASURES.iter().find(|m| m.name == name).unwrap();
        let mics: Vec<&MicResult> = mics.iter().collect();
        let values = values(measure, &mics).into_iter();
        values.map(|v| (v.text, v.mark)).collect()
    }

    fn only_marks(name: &str, mics: &[MicResult]) -> Vec<Mark> {
        marks(name, mics)
            .into_iter()
            .map(|(_, mark)| mark)
            .collect()
    }

    #[test]
    fn one_two_and_four_mics_in_every_size() {
        let four = [two(), vec![lost("Lost"), silent("Silent")]].concat();
        for mics in [two()[1..].to_vec(), two(), four] {
            let app = comparing(mics.clone());
            let reason = app.session.as_ref().unwrap().suggestion.reason.clone();
            for (width, height) in [(80, 24), (120, 40), (60, 16)] {
                let text = words(&app, width, height);
                assert!(text.contains("Best mic: Clean"), "{text}");
                assert!(text.contains(&reason), "{text}");
                for mic in &mics {
                    assert!(text.contains(&mic.mic.name), "{text}");
                }
                let is_on_its_side = mics.len() == 4 && width == 60;
                assert_eq!(text.contains("S/N"), is_on_its_side, "{text}");
                if mics.len() == 4 {
                    assert!(text.contains("unplugged during the test"), "{text}");
                    assert!(
                        text.contains("The mic is on but completely silent."),
                        "{text}"
                    );
                }
                assert_eq!(text.contains("20 kHz"), height > 16, "{text}");
            }
        }
    }

    #[test]
    fn the_readme_shows_this_screen() {
        let app = comparing(vec![
            result("Built-in Mic", -34.0, -62.0, true),
            result("USB Mic", -24.0, -66.0, false),
        ]);
        let screen = render(&app, 80, 24).join("\n");
        let readme = include_str!("../../../README.md");
        assert!(readme.contains(&screen), "put this into it:\n{screen}");
    }

    #[test]
    fn the_best_mic_comes_first() {
        let session = session([two(), vec![silent("Silent"), lost("Lost")]].concat());
        let names: Vec<&str> = ranked(&session)
            .iter()
            .map(|m| m.mic.name.as_str())
            .collect();
        assert_eq!(names, ["Clean", "Noisy", "Silent", "Lost"]);
        // In a close call the pick may have a point less.
        let mut close = session.clone();
        close.suggestion.pick = Some(close.mics[0].mic.id.clone());
        assert_eq!(ranked(&close)[0].mic.name, "Noisy");
    }

    #[test]
    fn the_verdict_covers_close_calls_and_no_pick() {
        let mut twin = two().remove(1);
        twin.mic = mic("Twin", "Twin", Transport::Usb);
        let app = comparing(vec![two().remove(1), twin]);
        let text = words(&app, 80, 24);
        assert!(
            text.contains("Too close to call Close call: Clean and Twin"),
            "{text}"
        );

        let text = words(&comparing(vec![silent("A")]), 80, 24);
        assert!(text.contains("No suggestion No mic was tested."), "{text}");
        assert!(!text.contains("20 kHz"));
        let mut app = comparing(vec![]);
        app.session = None;
        let text = words(&app, 80, 24);
        assert!(text.contains("No test yet. Press 3 to run one."), "{text}");
    }

    #[test]
    fn every_row_marks_its_best_and_its_problems() {
        use Mark::*;
        let mut mics = two();
        mics[0].metrics.clip_events = 1;
        mics[0].metrics.clip_pct = 0.03;
        mics[0].metrics.dropped_frames = 480;
        mics[0].metrics.high_hz = Some(4_000.0);
        assert!(mics[0].metrics.snr_db.unwrap() < 15.0);
        for (name, want) in [
            ("Score", [Plain, Best]),
            ("Noise", [Plain, Best]),
            ("Speech-to-noise", [Problem, Best]),
            ("Clipping", [Problem, Best]),
            ("Hum", [Problem, Best]),
            ("Voice range", [Plain, Best]),
            ("Dropped audio", [Problem, Best]),
        ] {
            assert_eq!(only_marks(name, &mics), want, "{name}");
        }
        // Equal points for the level, though the levels differ a little.
        assert_eq!(only_marks("Speech level", &mics), [Plain, Plain]);
        mics[0] = result("Quiet", -42.0, -80.0, false);
        assert_eq!(only_marks("Speech level", &mics), [Plain, Best]);
        assert_eq!(marks("Dropped audio", &mics)[0].0, "none");
    }

    #[test]
    fn ties_missing_values_and_doubtful_ones() {
        use Mark::*;
        let clean = || result("Clean", -25.0, -65.0, false);
        // All equal: nothing stands out. Two of three: both do.
        assert_eq!(only_marks("Score", &[clean(), clean()]), [Plain, Plain]);
        let noisy = || result("Noisy", -25.0, -38.0, true);
        let three = [clean(), clean(), noisy()];
        assert_eq!(only_marks("Noise", &three), [Best, Best, Plain]);
        assert_eq!(only_marks("Score", &[clean()]), [Plain]);

        let row = marks("Noise", &[silent("S"), clean(), noisy()]);
        assert_eq!(row[0], (MISSING.into(), Plain));
        assert_eq!(row[1].1, Best);
        // A lost mic shows what it had, but cannot be best.
        let row = marks("Noise", &[lost("L"), clean(), noisy()]);
        assert!(row[0].0.starts_with("-7") && row[0].1 == Plain, "{row:?}");
        assert_eq!(row[1].1, Best);
        assert_eq!(marks("Score", &[lost("L")])[0].0, MISSING);
    }

    #[test]
    fn a_noise_gate_is_explained_and_not_praised() {
        let mut gated = result("Gated", -25.0, -65.0, false);
        gated.metrics.noise_db = -99.0;
        gated.metrics.snr_db = Some(74.0);
        gated.metrics.zero_pct = 55.0;
        let mics = [two(), vec![gated]].concat();
        for name in ["Noise", "Speech-to-noise"] {
            assert_eq!(
                only_marks(name, &mics)[1..],
                [Mark::Best, Mark::Plain],
                "{name}"
            );
        }
        for (width, height) in [(80, 24), (60, 16)] {
            let text = words(&comparing(mics.clone()), width, height);
            let note = "noise gate: background noise may read too low";
            assert_eq!(text.matches(note).count(), 1, "{text}");
        }
    }

    #[test]
    fn a_bluetooth_mic_is_explained() {
        let mut mics = two();
        mics[0].mic.transport = Transport::Bluetooth;
        let text = words(&comparing(mics), 80, 24);
        assert!(text.contains(&format!("▲ {BLUETOOTH_NOTE}")), "{text}");
    }

    #[test]
    fn marks_are_signs_and_styles() {
        let app = comparing(two());
        let lines = render(&app, 80, 24);
        let y = lines.iter().position(|l| l.starts_with("Hum")).unwrap();
        assert!(
            lines[y].contains("none*") && lines[y].contains("dB!"),
            "{}",
            lines[y]
        );
        let buffer = render_buffer(&app, 80, 24);
        let x = |what| lines[y][..lines[y].find(what).unwrap()].chars().count() as u16;
        let style = |what| buffer[(x(what), y as u16)].style();
        assert_eq!(style("dB!").fg, theme::PROBLEM.fg);
        assert_eq!(style("none*").add_modifier, theme::BEST.add_modifier);
    }

    #[test]
    fn curves_compare_shape_and_not_volume() {
        let quiet = result("Quiet", -45.0, -100.0, false);
        let loud = result("Loud", -15.0, -70.0, false);
        let mut narrow = quiet.clone();
        narrow.metrics.speech_spectrum.centers_hz.truncate(20);
        narrow.metrics.speech_spectrum.levels_db.truncate(20);
        let curves = curves(&[&quiet, &silent("S"), &loud, &narrow]);
        assert_eq!(curves.iter().map(|c| c.0).collect::<Vec<_>>(), [0, 2, 3]);
        assert_eq!(curves[2].1.len(), 20);
        for ((_, a), (_, b)) in curves[0].1.iter().zip(&curves[1].1) {
            assert!((a - b).abs() < 0.1, "{a} {b}");
        }
        for (_, curve) in &curves {
            let mean = curve[..20].iter().map(|(_, db)| db).sum::<f64>() / 20.0;
            assert!(mean.abs() < 1e-3, "{mean}");
        }
    }

    #[test]
    fn long_names_stay_in_their_columns() {
        let name = "A very long microphone name マイク";
        let mut mics = two();
        mics.iter_mut().for_each(|m| m.mic.name = name.into());
        let mut app = comparing([mics.clone(), mics].concat());
        app.on_key(key(KeyCode::Right));
        for (width, height) in [(80, 24), (60, 16)] {
            let text = render(&app, width, height).join("\n");
            assert!(text.matches('…').count() >= 4, "{text}");
        }
    }
}
