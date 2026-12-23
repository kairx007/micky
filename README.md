# micky

Find out which of your microphones sounds best. micky records all of them at the same time, measures them, suggests one and says why, and lets you compare them by ear. It can also record your voice and save a cleaned-up copy.

It runs in the terminal, on macOS only.

```text
micky  1 Devices  2 Live  3 Test  4 Compare  5 Listen  6 History
Best mic: USB Mic
USB Mic: 22.8 dB less background noise relative to your voice than Built-in Mic
(42 dB against 19.2 dB).
                ● USB Mic                       ▲ Built-in Mic
Score           100*                            59
Noise           -66.0 dB*                       -53.2 dB
Speech level    -24.0 dB*                       -34.0 dB
Speech-to-noise 42.0 dB*                        19.2 dB
Clipping        none                            none
Hum             none*                           -45 dB!
Voice range     50-16kHz*                       80-12.5kHz
┌ Tone of your voice, at equal loudness ───────────────────────────────────────┐
│                                                      ●●●●●●●●●●●●●●          │
│     ▲▲                      ●●●●●●●●●●●●●●●●●●●●●●●●●▲▲▲▲▲▲     ▲▲▲●●●       │
│       ▲▲▲   ●●●●●●●●●●●●●●●●▲▲▲▲▲▲                                    ●▲     │
│          ●●●▲▲                                                         ●●▲▲▲▲│
│       ●●●                                                                ●●●●│
│     ●●                                                                       │
│     ─────────────────────────────────────────────────────────────────────────│
│50 Hz                                  1 kHz                            20 kHz│
└──────────────────────────────────────────────────────────────────────────────┘

? Help  q Quit  ← → Choose mic  Enter Listen  t Test again  1-6 Switch screen
```

(Made from generated sounds, not from real mics.)

## Install

You need macOS and [Rust](https://rustup.rs) 1.88 or later.

```sh
git clone https://github.com/kairx007/micky.git
cd micky
cargo install --locked --path .
```

This puts `micky` into `~/.cargo/bin`. To remove it again, run `cargo uninstall micky`.

## First run

```sh
micky
```

The first time micky opens a mic, macOS asks whether your terminal app may use the microphone. Allow it. macOS gives this permission to the app that hosts the terminal, not to micky.

Inside a multiplexer such as tmux or herdr, the permission belongs to the app that started the multiplexer, which may not be the one you are looking at.

If you said no by mistake, see [Troubleshooting](#troubleshooting).

To compare your mics:

1. On **Devices**, move with the arrow keys and select mics with `Space`.
2. Press `3` for **Test**, put the mics at the same distance from your mouth, and press `Enter`.
3. Stay silent for 5 seconds, then read the text aloud for 10 seconds.
4. **Compare** opens with the result. Press `Enter` there to listen.

## The six screens

| Screen | What it does |
| --- | --- |
| 1 Devices | Lists your mics. Virtual inputs, such as the one Teams adds, are hidden until you press `v`. |
| 2 Live | Shows level, peak, clipping and spectrum of the selected mics while you speak. |
| 3 Test | Records silence, then speech, on all selected mics at once. |
| 4 Compare | Shows the measurements side by side, the suggested mic and the reason. |
| 5 Listen | Plays the recordings. Switch mics while they play: they are lined up and equally loud, so that louder does not pass for better. The blind test hides the names. |
| 6 History | Opens or deletes earlier tests. |

### Keys

| Where | Key | What it does |
| --- | --- | --- |
| Everywhere | `?` | Help |
| Everywhere | `q` | Quit |
| Everywhere | `1-6` | Switch screen |
| Everywhere | `Esc` | Close help or go back to Devices |
| Everywhere | `Ctrl-C` | Quit |
| Devices | `↑↓ kj` | Move |
| Devices | `Space` | Select |
| Devices | `Enter` | Live |
| Devices | `v` | Virtual mics |
| Devices | `r` | Refresh |
| Test | `Enter` | Start |
| Test | `Esc` | Cancel |
| Test | `p` | Preset |
| Compare | `← →` | Choose mic |
| Compare | `Enter` | Listen |
| Compare | `t` | Test again |
| Listen | `↑↓` | Switch mic |
| Listen | `o` | Original/optimised |
| Listen | `Space` | Play/pause |
| Listen | `← →` | Skip 2 s |
| Listen | `b` | Blind test |
| History | `↑↓ kj` | Move |
| History | `Enter` | Compare |
| History | `d y` | Delete |

## Commands

`MIC` is a part of a name or an id from `micky list --json`. Results go to stdout, everything else to stderr.

**List** your mics:

```sh
micky list
```

**Test** without the app. Without a `MIC` it takes all real mics:

```sh
micky test macbook usb --json
```

**Record** to WAV files, until you press `Enter`, `q` or `Ctrl-C`. Without a `MIC` it takes the default one:

```sh
micky record usb --optimise --preset natural --out interview
```

| Option | Commands | What it does |
| --- | --- | --- |
| `--all` | list | Shows virtual inputs too |
| `--json` | all | Prints one JSON document |
| `--no-save` | test | Keeps neither the recordings nor the result |
| `--preset` | test, record | `natural`, `clear-voice` (the default) or `noisy-room` |
| `--optimise` | record | Saves a cleaned-up copy as well |
| `--seconds` | record | Stops after this long. Needed in scripts, where there are no keys |
| `--out` | record | Saves to this folder. Existing files are never replaced |

Exit codes: 0 fine, 1 error, 2 wrong usage, 3 no permission, 4 no such mic. With `--json`, an error is a JSON document too:

```json
{"schema":1,"error":{"code":"mic_not_found","message":"…"}}
```

## How the score works

Each mic gets up to 100 points, always from the original recording and never from a cleaned-up one:

| Part | Points | All points for | No points for |
| --- | --- | --- | --- |
| Speech-to-noise | 40 | 40 dB or more | 10 dB or less |
| Frequency range | 20 | reaching 12 kHz | ending at 3.4 kHz, as on the phone |
| Clipping | 15 | none | 0.1 % of the samples or more |
| Speech level | 15 | -30 to -14 dBFS | below -50 or above -6 dBFS |
| Hum | 10 | none, or 50 dB below the voice | 20 dB or less below the voice |

In between, points rise evenly. Mics within 3 points of each other are a close call. Then the one with the higher speech-to-noise reading is suggested, but trust your ears.

Some mics have a noise gate: they switch themselves off while nobody speaks. Their background then looks quieter than it is while you talk. micky says so when it notices one.

The score is about one recording. A mic that is closer to you will do better, so keep the distances equal.

## What the optimiser does

It removes rumble, hum and background noise, evens out tone and volume, and keeps peaks from clipping. After a guided test, it is fitted to each mic. The original is always saved beside the cleaned-up file (`….optimised.wav`).

| Preset | For |
| --- | --- |
| `natural` | Light clean-up |
| `clear-voice` | Most recordings |
| `noisy-room` | Strong clean-up. It can make a voice sound thin |

It changes only what micky records. Zoom, Teams and other apps still get the plain sound of your mic.

## Your recordings

Everything stays on your Mac, in `~/Library/Application Support/micky`:

- `sessions` holds the guided tests, one folder each. Delete them on the History screen with `d`, then `y`.
- `recordings` holds what `micky record` saved without `--out`. Delete these folders in the Finder.

To delete everything, delete the `micky` folder. To keep the files elsewhere, set `MICKY_DATA_DIR`. One minute of one mic takes about 12 MB, and twice that with a cleaned-up copy.

## Troubleshooting

**"macOS is not allowing microphone access"**: open System Settings > Privacy & Security > Microphone, turn on your terminal app (or the app that started the multiplexer), then restart that app.

**A mic is on but completely silent**: look for a mute switch on the mic. The built-in mic of a MacBook is off while the lid is closed.

**A virtual input is silent**: it only carries sound while its app, such as Teams, is sending some.

**A Bluetooth headset sounds dull**: Bluetooth switches to call quality while its mic is on. That limits the recording, and also what you hear in the headset. For music or recording, use another mic.

**A mic is missing**: press `r` on Devices, or `v` if it is a virtual one. An unplugged mic comes back by itself on Devices and Live. During a test or a recording it does not: what it recorded until then is kept.

## Known limits

- macOS only.
- Bluetooth handling has been tested with simulated mics only, not with a real headset.
- Several channels of one mic are mixed into one.
- The suggestion covers voice only, not music.
- The text to read is in English. The measurements do not depend on the words.

## Licence

[MIT](LICENSE). The licences of the software micky is built from are in [THIRD_PARTY.md](THIRD_PARTY.md).
