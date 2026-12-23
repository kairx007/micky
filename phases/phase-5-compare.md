# Phase 5: Test and compare

## Goal
Run one guided test on several mics at once, see which is best and why, hear them at matched loudness, and find past tests again.

## Depends on
- Phase 1: `MultiRecorder`, `Recording`, `fit_clock`, `diagnose_zeros`, `write_wav`, `read_wav`, `MicResult`, `SessionRecord`, `paths`, `FakeBackend`.
- Phase 2: `analyse_mic`, `score`, `suggest`, `LevelMeter`, `LiveSpectrum`.
- Phase 3: `EngineCore`, `App`, `Screen`, `Action`, `KEYS`, widgets.
- Phase 4: `optimise`, `tune`, `integrated_lufs`, `resample_all`, `CHAIN_RATE`.

## Design

### Modules
```
src/guided.rs                  step timing, building a SessionRecord from recordings
src/align.rs                   drift and offset correction
src/playback.rs                Player and its real-time core
src/history.rs                 save, list, load, delete
src/tui/screens/{test,compare,listen,history}.rs
```

### Session on disk
`<data_dir>/sessions/<id>/`, with `id` from `jiff::ZonedDateTime::now().strftime("%Y%m%d-%H%M%S")` and `-2` added if it exists. It holds `session.json` (a `SessionRecord`, `schema: 1`), `<slug>.wav` originals, `<slug>.optimised.wav`, and `aligned/` for playback. Create session directories with mode 0700: these are voice recordings.

### Engine additions
```rust
// EngineCmd:   + StartTest { mics: Vec<MicInfo>, preset: Preset }, CancelTest
// EngineEvent: + Test(TestProgress), TestFinished(Box<SessionRecord>), TestFailed(String)
```

## Issue: Guided test
```rust
pub enum TestStep { Countdown, Silence, GetReady, Speech, Analysing }
pub struct TestProgress { pub step: TestStep, pub remaining_secs: f32, pub step_secs: f32, pub live: Vec<LiveReading> }
pub struct TestPlan { pub countdown: f32, pub silence: f32, pub ready: f32, pub speech: f32 } // Default 3, 5, 1.5, 10
pub struct TestCuts { pub silence: Range<usize>, pub speech: Range<usize> }   // sample ranges of one mic
pub fn build_session(recs: Vec<Recording>, cuts: &[TestCuts], preset: Preset,
    permission: PermissionStatus, dir: &Path) -> Result<SessionRecord>;
```
All mics open during Countdown, which also lets them settle, and record as one continuous take until Speech ends. At each step change, note every track's `MultiRecorder::frames()`; those counts are the `TestCuts`. They are accurate to about one poll (20 ms), which the 0.5 s edges trimmed by `analyse_mic` and the pause before Speech cover.

Step timing comes from the frames of the running mic that is furthest along, divided by its rate, not from a clock, so `FakeBackend::pump` drives tests exactly and a lost or stuck mic holds up nothing. If no mic delivers a frame for 3 s of polling, end with `TestFailed`.

`build_session`, per mic: `analyse_mic` on the raw cuts, `score`, `tune`, write the original, then `optimise` with that tuning and write the result (on the raw recording for now; the listen-back issue switches it to the aligned one). So here the optimised file is made after the recording, because its tuning depends on the result. Then `suggest` over all mics. A lost mic is kept in the results with its state but gets no score. For an all-zero mic, set `zero_cause`; if every mic is all-zero because of permission, report the permission message as `TestFailed` and save nothing. Run it on a separate thread, one worker per mic, so the screen shows "Analysing".

The screen shows the step, a large countdown, a progress bar, one small meter per mic and the text to read:

> "The quick brown fox jumps over the lazy dog, while six big jet planes zoom past the quiet village. She sells fresh fish by the shore, and thirty-three thieves thought they thrilled the throne."

It holds plosives, sibilants and a full range of vowels. If it ends early, "keep talking" appears. `Enter` starts, `Esc` cancels and deletes the partial session, `p` changes the preset before starting. It uses the mics selected on Devices. Remind the user to put the mics at equal distance. Number keys do not leave a running test, and the help shows only the keys that work on the current screen, because all of them no longer fit a small window.

`Test` events take the place of `Live` during a test. `CancelTest` is answered with `Stopped`, like `Stop`; `TestFailed` is the only answer when no mic opens. `EngineCore::with(data_dir, plan)` lets tests save elsewhere and run a shorter plan. `history::new_session` and `save` are part of this issue.

**Noise gates.** Some mics switch themselves off when nobody speaks, which hides their background noise. The USB mic here gave 55% exact zeros in the silence of a real test, `noise_db` of -99 dB, and in another recording 74 dB speech-to-noise against 26 dB for the MacBook mic beside it. That earns the full 40 SNR points; in a test with synthetic audio the same mic without a gate got under 34. The score formula stays as it is, because the hidden noise cannot be measured. `MicMetrics::zero_pct` holds the share of exact zeros in the silence, and `has_noise_gate()` is true from 20%: the gate flickers between zero and the smallest step, so whole seconds held as little as 23%, while a 16-bit mic without a gate would need noise below about -84 dBFS to get there.

Files: `src/guided.rs`, `src/engine.rs`, `src/tui/screens/test.rs`, `src/tui/app.rs`

- [ ] A `FakeBackend` run with a clean and a noisy mic picks the clean one, and cuts are within 50 ms of the plan
- [ ] Tests cover: cancel at each step, one mic lost mid-speech, one all-zero mic, all denied, no speech heard
- [ ] Metrics come only from originals: changing the preset changes no metric or score
- [ ] Analysis of 3 mics finishes within 5 s in a release build
- [ ] A real run with the MacBook and USB mics completes and saves a session

## Issue: Compare screen
Opens when a test finishes, or from History. The top line gives the pick and its reason, or "Too close to call". Below it, one column per mic (rows if the window is narrow), best first:

score, noise, speech level, speech-to-noise, clipping, hum, voice range heard, notes

The best value in each row is bold and marked `*`; a problem value is red and marked `!` (clipping above 0, hum present, SNR under 15 dB, dropped audio). Missing values show `–`. Notes hold "unplugged", the zero-cause text, "no speech heard" or, for `has_noise_gate()`, "noise gate: background noise may read too low". The noise and speech-to-noise of a mic with a gate are never marked as best. Under the table, the speech spectra are overlaid in a `Chart` with one colour and marker per mic, on a log frequency axis, each shifted to the same mean level so the shape is compared, not the volume.

`←` `→` move between mics, `Enter` opens Listen on the chosen mic, `t` runs the test again.

Files: `src/tui/screens/compare.rs`, `src/tui/app.rs`

- [ ] Render tests: 1, 2 and 4 mics, close call, no pick, lost and all-zero mics, 80×24 and 120×40
- [ ] Best and problem markers are checked per row, including ties and missing values
- [ ] The reason on screen is exactly `suggestion.reason`

## Issue: Loudness-matched listen back with original/optimised switch
**Lining mics up** (`align.rs`)
```rust
pub struct Aligned { pub tracks: Vec<Vec<f32>>, pub offsets_ms: Vec<f32> }   // 48 kHz, equal length
pub fn align(recs: &[&Recording], speech: &[Range<usize>]) -> Result<Aligned>;   // speech cut per mic
```
1. `fit_clock` each mic, giving its true rate and start time.
2. Resample each to 48 kHz with ratio `48000 / rate_hz`, which removes both rate difference and drift: `Async::<f32>::new_sinc(ratio, 1.1, &SincInterpolationParameters::new(128, WindowFunction::BlackmanHarris2), 1024, 1, FixedAsync::Input)`, then `process_all`.
3. Trim every track to the latest start and the earliest end.
4. Fine offset against the first track: cross-correlate the 300 Hz to 3 kHz band by FFT within ± 100 ms over the speech part. Apply it only if the normalised peak is above 0.3; otherwise keep the host-time alignment. The first track is the first one that is not silent, and the peak may be negative, so a mic with reversed polarity lines up too. `process_all` trims its delay to whole samples, which can place a track one sample (0.02 ms) early.

This issue changes `build_session`: it still saves and measures the raw originals, but now also calls `align` and writes `aligned/<original_file>` (48 kHz) for listening. It runs `optimise` on the **aligned** track, so every version of every mic lines up. The aligned path is derived from `MicResult::original_file`, so no new field is needed; if that file is missing, Listen uses the raw original. Lost mics join only if they cover at least 3 s of speech.

**Player** (`playback.rs`)
```rust
pub enum Version { Original, Optimised }
pub struct PlayTrack { pub original: Arc<[f32]>, pub optimised: Option<Arc<[f32]>>,
    pub gain_original: f32, pub gain_optimised: f32 }
pub fn match_gains(tracks: &mut [PlayTrack], rate: u32);
pub struct PlayerCore;        // new(tracks, rate, Arc<PlayerShared>); fill(&mut self, out: &mut [f32], channels: usize)
pub struct Player;            // open(tracks, rate), select(usize, Version), set_playing(bool), skip(secs), position() -> f64
pub fn load(dir: &Path, session: &SessionRecord, rate: u32) -> Result<Loaded>;   // slow, so on a thread of its own
```
- **Matched loudness:** measure `integrated_lufs` of every version, aim for -20 LUFS, then lower all gains by one shared amount if any peak would pass -1 dBFS. All stay matched. Without this, the louder mic always seems better.
- **Real time:** `PlayerShared` is atomics only (track, version, playing, position, seek target). `fill` does not allocate, lock or block. Switching crossfades over 10 ms at the same position; pause and seek fade too. The stream owns its `Arc`s, and the UI keeps clones so memory is never freed in the callback.
- **Output:** cpal's default output device with `default_output_config()`; tracks are resampled to its rate before opening. The same sample goes to every channel. Remember `play()`: streams start paused. Input streams are stopped first, so there is no feedback.

Keys: `↑` `↓` switch mic, `o` original/optimised, `Space` play or pause, `←` `→` skip 2 s, `b` hides mic names and shuffles them for a blind test until pressed again. Loop at the end. After the blind test the mics keep their mixed order, now with names, so it can be seen which was which. The app loads the files only after the engine has answered `Stopped`, and closes the player before it opens a mic. `src/tui/sound.rs` holds the player, so `App` stays pure.

Files: `src/align.rs`, `src/playback.rs`, `src/guided.rs`, `src/tui/screens/listen.rs`, `src/tui/sound.rs`

- [ ] Two copies of one signal, 37 ms apart with +80 ppm drift and different noise, align within 0.5 ms at both start and end
- [ ] Unrelated signals keep the host-time alignment
- [ ] After `match_gains` all versions are within 0.5 LU and none peaks above -1 dBFS
- [ ] `PlayerCore::fill` tests: no step above the signal's own slope when switching, pausing or seeking; correct with 1, 2 and 6 channels
- [ ] By ear on both real mics: switching mid-sentence neither jumps in time nor in loudness

## Issue: Saved history of past tests
```rust
pub struct SessionSummary { pub id: String, pub created_unix: i64, pub mic_names: Vec<String>,
    pub pick_name: Option<String>, pub top_score: Option<f32>, pub bytes: u64 }
pub fn save(root: &Path, s: &SessionRecord) -> Result<()>;           // temp file, then rename
pub struct Listing { pub sessions: Vec<SessionSummary>, pub skipped: usize }   // newest first
pub fn list(root: &Path) -> Result<Listing>;
pub fn load(root: &Path, id: &str) -> Result<SessionRecord>;
pub fn delete(root: &Path, id: &str) -> Result<()>;
pub fn latest_tuning(root: &Path, mic: &MicId) -> Option<MicTuning>; // for `micky record`, Phase 6
```
The screen lists date (local time), mics, pick, score and size on disk. `Enter` opens Compare, `d` then `y` deletes. Folders with a missing, unreadable or newer-schema `session.json` are skipped and counted at the bottom of the screen; they are never deleted automatically. The folder name is the id, even if `session.json` says otherwise, so a copied folder is a session of its own. `load` follows the same id rules as `delete`. `delete` accepts only ids made of digits and `-`, and refuses anything that is not a real directory directly inside `sessions/`, so a symlink or `..` cannot lead elsewhere. Only the key right after `d` can confirm. `latest_tuning` passes over tests in which the mic heard no voice, because there was nothing to tune for. If audio files are missing, Compare still works and Listen says so.

Files: `src/history.rs`, `src/tui/screens/history.rs`, `src/tui/app.rs`

- [ ] Save, list, load and delete work in a temp directory; order is newest first
- [ ] Corrupt JSON, an unknown schema and an empty folder do not break the list
- [ ] `delete` refuses `..`, absolute paths, symlinks and unknown ids
- [ ] `latest_tuning` returns the newest session's value for that mic id
- [ ] Render tests: empty history, long history with scrolling, delete confirmation

## How to test
- `cargo test guided`, `align`, `playback`, `history`, `tui` (one filter per command). No mic or speaker needed: tests use `FakeBackend`, `PlayerCore` and `MICKY_DATA_DIR`-style temp paths passed as arguments.
- By hand: put both mics at the same distance, run the test, then compare the pick with a blind listen (`b`). Repeat with a fan on.

## Done when
All four issues are closed, CI is green, and a full round works on the real mics: select, test, compare, listen, quit, reopen from History. Two runs in the same conditions give the same pick, or both say it is close.
