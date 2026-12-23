# Phase 3: Screens

## Goal
Running `micky` with no arguments opens a terminal app where you pick mics and watch their levels and spectrum live.

## Depends on
- Phase 1: `AudioBackend`, `CpalBackend`, `FakeBackend`, `MultiRecorder`, `MicInfo`, `StreamState`, `ZeroCause`, `permission::{status, diagnose_zeros}`.
- Phase 2: `LevelMeter`, `LiveSpectrum`.

## Design

### Modules
```
src/engine.rs            owns the audio; runs on its own thread
src/tui/mod.rs           run(): terminal setup and main loop
src/tui/app.rs           App state, key and event handling (no I/O)
src/tui/theme.rs         colours and symbols
src/tui/widgets.rs       meter and spectrum drawing
src/tui/screens/{mod,devices,live,help}.rs
```
Add `ratatui = "0.30"`. Use its re-export `ratatui::crossterm`; do not add crossterm separately, or two versions can end up in the build.

### Engine
Audio runs on a worker thread, so a slow terminal cannot cause lost audio. The capture ring holds 2 s and the worker polls every 20 ms.
```rust
pub enum EngineCmd { Refresh, Monitor(Vec<MicInfo>), Stop, Quit }          // Phases 4 and 5 add variants
pub enum EngineEvent { Permission(PermissionStatus), Devices(Vec<MicInfo>), Live(Vec<LiveReading>),
    MicFailed { mic: MicInfo, message: String }, Error(String), Stopped }
#[derive(Clone, Debug)]
pub struct LiveReading { pub mic: MicInfo, pub level: LevelReading, pub spectrum: Spectrum,
    pub state: StreamState, pub zero_cause: Option<ZeroCause>, pub dropped_frames: u64 }

pub struct EngineCore { /* backend, recorder, one meter and LiveSpectrum per mic */ }
impl EngineCore {
    pub fn new(backend: Box<dyn AudioBackend>, permission: fn() -> PermissionStatus) -> Self;
    pub fn handle(&mut self, cmd: EngineCmd) -> Vec<EngineEvent>;
    pub fn step(&mut self) -> Vec<EngineEvent>;     // one poll; no sleeping, no clock reads
}
pub struct Engine { /* Sender<EngineCmd>, Receiver<EngineEvent>, JoinHandle */ }
impl Engine {
    pub fn spawn(backend: Box<dyn AudioBackend>) -> Self;
    pub fn send(&self, cmd: EngineCmd);
    pub fn try_events(&self) -> Vec<EngineEvent>;
    pub fn failure(&mut self) -> Option<String>;     // why the thread ended, if it panicked
}                                                    // Drop sends Quit and joins
```
The thread waits on `recv_timeout(20 ms)`, handles any command, then calls `step`. `Live` goes out on every second step (25 per second). Monitoring uses `MultiRecorder::keep_audio(false)` so memory does not grow. `Refresh` never interrupts monitoring. `AudioBackend::list()` returns its skipped-device warnings in `DeviceList::skipped` instead of printing them, because stderr would write over the full-screen app; they arrive as `Error` events and show as `App::message`, never on stderr. `Refresh` also sends `Permission`, for the banner. `Stopped` answers `Stop`, and also comes unasked when no mic could be opened; `App` counts its unanswered stops to tell the two apart, or leaving Live and returning quickly would end the second visit. `zero_cause` is filled after 1 s of nothing but exact zeros and clears on the first non-zero sample.

### App
```rust
pub enum Screen { Devices, Live, Test, Compare, Listen, History }
pub enum Action { None, Quit, Send(EngineCmd) }
pub struct App { pub screen: Screen, pub show_help: bool, pub devices: DevicesState,
    pub live: Vec<LiveReading>, pub message: Option<String>, /* ... */ }
impl App {
    pub fn new() -> Self;
    pub fn on_key(&mut self, key: KeyEvent) -> Vec<Action>;
    pub fn on_event(&mut self, ev: EngineEvent) -> Vec<Action>;
}
pub fn draw(app: &App, frame: &mut ratatui::Frame);  // pure: state in, cells out
pub fn run(backend: Box<dyn AudioBackend>) -> Result<()>;
```
`run`: `ratatui::try_init()` (it installs a panic hook that restores the terminal), then loop: take engine events, draw, `event::poll(33 ms)`, handle keys where `is_key_press()`. Call `ratatui::restore()` on every way out, including errors. That hook must not act on a panic of the engine thread, because the app is still drawing then: `run` sees `Engine::failure()`, restores the terminal and returns the error.

### Keys

| Key | Does |
|---|---|
| `1`..`6` | Devices, Live, Test, Compare, Listen, History |
| `↑` `↓` or `k` `j` | Move |
| `Space` | Select or unselect the mic |
| `Enter` | Main action of the screen |
| `v` | Show or hide virtual inputs (Devices) |
| `r` | Refresh the list (Devices) |
| `?` | Help |
| `Esc` | Close help, else back to Devices |
| `q`, `Ctrl-C` | Quit |

Keep keys in one table, `KEYS: &[(Option<Screen>, &str, &str)]`, that feeds both the footer and the help, so they cannot disagree.

### Look
Header with the app name and screen tabs, body, one-line footer with the current keys. Use the 16 named terminal colours only, so it follows the user's theme. Colour never carries meaning alone: clipping also shows `CLIP`, a lost mic also shows `UNPLUGGED`. Below 60×16, show only "Make the window larger (60×16 or more)". Clip long names with `…`.

## Issue: App shell, keys and help
Build the engine, main loop, app state, header, footer, help overlay and too-small message. Screens 3 to 6 are shown dimmed and choosing one sets the message "Not available yet". `micky` with no subcommand calls `tui::run(Box::new(CpalBackend))`; if stdout is not a terminal, print a short hint to run `micky list` and exit 2.

Files: `src/engine.rs`, `src/tui/{mod,app,theme}.rs`, `src/tui/screens/{mod,help}.rs`, `src/cli.rs`

- [ ] `EngineCore` tests with `FakeBackend`: monitor, stop, refresh, a mic that fails to open, all mics failing
- [ ] Every key in the table is tested through `App::on_key`
- [ ] `TestBackend` tests at 80×24, 120×40 and 59×15; no panic at any size from 1×1 up
- [ ] The terminal is normal again after `q`, `Ctrl-C`, an error and a panic
- [ ] Help lists exactly the keys in `KEYS`

## Issue: Devices screen
A table: selection box, name, type, rate, channels, default marker. The list loads at start and on `r`; the default mic starts selected. `v` toggles virtual inputs, and the title shows how many are hidden. Hiding virtual inputs also unselects them, so nothing invisible gets recorded. Selection and cursor follow the `MicId`, not the row, so they survive a refresh.

`Enter` starts monitoring the selected mics and opens Live; with none selected it uses the one under the cursor. At most 4 mics can be selected, to keep Live readable; a fifth shows a message. If permission is `Denied` or `Restricted`, a banner shows the Phase 1 permission message and the list still works. With no mics at all, say so and mention `r` and `v`.

Files: `src/tui/screens/devices.rs`, `src/tui/app.rs`

- [ ] Render tests: normal list, virtual shown, empty list, permission banner, long names
- [ ] State tests: selection survives a refresh, a vanished mic is unselected, hiding virtual inputs unselects them, the limit of 4
- [ ] On this Mac it shows the MacBook and USB mics, and after `v` also Teams and Speaker Audio Recorder

## Issue: Live meters and spectrum
```rust
pub struct Meter<'a> { pub reading: &'a LevelReading }           // impl Widget
pub struct SpectrumBars<'a> { pub spectrum: &'a Spectrum }       // impl Widget
pub fn db_to_ratio(db: f32, min_db: f32, max_db: f32) -> f64;    // clamped 0..=1
```
One panel per mic, stacked, sharing the height equally:
- **Title:** name, type, rate, state.
- **Meter:** -60 to 0 dBFS using eighth blocks (`▏` to `█`), green below -18, yellow to -6, red above, with a `│` at the peak hold, then the RMS and peak numbers. `CLIP` shows while `level.clipping` is true.
- **Spectrum:** one column group per third-octave band, -90 to -20 dBFS, using `▁` to `█`. All mics use the same frequency axis, so a 16 kHz mic visibly stops early. Labels at 100, 1k and 10k. If a panel has under 5 rows, hide the spectrum and keep the meter.

Trouble shows in the panel in place of the spectrum: `UNPLUGGED`, or the message for the mic's `ZeroCause`. Dropped audio is counted in the panel's title instead (`DROPPED 480 frames`), so one drop does not hide the spectrum for the rest of the visit. Panels too low for a spectrum show the trouble in place of the meter. A gentle hint appears when RMS stays under -50 for 5 s ("very quiet: move closer or raise the input level"). Leaving Live sends `Stop`, which also turns off the macOS mic indicator.

Files: `src/tui/widgets.rs`, `src/tui/screens/live.rs`, `src/engine.rs`

- [ ] Render tests: 1, 2 and 4 mics; clipping; lost mic; each zero cause; a 16 kHz mic next to a 48 kHz one
- [ ] `db_to_ratio` and the meter are checked at -120, -60, -18, 0 and above 0
- [ ] Both real mics respond live; tapping one moves only its meter
- [ ] 10 minutes of monitoring two mics: no dropped audio, steady memory, under 10% of one core in a release build
- [ ] Leaving Live or quitting turns off the orange mic indicator

## How to test
- `cargo test engine`, `cargo test tui`: `FakeBackend` plus `TestBackend`, no mic or terminal needed. Prefer checking for text and key cells over whole-screen snapshots, which break on every layout tweak.
- By hand: `cargo run --release`. Check in Terminal and in herdr, and resize while it runs.

## Done when
All three issues are closed, CI is green, and you can start `micky`, choose both mics and see each react to your voice, then quit to a clean prompt.
