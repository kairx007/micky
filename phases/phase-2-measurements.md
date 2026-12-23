# Phase 2: Measurements

## Goal
Turn samples into numbers you can trust: levels, clipping, noise, speech-to-noise, spectrum, hum, frequency range, a score and a suggested pick. Everything here is pure code tested on generated sound with known answers.

## Depends on
Phase 1: `LevelReading`, `Spectrum`, `HumReport`, `MicMetrics`, `MicScore`, `Suggestion`, `MicInfo` in `types.rs`; `synth.rs`; `read_wav`.

## Design

### Modules
```
src/dsp/mod.rs           dB helpers, pub mod declarations
src/dsp/biquad.rs        filters, reused by Phase 4
src/dsp/spectrum.rs      averaged power spectrum and bands (rustfft 6)
src/analysis/mod.rs      analyse_mic()
src/analysis/levels.rs   LevelMeter, clipping
src/analysis/noise.rs    noise floor and speech level
src/analysis/hum.rs      mains hum
src/analysis/score.rs    scoring and pick
```
Add `rustfft = "6"`, and `[profile.dev] opt-level = 1`: without any optimisation the FFT tests take several times longer. Overflow and debug checks stay on.

### Conventions
Mono `f32`. Levels are RMS dB relative to 1.0 (full-scale sine = -3.01 dBFS), floored at -120. Nothing returns NaN or infinity for any input, including empty and all-zero slices. Rates from 8 kHz to 96 kHz must work, because Bluetooth mics run at 8, 16 or 24 kHz.

### Helpers
```rust
pub const DB_FLOOR: f32 = -120.0;
pub fn power_to_db(p: f64) -> f32;     // 10 log10, floored
pub fn amp_to_db(a: f32) -> f32;       // 20 log10, floored
pub fn db_to_amp(db: f32) -> f32;
pub fn rms_db(x: &[f32]) -> f32;

// biquad.rs: RBJ cookbook coefficients, transposed direct form II, f64 state
pub struct Biquad { /* b0 b1 b2 a1 a2 z1 z2 */ }
impl Biquad {
    pub fn high_pass(rate: f32, hz: f32, q: f32) -> Self;
    pub fn low_pass(rate: f32, hz: f32, q: f32) -> Self;
    pub fn notch(rate: f32, hz: f32, q: f32) -> Self;
    pub fn peaking(rate: f32, hz: f32, q: f32, gain_db: f32) -> Self;
    pub fn low_shelf(rate: f32, hz: f32, gain_db: f32) -> Self;    // slope 1
    pub fn high_shelf(rate: f32, hz: f32, gain_db: f32) -> Self;
    pub fn from_coeffs(b: [f64; 3], a: [f64; 3]) -> Self;          // normalised by a[0]
    pub fn process(&mut self, x: &mut [f32]);
    pub fn reset(&mut self);
    pub fn gain_db_at(&self, rate: f32, hz: f32) -> f32;
}
```
A filter whose frequency is at or above 0.45 × rate becomes a pass-through.

### Whole-mic analysis
```rust
/// `silence` and `speech` are the raw slices from the guided test.
pub fn analyse_mic(silence: &[f32], speech: &[f32], rate: u32, dropped_frames: u64) -> MicMetrics;
```
It drops the first and last 0.5 s of `silence` when that leaves at least 2 s, so key clicks and settling do not count. Peak and clipping use both raw slices. Noise and speech levels use copies passed through an 80 Hz high-pass (Q 0.707), so desk rumble does not dominate; hum is measured on the unfiltered silence. `all_zero` is true when every sample of both slices is exactly 0.0; then return floor values and `None`s without running the rest.

**Always pass original audio.** Optimised audio must never reach this function, or clean-up could hide a bad mic.

## Issue: Levels, peak and clipping
```rust
pub struct LevelMeter { /* rate, smoothed power, hold, clip state */ }
impl LevelMeter {
    pub fn new(rate: u32) -> Self;
    pub fn push(&mut self, x: &[f32]);
    pub fn reading(&self) -> LevelReading;
}
pub struct ClipReport { pub events: u32, pub clipped_samples: u64, pub pct: f32 }
pub fn detect_clipping(x: &[f32]) -> ClipReport;
```
- **RMS:** one-pole smoothing of power, 300 ms time constant, updated per sample so block size does not matter.
- **Peak:** maximum |x| over the last 100 ms. **Peak hold:** held 1.5 s, then falls 20 dB/s, never below the current peak.
- **Clipping:** a run of 3 or more consecutive samples with |x| ≥ 0.99 and the same sign is one event. `pct` is samples in such runs over all samples, times 100. `LevelReading::clipping` stays true for 2 s after an event. Runs that cross a `push` boundary still count.

Files: `src/dsp/{mod,biquad}.rs`, `src/analysis/{mod,levels}.rs`

- [ ] A -20 dBFS RMS sine reads -20 ± 0.2 dB after 2 s and its peak reads -17 ± 0.1 dB
- [ ] Results match within 0.01 dB for block sizes 1, 480 and 4096
- [ ] A sine driven 6 dB past full scale and clamped is reported as clipping; a clean sine peaking at 0.98 is not
- [ ] Peak hold and the 2 s clip latch are tested by sample count, not wall time
- [ ] Each filter type is checked with `gain_db_at` at its centre and well away from it

## Issue: Background noise and speech-to-noise
```rust
pub fn frame_levels_db(x: &[f32], rate: u32) -> Vec<f32>;            // 50 ms frames, no overlap
pub fn noise_floor_db(silence: &[f32], rate: u32) -> f32;
pub fn speech_level_db(speech: &[f32], rate: u32, noise_db: f32) -> Option<f32>;
pub fn snr_db(speech_db: f32, noise_db: f32) -> f32;
```
- **Noise:** mean power of the quietest 80% of 50 ms frames, so one cough or bump does not spoil it.
- **Noise gate:** `MicMetrics::zero_pct` is the share of exact zeros in the trimmed silence (added in phase 5, which explains it).
- **Speech:** a frame is active when it is above both `noise_db + 6` and the 95th percentile frame level minus 25 dB. The speech level is the mean power of active frames. Fewer than 20 active frames (1 s) gives `None`, shown as "no speech heard".
- **SNR:** `10 log10((Ps - Pn) / Pn)`, because active frames contain noise too. Clamped to 0..=90 dB.

Files: `src/analysis/{mod,noise}.rs`

- [ ] White noise at -60 dBFS reads -60 ± 0.5 dB, corrected for what the 80 Hz high-pass removes
- [ ] `speech_like` at -20 mixed with noise at -50 gives an SNR of 30 ± 1.5 dB; repeat for 10 and 45 dB
- [ ] A 300 ms burst at -10 dBFS during silence moves the noise figure by less than 0.5 dB
- [ ] Noise alone in the speech slot gives `None`
- [ ] All-zero, empty and shorter-than-a-frame inputs return safely

## Issue: Spectrum, hum and frequency range
```rust
pub struct PowerSpectrum { pub bin_hz: f32, pub power: Vec<f64> }    // Hann, 50% overlap, averaged
pub fn power_spectrum(x: &[f32], rate: u32, nfft: usize) -> PowerSpectrum;
pub fn third_octave_bands(ps: &PowerSpectrum, rate: u32) -> Spectrum;
pub struct LiveSpectrum { /* plan, window, scratch, history */ }
impl LiveSpectrum {
    pub fn new(rate: u32) -> Self;
    pub fn push(&mut self, x: &[f32]);
    pub fn bands(&self) -> Spectrum;
}
pub fn detect_hum(silence: &[f32], rate: u32) -> HumReport;
pub fn frequency_range(speech: &Spectrum, noise: &Spectrum) -> (Option<f32>, Option<f32>);
```
- **Scaling:** one-sided bin power `2|X|² / (N Σw²)`, without the 2 at DC and Nyquist, so that the bins sum to the signal's mean power. Input shorter than `nfft` is zero-padded and scaled for its real length.
- **Bands:** nominal third-octave centres from 50 Hz to 20 kHz, keeping those whose upper edge is at or below Nyquist. Edges are the **exact** centre (1000 × 2^(n/3) Hz) × 2^(± 1/6), so neighbours share an edge; edges made from the rounded nominal centres leave gaps that a tone can fall into, for example at 1414 Hz. The nominal centres are only labels. Split a bin across an edge in proportion. `nfft` is the next power of two at or above `rate × 0.17` (8192 at 48 kHz).
- **Live:** `nfft` 4096 at 44.1 kHz and above, otherwise 2048; hop half of that; bands smoothed in dB with 150 ms attack and 400 ms release. The low bands are coarse at this size, which is fine for display. All buffers are allocated in `new`.
- **Hum:** `nfft` = next power of two at or above `rate × 0.68` (32768 at 48 kHz, 1.5 Hz bins). For base 50 and 60 Hz, check harmonics 1 to 6. A harmonic's level is the power within ± 3 bins; its prominence is that level over the median bin power 6 to 15 Hz to either side, scaled to the same number of bins. Choose the base with the larger total prominence, counting only harmonics above 10 dB (300 Hz belongs to both bases, so it never decides alone). `present` when at least 2 harmonics exceed 10 dB or the fundamental exceeds 15 dB. `level_db` is the summed power of counted harmonics.
- **Range:** a band counts as carrying voice when it is at least 6 dB above the same band in the noise and within 50 dB of the loudest speech band. `low_hz` and `high_hz` are the centres of the lowest and highest such bands, and both `None` when no speech was heard. This measures what reached the recording, not the capsule's lab response, so label it "voice range heard".

Files: `src/dsp/spectrum.rs`, `src/analysis/{mod,hum}.rs`

- [ ] Band powers of white noise sum within 0.3 dB to its RMS, less the part above the top band (0.9 dB at 44.1 kHz); a 1 kHz sine lands in the 1 kHz band within 0.3 dB
- [ ] 50 Hz plus harmonics at -60 dBFS under -70 dBFS noise is found as 50; the same for 60; plain noise and a lone 440 Hz tone report no hum
- [ ] Speech-like noise low-passed steeply at 4 kHz gives `high_hz` within one band of 4 kHz
- [ ] Bands are right at 16, 44.1 and 48 kHz
- [ ] `LiveSpectrum` gives the same bands for any block size

## Issue: Scoring and suggested pick
```rust
pub fn score(m: &MicMetrics) -> Option<MicScore>;        // None if all_zero or no speech
pub fn suggest(mics: &[(MicInfo, MicMetrics)]) -> Suggestion;
```
Each part maps linearly to 0..1, is clamped, then multiplied by its points:

| Part | Points | Zero at | Full at |
|---|---|---|---|
| Speech-to-noise | 40 | 10 dB | 40 dB |
| Top of voice range (`high_hz`, log scale) | 20 | 3.4 kHz | 12 kHz |
| Clipping (`clip_pct`) | 15 | 0.1% | 0% |
| Speech level | 15 | -50 or -6 dBFS | -30 to -14 dBFS |
| Hum, speech minus hum | 10 | 20 dB | 50 dB (or no hum) |

Noise is not scored on its own because speech-to-noise already covers it. Level carries few points because gain can fix it.

`suggest` ignores virtual mics and mics without a score, and picks the highest total. If the top two are within 3 points, set `close_call`, choose the one with the better SNR and say it is close. The reason is one plain sentence naming the part with the biggest points lead over the runner-up, with both values, for example: "USB2.0 Device: 8 dB less background noise relative to your voice than MacBook Air Microphone (32 dB against 24 dB)." With one scorable mic, say it was the only one with usable speech. With none, `pick` is `None` and the reason says why. Add a caution when the pick clips or dropped audio.

Also add a hidden `micky analyse SILENCE.wav SPEECH.wav` that prints the metrics as JSON, for checking real recordings before Phase 5 exists.

Files: `src/analysis/score.rs`, `src/cli.rs`

- [ ] Points add up to 100 and every total stays in 0..=100 over a sweep of extreme values
- [ ] Improving any single metric never lowers the score, except speech level above its ideal range
- [ ] Tests cover: clear winner, close call, one mic, none usable, virtual mic ignored, all-zero mic ignored
- [ ] Each reason sentence is tested for the part it names

## How to test
- `cargo test analysis` and `cargo test dsp`. No hardware needed.
- By hand: record 5 s of silence and 10 s of speech with `micky record` (`micky capture` until Phase 6), then `micky analyse`. Moving away from the mic should lower the SNR.

## Done when
All four issues are closed, CI is green, and readings from both real mics look sensible: the quieter one by ear has the lower noise figure, and no value is NaN or infinite.
