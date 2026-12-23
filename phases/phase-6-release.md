# Phase 6: Release

## Goal
Make micky dependable with real-world mics, usable from scripts, and installable by someone who has not seen the code.

## Depends on
- Phase 1: `StreamState`, `MickyError` and exit codes, `find_mic`, `FakeBackend`, `CaptureSource`.
- Phase 3: `EngineCore`, `App`, Devices and Live screens.
- Phase 4: `TakeRequest`, `TakeFile`, `StartTake`, `StopTake`, `Preset`.
- Phase 5: `TestPlan`, `TestProgress`, `SessionRecord`, `history::latest_tuning`.

## Design

### Recovery (in `engine.rs`)
```rust
pub enum MicEvent { Appeared(MicInfo), Vanished(MicInfo) }
pub fn diff_devices(old: &[MicInfo], new: &[MicInfo]) -> Vec<MicEvent>;  // by MicId
// MultiRecorder: + reopen(&mut self, track: usize, backend: &dyn AudioBackend) -> Result<()>
// EngineEvent: + MicChanged(MicEvent), Reopened(MicInfo)
// EngineCmd:   + Watch(bool)      the app turns it on for Devices and Live only
```
What happens depends on what the engine is doing:

| | Unplugged (`Lost`) | Rate changed (`Invalidated`) |
|---|---|---|
| Monitoring | Panel shows `UNPLUGGED`; reopen when it returns | Reopen at the new rate |
| Guided test | Mic marked lost, no score, others go on | Same: one recording cannot change rate midway |
| Take | Its files are closed and kept, others go on | Same, and the message gives the reason |

Reopening tries at most 3 times, 500 ms apart, counted in engine steps so tests need no sleeping. A lost mic is reopened only after a new list shows it, so waiting for it costs no tries. The tries come back after 1 s of running, or when the mic appears again.

### Command line
```
micky                                        the terminal app
micky list [--all] [--json]
micky test [MIC]... [--preset P] [--json] [--no-save]
micky record [MIC]... [--optimise] [--preset P] [--seconds N] [--out DIR] [--json]
```
`MIC` is an id or part of a name, resolved by `find_mic`. In all commands, results go to stdout; prompts, progress and errors go to stderr. Exit codes are the Phase 1 set: 0 ok, 1 error, 2 usage, 3 permission denied, 4 no usable mic.

## Issue: Caution when the suggested mic has a noise gate
A noise gate hides a mic's background noise while nobody speaks (see phase 5), so its speech-to-noise reading can win it the pick without a quieter background. In `suggest`, when the pick has a gate:
- The reason ends with a caution that says to compare by ear.
- A win or close call decided by speech-to-noise names "a higher speech-to-noise reading", never "less background noise". Equal readings are not called equal noise if either mic has a gate.

A gate on the runner-up changes nothing: its real noise can only be higher. The score formula and the choice of the pick stay as they are.

Files: `src/analysis/score.rs`

- [ ] Tests cover a gated winner, a gated runner-up and two gated mics, for wins and close calls
- [ ] The score of a mic is the same with and without a gate

## Issue: Unplugged-mic and Bluetooth handling
**Noticing changes.** While Devices or Live is open, the engine lists devices every 2 s and sends `MicChanged` for differences, after a new `Devices`. A new rate or default changes only the list. It looks at once when an open mic is lost. One look takes about 5 ms. Do not list during a test or take: querying some Bluetooth devices can disturb audio. The error callback already sets `Lost` or `Invalidated` for open mics. Also treat a mic that delivers no frames for 2 s while others do as `Lost`, because some drivers stop without an error. A Bluetooth mic gets 4 s for its first audio. The texts say "unplugged or stopped sending sound", since both look the same.

**Bluetooth.** Opening a Bluetooth mic switches the headset to call mode: the rate can drop to 8, 16 or 24 kHz, playback quality drops too, and the first second or so may be silence or arrive after a rate change. So:
- After opening a Bluetooth mic, wait up to 3 s for non-zero audio at a steady rate (half a second without a change) before Countdown starts. The Test screen says "Waiting for <name>", from `TestStep::Waiting` and `TestProgress::waiting_for`.
- If it reports `Invalidated` while settling, reopen it. This does not count as a failure.
- Always use the rate from the opened stream, not the one from the earlier list, and update `MicInfo.sample_rate`.
- On Devices and Compare, note "Bluetooth: call quality while the mic is on". A narrow voice range is then explained rather than looking like a fault.
- Before Listen, close every input so the headset can return to normal playback quality.

Files: `src/engine.rs`, `src/capture/multi.rs`, `src/devices/mod.rs`, `src/guided.rs`, `src/tui/screens/{devices,live,test,compare}.rs`

- [ ] `diff_devices` tests: added, removed, both, and the same device with a new rate
- [ ] `FakeBackend` tests for every cell of the table above, giving up after 3 tries, and a mic that stalls silently
- [ ] A fake Bluetooth mic that is silent for 1 s and then changes from 48 to 16 kHz completes a guided test
- [ ] Real USB mic: unplug it in Live (shown within 3 s, returns when plugged in), during a test, and during a take (file plays)
- [ ] Real Bluetooth headset, if one is available; if not, the PR and README say this is untested

## Issue: `--json` output and `micky record`
**`micky list --json`** prints `{"schema":1,"mics":[MicInfo...]}`. **`micky test --json`** prints the `SessionRecord` as saved, plus `"dir"`; with `--no-save` nothing is kept and `dir` is null. The other error codes are `no_mics`, `mic_not_found`, `ambiguous_mic`, `usage`, `cancelled`, `audio`, `io`, `wav`, `json` and `other` (`MickyError::code`); a wrong command line counts as `usage`. With no `MIC`, `test` uses all real mics and `record` uses the default one. A failure under `--json` prints `{"schema":1,"error":{"code":"permission_denied","message":"..."}}` on stdout with the usual exit code. JSON mode prints exactly one document.

Without the terminal app, `micky test` runs the same `EngineCore` test and prints the steps, countdown and text to read on stderr. Lines that change in place are shown only if stderr is a terminal. Pressing a stop key cancels the test (exit 1) and saves nothing.

**`micky record`** builds a `TakeRequest`; with `--optimise` it uses `latest_tuning` for each mic, or neutral tuning with a tip to run `micky test` first. `--preset` without `--optimise` is a usage error. The default output is `<data_dir>/recordings/<id>/`. Existing files are never overwritten: add `-2`, the same number for both files of a mic. `TakeTrack::create` does this, so takes in the app are safe too. On stderr it shows elapsed time and a level per mic.

**Stopping:** `--seconds`, or `Enter`, `q` or `Ctrl-C`. In a terminal, use crossterm raw mode and read keys, so `Ctrl-C` arrives as a key and files are finished properly; restore the terminal with a drop guard. SIGINT, SIGTERM and SIGHUP stop it in the same way (`signal-hook`, which crossterm brings along already); a second signal ends micky at once. `--seconds` counts recorded audio, not the time since the start. A take also ends when no audio arrived for 3 s, so losing every mic does not leave it hanging. Files are deleted again if no audio arrived at all, or if macOS sent only the zeros of a refused permission. If stdin is not a terminal, `--seconds` is required (exit 2 otherwise). If the process is killed, `WavStream`'s flush every second leaves playable files.

Remove the hidden `capture` command, now covered by `record`. Keep `analyse` and `optimise` hidden for debugging.

Files: `src/cli.rs`, `src/cli/{test,record,terminal}.rs`, `src/main.rs`, `src/take.rs`, `tests/cli.rs`

- [ ] `tests/cli.rs` runs the real binary for `--help`, `list --json` and usage errors; it passes on CI with no mic
- [ ] Handlers take a backend and writers, so `test --json` and `record` are tested with `FakeBackend`, including permission denied, no mic and an ambiguous name
- [ ] stdout parses as exactly one JSON document in success and failure
- [ ] JSON field names are pinned by a test, so a rename cannot slip through
- [ ] On the real mics: `micky record --optimise`, stopped with `Ctrl-C`, leaves two playable files per mic and a normal prompt
- [ ] `micky record --seconds 5 < /dev/null` works from a script

## Issue: README, licence, install steps and v0.1.0 tag
**README**, for someone who has never seen the project: what it does and a screenshot; install (`cargo install --path .`, Rust 1.88 or later, macOS only); first run and the mic permission, including multiplexers; a tour of the six screens; the three commands with one example each; how the score works, with the points table; what the optimiser does and that it changes only micky's recordings, not Zoom or Teams; where recordings are stored and how to delete them; troubleshooting (silent mic, denied permission, closed lid, idle virtual input, Bluetooth quality); known limits.

**Licence:** MIT in `LICENSE`, unless the user chooses otherwise, and `license = "MIT"` in `Cargo.toml`. Set `publish = false` while the repo is private. nnnoiseless is BSD-3-Clause, which requires its notice to ship with binaries, so add `THIRD_PARTY.md` with that notice and the licences of the other dependencies.

**Release build:** `[profile.release] lto = "thin"`, `codegen-units = 1`, `strip = true`. Set version `0.1.0` and add `CHANGELOG.md`. The executor prepares all of this; the coordinator makes the tag and any GitHub release after the checks below.

The screenshot is a text dump of the Compare screen, made from generated sounds. `tests/readme.rs` and a test in `compare.rs` fail when the keys, commands, options or that screen no longer match the README. `THIRD_PARTY.md` lists the crates in macOS builds with their notices; update it when `Cargo.lock` changes.

Files: `README.md`, `LICENSE`, `THIRD_PARTY.md`, `CHANGELOG.md`, `Cargo.toml`, `tests/readme.rs`

- [ ] Following only the README in a fresh clone gives a working `micky`
- [ ] Every command and key in the README matches `--help` and `KEYS`
- [ ] The screenshot and examples hold no personal data or recordings, and `git ls-files` lists no `.wav`
- [ ] `micky --version` prints 0.1.0
- [ ] The user has confirmed the licence
- [ ] `v0.1.0` is tagged by the coordinator on a green `main`

## How to test
- `cargo test` runs everything that needs no hardware, including `tests/cli.rs`.
- Before the tag, by hand on this Mac: allow and deny permission, one full guided test on both mics, listen back, a 10-minute optimised take, unplugging the USB mic in each mode, and a run inside herdr.

## Done when
All four issues are closed, CI is green, the manual pass above is recorded in the PR, and `v0.1.0` is tagged.
