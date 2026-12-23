# micky: test, compare and optimise mics in the terminal (Rust, macOS)

**Goal:** run `micky`, record several mics at once, see and hear which is best, and save a cleaned-up voice recording from it.

## What you get
- **Devices:** every mic with type, sample rate and channels. Virtual inputs such as Teams are hidden until you press `v`.
- **Live view:** level meter, peak, clipping warning and spectrum for each selected mic.
- **Guided test:** 5 s silence, then 10 s reading a sentence, with all mics recording together.
- **Compare:** noise, speech level, speech-to-noise, clipping, hum and frequency range, plus a suggested pick and its reason.
- **Listen back:** switch mics mid-playback at matched loudness.
- **Voice optimiser:** cleans your voice while recording, with an original/optimised switch on playback.
- **Commands:** `micky list`, `micky test --json`, `micky record --optimise`.

## Voice optimiser
- Order: rumble and hum filter, noise removal, voice EQ, compressor, loudness levelling, peak limiter.
- Three presets: Natural (light), Clear Voice (default), Noisy Room (strong).
- EQ and gain are tuned to each mic from its guided test result.
- The original is always saved beside the optimised file. Mics are scored on originals only, so clean-up cannot hide a bad mic.
- It affects micky's recordings only, not what Zoom or Teams hears; that would need a virtual audio driver.

## Phases (one file each in `phases/`, one GitHub milestone each)

**Phase 1: Foundation** (`phases/phase-1-foundation.md`)
- Project setup, shared data types, and automatic build and test checks on GitHub
- `micky list` with device types
- Capture from one mic, including the macOS permission check
- Capture from several mics at once, saved as WAV

**Phase 2: Measurements** (`phases/phase-2-measurements.md`)
- Levels, peak and clipping
- Background noise and speech-to-noise
- Spectrum, hum and frequency range
- Scoring and suggested pick

**Phase 3: Screens** (`phases/phase-3-screens.md`)
- App shell, keys and help
- Devices screen
- Live meters and spectrum

**Phase 4: Voice optimiser** (`phases/phase-4-voice-optimiser.md`)
- Filters, EQ, compressor, levelling and limiter
- Noise removal using `nnnoiseless`, with conversion for mics not at 48 kHz
- Presets and per-mic tuning
- Live processing that saves original and optimised files

**Phase 5: Test and compare** (`phases/phase-5-compare.md`)
- Guided test
- Compare screen
- Loudness-matched listen back with original/optimised switch
- Saved history of past tests

**Phase 6: Release** (`phases/phase-6-release.md`)
- Caution when the suggested mic has a noise gate
- Unplugged-mic and Bluetooth handling
- `--json` output and `micky record`
- README, licence, install steps and v0.1.0 tag

Each phase file stands alone: goal, what it depends on, its issues, files touched, how to test it, and when it counts as done.

## GitHub and commits
- Create `kairx007/micky` as a **private** repo, then 6 milestones and the issues above, each with a done checklist. #39, found in review, joined phase 6.
- One branch per issue, small commits, and one pull request that closes the issue. The first commit holds this plan and `phases/`.
- The coordinator merges each pull request once its checks pass.
- Voice recordings stay in `~/Library/Application Support/micky/` and are never committed.

## Agents in herdr
- **Planner:** writes the phase files and issue text.
- **Executor:** writes the code, one issue at a time, phases in order.
- **Coordinator:** reviews, tests on real mics, and handles GitHub.

## Risks and testing
- **Mic permission:** macOS grants it to the app hosting the terminal, and a refusal can look like silence. herdr may complicate this, so Phase 1 tests it first.
- **Over-processing:** strong noise removal can make a voice sound thin, so you approve the presets by ear.
- **Sync:** separate mics drift slightly, so recordings are lined up before playback.
- Measurements and the optimiser are tested on generated sounds with known answers, then on your MacBook Air and USB mics.

## Decisions
- The repo is private.
