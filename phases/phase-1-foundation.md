# Phase 1: Foundation

## Goal
A Rust project with CI, the data types every later phase uses, `micky list`, and gap-aware capture from one or several mics to WAV, with a clear message when macOS denies the mic.

## Depends on
Nothing. Every later phase builds on the types here; change them only by adding.

## Design

### Crate
Package `micky`, lib + bin, edition 2024, `rust-version = "1.88"` (ratatui 0.30 needs it).

Dependencies: cpal 0.18, hound 3.5, rtrb 0.4, jiff 1 (local time), serde_json 1; clap 4 and serde 1 with `derive`; objc2-core-audio 0.3 and objc2-core-foundation 0.3 (transport type); objc2-av-foundation 0.3 with `default-features = false`, features `std`, `AVCaptureDevice`, `AVMediaFormat` (permission).
Later phases add their own: rustfft (2), ratatui (3), nnnoiseless and rubato (4). Set `[lints.rust] unsafe_code = "deny"`; only `devices/transport.rs` and `permission.rs` may `#![allow(unsafe_code)]`.

### Modules
```
src/{main,lib,cli}.rs     main maps errors to exit codes; cli has clap types and handlers
src/{types,error,paths}.rs, src/synth.rs (deterministic test signals), src/wav.rs
src/permission.rs         status(), diagnose_zeros()
src/devices/              mod.rs (AudioBackend, CpalBackend), transport.rs
src/capture/              ring.rs, multi.rs (MultiRecorder), clock.rs, fake.rs (FakeBackend)
```

### Conventions (all phases)
- Audio is mono `f32`, nominal range -1..1, at the mic's own rate unless a name says `_48k`. Multi-channel input is averaged to mono, so a stereo device with one dead side reads 6 dB low.
- Every level is RMS dB relative to 1.0: a full-scale sine is -3.01 dBFS. Peaks are sample peaks. The floor is -120 dB, never `-inf` or NaN (serde_json turns those into `null`).

### Shared types (`types.rs`)
All derive `Clone, Debug, PartialEq, Serialize, Deserialize`; enums with no payload also `Copy, Eq` and `#[serde(rename_all = "snake_case")]`.
```rust
pub struct MicId(pub String);            // + Eq, Hash. cpal DeviceId via Display: "coreaudio:<uid>"
pub enum Transport { BuiltIn, Usb, Bluetooth, Virtual, Aggregate, Continuity, Other, Unknown }
pub struct MicInfo { pub id: MicId, pub name: String, pub transport: Transport,
    pub sample_rate: u32, pub channels: u16, pub is_default: bool }
pub enum PermissionStatus { Authorized, Denied, Restricted, NotDetermined, Unknown }
pub enum ZeroCause { PermissionDenied, VirtualIdle, MutedOrHardware }
pub enum StreamState { Running, Lost, Invalidated }     // Lost = unplugged, Invalidated = rate changed

/// One callback block. `frame` counts device frames, including dropped ones.
pub struct TimeMark { pub frame: u64, pub len: u32, pub host_ns: u64 }
pub struct ClockFit { pub start_ns: u64, pub rate_hz: f64, pub reliable: bool }
pub struct Recording { pub mic: MicInfo, pub samples: Vec<f32>, pub marks: Vec<TimeMark>,
    pub dropped_frames: u64, pub state: StreamState }

// Filled in by Phase 2
pub struct LevelReading { pub rms_db: f32, pub peak_db: f32, pub peak_hold_db: f32, pub clipping: bool }
pub struct Spectrum { pub centers_hz: Vec<f32>, pub levels_db: Vec<f32> }
pub struct HumReport { pub base_hz: f32, pub level_db: f32, pub present: bool }
pub struct MicMetrics { pub noise_db: f32, pub speech_db: Option<f32>, pub snr_db: Option<f32>,
    pub peak_db: f32, pub clip_events: u32, pub clip_pct: f32, pub hum: HumReport,
    pub low_hz: Option<f32>, pub high_hz: Option<f32>, pub speech_spectrum: Spectrum,
    pub noise_spectrum: Spectrum, pub all_zero: bool, pub dropped_frames: u64 }
pub struct MicScore { pub total: f32, pub snr: f32, pub bandwidth: f32, pub clipping: f32,
    pub level: f32, pub hum: f32 }               // points earned, total 0..=100
pub struct Suggestion { pub pick: Option<MicId>, pub close_call: bool, pub reason: String }

// Filled in by Phase 4
pub enum Preset { Natural, ClearVoice, NoisyRoom }     // Default = ClearVoice
pub struct MicTuning { pub gain_db: f32, pub hum_base_hz: Option<f32>, pub low_cut_hz: f32,
    pub low_mid_db: f32, pub presence_db: f32, pub air_db: f32 }

// Filled in by Phase 5
pub struct MicResult { pub mic: MicInfo, pub metrics: MicMetrics, pub score: Option<MicScore>,
    pub zero_cause: Option<ZeroCause>, pub state: StreamState, pub tuning: MicTuning,
    pub original_file: String, pub optimised_file: Option<String> }   // names inside the session dir
pub struct SessionRecord { pub schema: u32, pub id: String, pub created_unix: i64,
    pub preset: Preset, pub mics: Vec<MicResult>, pub suggestion: Suggestion }
```
`Recording::sample_rate()` returns `mic.sample_rate`. `Transport::is_virtual()` is true only for `Virtual`.

### Errors
```rust
pub enum MickyError { Audio { mic: Option<String>, source: cpal::Error }, PermissionDenied,
    NoMics, MicNotFound(String), AmbiguousMic(String, Vec<String>), Io(std::io::Error),
    Wav(hound::Error), Json(serde_json::Error), Other(String) }
```
Hand-written `Display`, `Error` and `From`. Exit codes: 1 general, 2 usage (clap), 3 permission denied, 4 no usable mic.

### cpal 0.18 facts (checked in the 0.18.2 source)
- One error type: `cpal::Error` with `.kind() -> ErrorKind`. `StreamConfig` is `Copy` and passed by value. `SampleRate` is a plain `u32`.
- Streams start **paused** on macOS: call `stream.play()?`.
- `Device::name()` is gone; use `description()?.name()` and `id()?`. `DeviceId` round-trips through `Display`/`FromStr`; `DeviceId::id()` is the CoreAudio UID.
- On macOS `description()` fills in only name, direction and aggregate. It does **not** report USB, Bluetooth or virtual, so micky asks CoreAudio itself.
- `default_input_config()` returns the device's current format. Always use it: requesting another rate changes the device for every app.
- `build_input_stream` on an output-only device records system audio through loopback. List only devices with an input config that has channels, from `supported_input_configs()`. Do not use `supports_input()`: it also returns false when the query fails, which would hide a broken mic without a warning.
- `InputCallbackInfo::timestamp().capture` is on the shared mach host clock, so times from different mics are comparable.
- The error callback gets `DeviceNotAvailable` (unplugged), `StreamInvalidated` (rate changed) and `Xrun`. `Xrun` arrives **on the real-time thread**, so this callback must be real-time safe too.

## Issue: Project setup, shared data types, and automatic build and test checks on GitHub
Create the crate, the types above, error and path helpers, test signals and the CI workflow.

`paths::data_dir()` is `$MICKY_DATA_DIR` if set, otherwise `~/Library/Application Support/micky`. `synth.rs` provides `sine(freq, rms_db, rate, secs)`, `white_noise(rms_db, rate, secs, seed)` (own xorshift, no `rand`), `silence`, `mix`, `speech_like(rms_db, rate, secs, seed)`: noise shaped to 100 Hz to 8 kHz, bursts of 300 ms on and 150 ms off, `rms_db` measured over the bursts.

CI (`.github/workflows/ci.yml`): on `pull_request` and `workflow_dispatch` only, not on pushes to `main`, because macOS minutes cost 10x on a private repo. A newer run cancels the older one for the same branch (`concurrency` with `cancel-in-progress`), and the job has a 15-minute timeout. `macos-latest`, stable toolchain with rustfmt and clippy, cargo cache, then `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`.

Files: `Cargo.toml`, `Cargo.lock`, `src/{main,lib,cli,types,error,paths,synth}.rs`, `.github/workflows/ci.yml`

- [ ] Crate builds as lib and bin; `Cargo.lock` is committed
- [ ] All shared types exist and a filled `SessionRecord` survives a JSON round trip
- [ ] `synth` signals hit their requested RMS within 0.1 dB and repeat exactly for one seed
- [ ] CI runs fmt, clippy and tests on macOS and passes

## Issue: `micky list` with device types
```rust
pub trait AudioBackend: Send {
    fn list(&self) -> Result<DeviceList>;                      // includes virtual mics
    fn open(&self, mic: &MicInfo) -> Result<MicCapture>;       // running when returned; added with MicCapture in the next issue
}
pub struct DeviceList { pub mics: Vec<MicInfo>, pub skipped: Vec<String> }  // skipped: one message per device left out
pub struct CpalBackend;
pub fn visible(mics: &[MicInfo], show_virtual: bool) -> Vec<MicInfo>;
pub fn find_mic(mics: &[MicInfo], query: &str) -> Result<MicInfo>; // exact id, else name substring, ignoring case; an ambiguous result lists names with ids
pub(crate) fn transport_for_uid(uid: &str) -> Transport;       // transport.rs
```
`transport_for_uid`: read `kAudioHardwarePropertyTranslateUIDToDevice` on `kAudioObjectSystemObject` with a `CFString` pointer as qualifier, then `kAudioDevicePropertyTransportType` (`u32`) in global scope, and map the `kAudioDeviceTransportType*` constants (Bluetooth and BluetoothLE to `Bluetooth`; the ContinuityCapture ones to `Continuity`). Any failure gives `Unknown`. Keep the constant mapping in a pure function.

One device failing to describe itself is skipped. `list` returns the warning in `skipped` and never prints it, because stderr would write over the full-screen app; `micky list` prints it on stderr. Sort: default first, then real mics by name, then virtual. Output columns: default marker, name, type, rate, channels. `--all` shows virtual mics; otherwise a footer gives the number hidden.

Files: `src/devices/{mod,transport}.rs`, `src/cli.rs`

- [ ] On this Mac: MacBook Air Microphone is Built-in 48000 mono (default), USB2.0 Device is USB 48000 mono
- [ ] `--all` adds Microsoft Teams Audio (virtual, 48000) and Speaker Audio Recorder (virtual, 44100, 2 channels)
- [ ] Speakers never appear
- [ ] An empty list prints a message and exits 0, so it is safe on CI
- [ ] Unit tests cover transport mapping, sorting, filtering and `find_mic` ambiguity

## Issue: Capture from one mic, including the macOS permission check
```rust
// capture/ring.rs
pub fn capture_ring(channels: u16, sample_rate: u32) -> (CaptureSink, CaptureSource); // 2 s of audio, 4096 marks
impl CaptureSink { pub fn write(&mut self, interleaved: &[f32], host_ns: u64); }      // real-time safe
impl CaptureSource {
    pub fn drain(&mut self, audio: &mut Vec<f32>, marks: &mut Vec<TimeMark>) -> usize;
    pub fn state(&self) -> StreamState;
    pub fn dropped_frames(&self) -> u64;
    pub fn xruns(&self) -> u32;
}
pub struct MicCapture { pub mic: MicInfo, pub source: CaptureSource, _guard: Box<dyn std::any::Any + Send> }
// MicCapture::new(mic, source, guard); the guard keeps the cpal::Stream (or a fake) alive
```
**Callback.** `build_input_stream::<f32, _, _>` with `default_input_config()?.config()`. `write` averages each frame into the ring through `write_chunk_uninit(n)` and `fill_from_iter`, then pushes one `TimeMark`. Audio goes first and the mark last, so a visible mark means its audio is readable. If either ring lacks room, drop the whole block, add to an atomic `dropped` and still advance `frame`. No allocation, lock, I/O or logging. The error callback only stores to atomics.

**Lost audio at a cold start (measured on the MacBook Air mic).** When the mic has not been used for a while (15 s idle is not enough), its stream delivers one 512-frame block, then 18 to 26 ms are really missing, and the next blocks follow without a gap. The timestamps show the gap and `Xrun` arrives at the same moment. Reopening soon after loses nothing, no gap was ever seen later in a stream, and the USB mic has shown none. `dropped_frames` does not count it, because the audio never reaches the callback. No workaround: only the first block (11 ms) ends up out of place, `fit_clock` follows the blocks after the gap, and the guided test's countdown covers it.

**Drain.** For each mark: if `mark.frame` is ahead of the frames output so far, insert that many zeros first, then pop `len` samples. Gaps therefore never shift later audio.

**Permission.** `permission::status()` calls `AVCaptureDevice::authorizationStatusForMediaType(AVMediaTypeAudio)`. `Denied` or `Restricted`: fail with `PermissionDenied` before opening. `NotDetermined`: opening the stream makes macOS ask; wait up to 30 s for non-zero audio. Do not call `requestAccess`: it can abort when the hosting app has no mic usage text.

**All-zero capture.** Status can be wrong when a multiplexer such as herdr hosts the shell, so samples are checked too. A mic is all-zero when at least 1 s was captured and every sample is exactly 0.0.
```rust
pub fn diagnose_zeros(status: PermissionStatus, transport: Transport, other_real_mic_has_signal: bool) -> ZeroCause;
```
In order: virtual gives `VirtualIdle`; another real mic with signal gives `MutedOrHardware` (permission covers all mics); status `Authorized` gives `MutedOrHardware`; anything else gives `PermissionDenied`. The permission message names System Settings > Privacy & Security > Microphone, says to enable the terminal app (or the app that started herdr) and then restart it. The hardware message mentions a mute switch and a closed laptop lid.

Add a hidden command for testing (replaced by `micky record` in Phase 6): `micky capture [MIC]... --seconds 5 --out DIR`. In this issue it takes one mic and prints status, frames, dropped, RMS and any zero diagnosis.

Files: `src/capture/{mod,ring}.rs`, `src/devices/mod.rs`, `src/permission.rs`, `src/cli.rs`

- [ ] Ring tests: mono and stereo averaging, overflow drops a whole block, the gap is zero-filled at the right place, wrap-around
- [ ] `diagnose_zeros` has a test for every branch
- [ ] 5 s from the MacBook mic and from the USB mic each give 5 s ± 0.1 s of non-zero audio with 0 dropped
- [ ] Run in Terminal and in herdr, once allowed and once denied; the PR records what each reports, and denial exits 3 with the message

Measured: in herdr 0.9.5 inside kitty, the first capture reported `NotDetermined`, micky waited, the status became `Authorized` and audio followed. Denied, and Terminal, are still to be checked by the user.

## Issue: Capture from several mics at once, saved as WAV
```rust
pub struct MultiRecorder { /* one track per mic: MicCapture + Recording */ }
impl MultiRecorder {
    /// Err only if no mic opens; the Vec lists mics that failed.
    pub fn start(backend: &dyn AudioBackend, mics: &[MicInfo]) -> Result<(Self, Vec<(MicInfo, MickyError)>)>;
    /// Drain all mics. Calls `on_block(track, new_samples)` per track with new audio.
    pub fn poll(&mut self, on_block: &mut dyn FnMut(usize, &[f32]));
    pub fn keep_audio(&mut self, keep: bool);   // false = monitoring: samples and marks are not stored
    pub fn frames(&self, track: usize) -> u64;  // frames stored in this recording
    pub fn dropped_frames(&self, track: usize) -> u64;  // during this recording
    pub fn xruns(&self, track: usize) -> u32;
    pub fn mics(&self) -> Vec<MicInfo>;
    pub fn states(&self) -> Vec<StreamState>;
    pub fn stop(self) -> Vec<Recording>;        // final drain included
}
pub fn fit_clock(marks: &[TimeMark], nominal_hz: u32) -> ClockFit;           // clock.rs
pub fn write_wav(path: &Path, samples: &[f32], rate: u32) -> Result<()>;     // 32-bit float mono
pub fn read_wav(path: &Path) -> Result<(Vec<f32>, u32)>;
pub struct WavStream;   // create(path, rate), write(&[f32]), finalize(self); flushes the header every second
```
Poll every 20 ms. `keep_audio(true)` restarts the stored recording at frame 0 and rebases mark frames; `keep_audio` defaults to true.

**Clock drift.** Two mics at "48 kHz" run a few to 100 ppm apart (100 ppm is 1.5 ms over 15 s). `fit_clock` does a least-squares line through (`host_ns`, `frame`) in `f64`, centred on the means: the slope is the true rate and the line's time at frame 0 is `start_ns`. It is `reliable` only with at least 100 marks, at least 5 s of span and a rate within 1000 ppm of nominal; otherwise return the nominal rate and the time of frame 0 worked back from the first mark at that rate (the two differ only when the first blocks were dropped). This phase only measures drift. Phase 5 corrects it before playback.

`FakeBackend::new(Vec<(MicInfo, Vec<f32>)>)` returns captures fed by `pump(frames)`, counted at the first mic's nominal rate (other mics deliver what their own rate gives for the same time), with controls for rate error in ppm, start offset, dropped blocks and `set_state`. Its handle is cloneable so tests can keep one. It is a normal public module so later phases and integration tests can use it.

`micky capture` now takes several mics and writes `<slug>.wav` for each; two mics with one name get `-2` (`paths::slugs`). Without `--out` nothing is saved. It also prints each measured rate and ppm error.

Files: `src/capture/{multi,clock,fake}.rs`, `src/wav.rs`, `src/cli.rs`

- [ ] Fake-backend tests: two mics, one failing to open, one lost midway (audio so far is kept)
- [ ] `fit_clock` recovers +80 ppm within 5 ppm from 15 s of marks with ± 50 µs of jitter, and falls back on short input
- [ ] WAV round trip is exact; a `WavStream` file is readable before `finalize`
- [ ] MacBook and USB mics record 60 s together with 0 dropped; the files play in QuickTime
- [ ] The PR notes the measured ppm of both mics

## How to test
- `cargo test` covers everything except real devices. Tests that need a mic are `#[ignore = "needs a mic"]` and run with `cargo test -- --ignored`.
- `cargo run -- list --all`, then `cargo run -- capture "MacBook" "USB2.0" --seconds 10 --out /tmp/micky-check`.
- Denied permission: turn the terminal off in System Settings, restart it, run `capture`.

## Done when
All four issues are closed, CI is green, both real mics record together without drops, and the permission behaviour inside herdr is written down.
