# Phase 4: Voice optimiser

## Goal
Clean up a voice while it records: less rumble, hum and noise, clearer tone, even loudness, no clipping. The original is always saved next to it, untouched.

## Depends on
- Phase 1: `Preset`, `MicTuning`, `MicInfo`, `MultiRecorder`, `WavStream`, `synth`, `paths`.
- Phase 2: `Biquad`, dB helpers, `Spectrum`, `MicMetrics`, `power_spectrum`, `third_octave_bands`.
- Phase 3: `EngineCore`, `EngineCmd`, `EngineEvent`.

## Design

### Modules
```
src/dsp/loudness.rs            LUFS (BS.1770), also used for matched playback in Phase 5
src/optimiser/mod.rs           Stage, Chain, optimise()
src/optimiser/filters.rs       Filters (low cut, hum, tone), Gain
src/optimiser/dynamics.rs      Compressor, Leveller, Limiter
src/optimiser/denoise.rs       Denoiser (nnnoiseless)
src/optimiser/resample.rs      StreamResampler, resample_all (rubato)
src/optimiser/presets.rs       PresetParams, tune()
src/optimiser/live.rs          LiveOptimiser
src/take.rs                    TakeRequest, TakeFile, TakeTrack (the files of one mic)
```
Add `nnnoiseless = { version = "0.5", default-features = false }` (skips its command-line dependencies) and `rubato = "5"`. Both build on Rust 1.97.

### Chain
The chain runs at **48 kHz mono**, on the engine thread, never in an audio callback.
```rust
pub const CHAIN_RATE: u32 = 48_000;
pub trait Stage: Send {
    fn process(&mut self, x: &mut [f32]);       // in place, any block length, same length out
    fn latency(&self) -> usize { 0 }            // samples of delay
}
pub struct Chain { /* Vec<Box<dyn Stage>> */ }
impl Chain {
    pub fn new(preset: Preset, tuning: &MicTuning) -> Self;
    pub fn process(&mut self, x: &mut [f32]);
    pub fn latency(&self) -> usize;
}
/// Whole clip in, whole clip out at 48 kHz, delay removed, length = round(len * 48000 / rate).
pub fn optimise(samples: &[f32], rate: u32, preset: Preset, tuning: &MicTuning) -> Result<Vec<f32>>;
```
Fixed order: low cut, hum notches, input gain, noise removal, EQ, compressor, leveller, limiter. Input gain sits before noise removal so the model sees a normal speech level. The output must not depend on block size; every stage has a test for that. Non-finite input samples become 0.

## Issue: Filters, EQ, compressor, levelling and limiter
**Low cut:** 4th-order Butterworth high-pass at `tuning.low_cut_hz`, two biquads with Q 0.541 and 1.307.
**Hum notches:** only if `tuning.hum_base_hz` is set; Q 30 at the first 4 harmonics.
**EQ:** low-mid peaking 300 Hz Q 0.9, presence peaking 3.5 kHz Q 0.8, high shelf 9 kHz. Gains are preset plus tuning.

```rust
pub struct Compressor;  // new(threshold_db, ratio, attack_ms, release_ms)
pub struct Leveller;    // new(target_lufs, max_boost_db, max_cut_db)
pub struct Limiter;     // new(ceiling_db)
pub struct LoudnessMeter;  // new(rate), push(&[f32]), momentary_lufs()
pub fn integrated_lufs(x: &[f32], rate: u32) -> Option<f32>;    // None if everything is gated out
```
- **Loudness (BS.1770-4, mono):** K-weighting is a high shelf (1681.97 Hz, +4.0 dB, Q 0.7072) then a high-pass (38.135 Hz, Q 0.5003), with coefficients derived for the actual rate. 400 ms blocks, 75% overlap, `-0.691 + 10 log10(mean square)`, absolute gate -70, relative gate -10 LU.
- **Compressor:** RMS detector (10 ms), 6 dB soft knee, gain smoothed in dB with separate attack and release. No make-up gain; the leveller does that.
- **Leveller:** every 100 ms read momentary loudness. Hold the gain when that or the newest 100 ms is below -45 LUFS, so pauses are not pumped up; momentary loudness alone notices a pause up to 400 ms late. Otherwise move toward `target - loudness`, rising at most 3 dB/s and falling at most 6 dB/s, within the limits, and interpolate per sample.
- **Limiter:** 5 ms look-ahead (240 samples). Required gain per sample, sliding minimum over the look-ahead (monotonic deque with fixed capacity), 50 ms release, then a 240-sample moving average, applied to the delayed signal. A final clamp at the ceiling guards against rounding. The ceiling is on sample peaks.

Files: `src/dsp/{mod,loudness}.rs`, `src/optimiser/{mod,filters,dynamics}.rs`

- [ ] A 997 Hz full-scale sine reads -3.0 ± 0.1 LUFS at 44.1 and 48 kHz
- [ ] Low cut: -3 dB at its corner, at least 20 dB down an octave below; notches at least 20 dB deep and under 1 dB at ± 10%
- [ ] Compressor: steady input 12 dB over the threshold at 3:1 comes out 8 ± 0.5 dB lower
- [ ] Leveller with ± 20 dB limits: speech at -30 and at -14 LUFS both settle within 1.5 LU of target, and gain does not rise during 5 s of quiet
- [ ] Limiter output never passes the ceiling for full-scale noise, steps and impulses; input below the ceiling passes unchanged apart from the delay
- [ ] Every stage gives the same output for blocks of 1, 480 and 1000 samples

## Issue: Noise removal using `nnnoiseless`, with conversion for mics not at 48 kHz
```rust
pub struct Denoiser { /* Box<DenoiseState<'static>>, 480-sample FIFOs, dry delay, mix */ }
impl Denoiser { pub fn new(mix: f32) -> Self; }                  // Stage; mix 0 = dry, 1 = fully cleaned
pub struct StreamResampler { /* rubato::Fft<f32>, input FIFO */ }
impl StreamResampler {
    pub fn new(from: u32, to: u32) -> Result<Self>;
    pub fn push(&mut self, x: &[f32], out: &mut Vec<f32>) -> Result<()>;
    pub fn finish(&mut self, out: &mut Vec<f32>) -> Result<()>;  // flush to the exact expected length
}
pub fn resample_all(x: &[f32], from: u32, to: u32) -> Result<Vec<f32>>;
```
**nnnoiseless.** `DenoiseState::new()` returns a `Box`. `process_frame(&mut out, &input) -> f32` needs exactly `DenoiseState::FRAME_SIZE` = 480 samples at 48 kHz, scaled to the **i16 range**: multiply by 32768 going in and divide coming out. Output is one frame (480 samples) late, and the first output frame is a fade-in to throw away. FIFO buffering for arbitrary block sizes adds another 480, so `latency()` is 960. The model has a high-pass of its own, whose phase lead moves 120 Hz by 17 samples but 1 kHz and up by less than one, so measure the delay on sample-to-sample differences. Delay the dry signal to match before mixing, or the mix sounds hollow. The returned voice probability is not used.

**rubato 5.** `Fft::<f32>::new(from, to, 1024, 1, FixedSync::Input)`. Streaming uses `process_into_buffer` with `rubato::audioadapter_buffers::direct::InterleavedSlice::new(&buf, 1, frames)` (and `new_mut`), taking `input_frames_next()` frames each time. Drop the first `output_delay()` output frames. For the tail, pass `Indexing::new().partial_len(n)`, then partial length 0 until the expected length is out. `resample_all` uses `process_all(&input, len, None)`, which trims the delay itself, then `take_data()`. It rounds the length up, so cut it to the rounded length. Equal rates bypass rubato.

Files: `src/optimiser/{denoise,resample}.rs`

- [ ] White noise under speech drops by at least 10 dB in the pauses at mix 1, and speech level changes by less than 3 dB
- [ ] Measured delay (cross-correlation) equals `latency()`; mix 0 is an exact delayed copy
- [ ] A 1 kHz sine converted 44.1 to 48 kHz keeps its frequency and level (0.1 dB), with length exact to 1 sample; also 16, 24 and 96 kHz
- [ ] Streaming and `resample_all` agree within -80 dB
- [ ] Silence in gives silence out, with no NaN

`synth::speech_like` is shaped noise, so the speech half is tested with `synth::voice_like`, a harmonic tone (120 Hz with 20 harmonics and the same bursts). Do not commit a recorded voice.

## Issue: Presets and per-mic tuning
```rust
pub struct PresetParams { pub denoise_mix: f32, pub low_mid_db: f32, pub presence_db: f32, pub air_db: f32,
    pub threshold_db: f32, pub ratio: f32, pub attack_ms: f32, pub release_ms: f32,
    pub target_lufs: f32, pub max_boost_db: f32, pub max_cut_db: f32, pub ceiling_db: f32 }
pub fn params(preset: Preset) -> PresetParams;
pub fn tune(m: &MicMetrics) -> MicTuning;
```
| | Natural | Clear Voice (default) | Noisy Room |
|---|---|---|---|
| Noise removal mix | 0.60 | 0.85 | 1.00 |
| Low-mid / presence / air (dB) | 0 / +1 / 0 | -1.5 / +2.5 / +1.5 | -2.5 / +3 / 0 |
| Threshold, ratio | -20 dB, 2:1 | -24 dB, 3:1 | -26 dB, 4:1 |
| Attack / release (ms) | 15 / 200 | 8 / 150 | 5 / 120 |
| Target loudness | -18 LUFS | -16 LUFS | -16 LUFS |
| Leveller boost / cut (dB) | 6 / 6 | 9 / 9 | 12 / 12 |
| Ceiling | -1 dBFS | -1 dBFS | -1 dBFS |

These are starting values; the user approves the final ones by ear. Noisy Room first had a boost of 6 dB, which left speech 5 LU below its target: its compressor and tone take 11 dB off speech at the working level (measured with the synthetic voice and two macOS voices). `Default for MicTuning` is neutral: 0 dB everywhere, low cut 80 Hz, no hum.

`tune` works from original audio:
- `gain_db` = `-20 - speech_db`, clamped to -12..+24; 0 without speech.
- `hum_base_hz` = the base when `hum.present`.
- `low_cut_hz` = 100 when noise in the bands below 100 Hz exceeds noise in 200 Hz to 2 kHz by 10 dB, otherwise 80.
- Tone compares the mean band levels of `speech_spectrum` with typical long-term speech: 200 to 400 Hz sits about 3.5 dB above 500 to 1250 Hz, and 2 to 5 kHz about 14 dB below 250 to 630 Hz. Correct half the difference: `low_mid_db` within -4..+2, `presence_db` within -3..+4.
- `air_db` = -1.5 (cancelling the Clear Voice shelf) when `high_hz` is below 9 kHz, so it does not lift plain hiss; otherwise 0.

Files: `src/optimiser/{mod,presets}.rs`

- [ ] `tune` is tested for a quiet mic, a hot mic, hum, dull and bright spectra, a narrow-band mic and no speech; all results stay within limits
- [ ] For each preset, `optimise` on speech plus noise ends within 2 LU of target, peaks at or below -1 dBFS and has a better SNR than the input
- [ ] `optimise` keeps timing within 1 ms and length exact, for 44.1 and 48 kHz input
- [ ] Clean, already good speech through Natural stays close: band levels from 100 Hz up move by less than 4 dB (below that the low cut is meant to act)
- [ ] The user has listened to all three presets on both real mics and approved them; final values are in this table

## Issue: Live processing that saves original and optimised files
```rust
pub struct LiveOptimiser;      // new(rate, preset, &MicTuning, &Path), push(&[f32]), finish(self)
pub struct TakeRequest { pub mics: Vec<(MicInfo, MicTuning)>, pub preset: Option<Preset>, pub dir: PathBuf }
#[derive(Clone, Debug)]
pub struct TakeFile { pub mic: MicInfo, pub original: PathBuf, pub optimised: Option<PathBuf>,
    pub secs: f64, pub dropped_frames: u64, pub state: StreamState }
// EngineCmd:   + StartTake(TakeRequest), StopTake
// EngineEvent: + TakeStarted, TakeFinished(Vec<TakeFile>)
```
In `EngineCore::step` each new block goes first to the original's `WavStream`, then to `LiveOptimiser` (resampler, chain, `WavStream` at 48 kHz). `finish` pushes `latency()` zeros through and trims, so both files start and end together. `StopTake` drains the recorder first. Use `keep_audio(false)`: long takes live on disk, not in memory. `Live` events continue during a take.

Files are `<slug>.wav` (mic's own rate) and `<slug>.optimised.wav` (48 kHz), both 32-bit float mono, in a directory the caller picks, which is created if needed. Files of the same name are replaced, so callers pick a new directory. If the optimiser or its file fails, stop only the optimised file, delete the part already written, report it as `Error` and keep recording the original. If an original cannot be written, only its mic stops. If a take cannot start, `Error` and `Stopped` follow.

A take opens its mics itself, instead of any being monitored, and closes them at the end. `Stop`, `Quit`, a new `Monitor` and dropping the engine finish a running take first, so its files are always complete. A lost mic closes its files and keeps what was captured; the other mics go on.

Extend the hidden command for listening tests (now `micky record --optimise`): `micky capture ... --out DIR --optimise [--preset natural|clear-voice|noisy-room]` records a real take with neutral tuning and reports when a mic falls silent. `micky optimise IN.wav OUT.wav --preset P [--silence ROOM.wav]` tries presets on one existing recording; with a recording of the silent room it fits the settings to the mic, as the guided test will.

Files: `src/optimiser/live.rs`, `src/take.rs`, `src/engine.rs`, `src/cli.rs`

- [ ] With `FakeBackend`, the original file is bit-identical to the input, with and without optimising
- [ ] Live output equals `optimise()` on the same audio within -80 dB, for uneven block sizes
- [ ] Tests cover: mic lost mid-take, optimiser failure, unwritable directory, two mics with the same name
- [ ] Release build: the chain runs at least 20 times faster than real time per mic
- [ ] A 10-minute take from both real mics has 0 dropped audio and steady memory

## How to test
- `cargo test optimiser` and `cargo test loudness`. Use `cargo test --release` if the noise-removal tests are slow in debug.
- By hand: record once with `micky record`, run `micky optimise` with each preset, and compare in QuickTime. Listen for thin or watery voice, pumping between words and lost word endings.

## Done when
All four issues are closed, CI is green, both files come out of a live take from each real mic, and the user has approved the presets by ear.
