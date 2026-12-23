//! Plays the recordings of a test, switching between mics without a jump in time or loudness.

use std::path::{Component, Path};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::dsp::loudness::integrated_lufs;
use crate::dsp::{amp_to_db, db_to_amp};
use crate::error::{MickyError, Result};
use crate::guided::aligned_file;
use crate::optimiser::resample::resample_all;
use crate::types::SessionRecord;
use crate::wav::read_wav;

/// Quiet enough that few voices need more than a small shared reduction.
const TARGET_LUFS: f32 = -20.0;
const MAX_PEAK_DB: f32 = -1.0;
/// 10 ms.
const FADES_PER_SEC: u32 = 100;
const NO_SEEK: u64 = u64::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Version {
    Original,
    Optimised,
}

#[derive(Clone)]
pub struct PlayTrack {
    pub original: Arc<[f32]>,
    pub optimised: Option<Arc<[f32]>>,
    pub gain_original: f32,
    pub gain_optimised: f32,
}

impl PlayTrack {
    pub fn new(original: Vec<f32>, optimised: Option<Vec<f32>>) -> Self {
        PlayTrack {
            original: original.into(),
            optimised: optimised.map(Into::into),
            gain_original: 1.0,
            gain_optimised: 1.0,
        }
    }
}

/// Makes every version of every mic equally loud. The louder one always seems better.
pub fn match_gains(tracks: &mut [PlayTrack], rate: u32) {
    let mut max_peak = 0f32;
    let mut gain_for = |x: &[f32]| {
        // Silence has no loudness to change.
        let gain = integrated_lufs(x, rate).map_or(1.0, |lufs| db_to_amp(TARGET_LUFS - lufs));
        let peak = x.iter().fold(0f32, |max, s| max.max(s.abs()));
        max_peak = max_peak.max(peak * gain);
        gain
    };
    for track in tracks.iter_mut() {
        track.gain_original = gain_for(&track.original);
        if let Some(optimised) = &track.optimised {
            track.gain_optimised = gain_for(optimised);
        }
    }
    // One amount for all, so they stay matched.
    let too_loud = (amp_to_db(max_peak) - MAX_PEAK_DB).max(0.0);
    let shared = db_to_amp(-too_loud);
    for track in tracks {
        track.gain_original *= shared;
        track.gain_optimised *= shared;
    }
}

/// The recordings of a session, ready to play.
pub struct Loaded {
    pub tracks: Vec<PlayTrack>,
    /// For each track, its position in `SessionRecord::mics`. Mics without a recording are left
    /// out.
    pub mics: Vec<usize>,
    pub rate: u32,
}

/// Reads a session's files, converts them to `rate` and matches their loudness. Takes a moment, so
/// it does not belong on the thread that draws.
pub fn load(dir: &Path, session: &SessionRecord, rate: u32) -> Result<Loaded> {
    let read = |file: &str| {
        // The names come from a file that anybody could have changed.
        let mut parts = Path::new(file).components();
        let is_inside = parts.all(|part| matches!(part, Component::Normal(_)));
        let (samples, from) = read_wav(&dir.join(file)).ok().filter(|_| is_inside)?;
        resample_all(&samples, from, rate).ok()
    };
    let track = |i: usize| {
        let mic = &session.mics[i];
        let aligned = aligned_file(&mic.original_file);
        let original = read(&aligned).or_else(|| read(&mic.original_file))?;
        let optimised = mic.optimised_file.as_deref().and_then(read);
        Some((i, PlayTrack::new(original, optimised)))
    };
    let found: Vec<_> = std::thread::scope(|scope| {
        let track = &track;
        let workers: Vec<_> = (0..session.mics.len())
            .map(|i| scope.spawn(move || track(i)))
            .collect();
        let found = workers.into_iter().filter_map(|w| w.join().ok().flatten());
        found.collect()
    });
    if found.is_empty() {
        let message = "the recordings of this test are missing";
        return Err(MickyError::Other(message.into()));
    }
    let (mics, mut tracks): (Vec<_>, Vec<_>) = found.into_iter().unzip();
    match_gains(&mut tracks, rate);
    Ok(Loaded { tracks, mics, rate })
}

/// What the app and the audio callback tell each other. Neither ever waits for the other.
pub struct PlayerShared {
    /// Track times two, plus one for the optimised version. One value, so they change together.
    selected: AtomicUsize,
    playing: AtomicBool,
    /// In frames, as are the seek targets.
    position: AtomicU64,
    seek: AtomicU64,
    failed: AtomicBool,
}

impl Default for PlayerShared {
    fn default() -> Self {
        PlayerShared {
            selected: AtomicUsize::new(0),
            playing: AtomicBool::new(false),
            position: AtomicU64::new(0),
            seek: AtomicU64::new(NO_SEEK),
            failed: AtomicBool::new(false),
        }
    }
}

impl PlayerShared {
    pub fn select(&self, track: usize, version: Version) {
        let version = usize::from(version == Version::Optimised);
        self.selected.store(track * 2 + version, Ordering::Release);
    }

    pub fn set_playing(&self, playing: bool) {
        self.playing.store(playing, Ordering::Release);
    }

    pub fn seek(&self, frame: u64) {
        self.seek.store(frame, Ordering::Release);
    }

    /// Where it is, or where it is about to go.
    pub fn position(&self) -> u64 {
        // In this order: the callback changes the position first and then forgets the target.
        match self.seek.load(Ordering::Acquire) {
            NO_SEEK => self.position.load(Ordering::Acquire),
            target => target,
        }
    }
}

/// One thing that can be heard.
#[derive(Clone, Copy, PartialEq)]
struct Voice {
    selected: usize,
    position: usize,
    /// If not, it is silent and stands still.
    is_playing: bool,
}

/// Fills the output's buffers. Every change is a short crossfade from one voice to another, so
/// nothing clicks. Never allocates, locks or waits.
pub struct PlayerCore {
    tracks: Vec<PlayTrack>,
    shared: Arc<PlayerShared>,
    voice: Voice,
    /// The voice that is fading out, with the frames it has left.
    old: Voice,
    fade_left: usize,
    fade_len: usize,
    seek: Option<usize>,
    len: usize,
}

impl PlayerCore {
    pub fn new(tracks: Vec<PlayTrack>, rate: u32, shared: Arc<PlayerShared>) -> Self {
        let voice = Voice {
            selected: 0,
            position: 0,
            is_playing: false,
        };
        PlayerCore {
            len: length(&tracks),
            tracks,
            shared,
            voice,
            old: voice,
            fade_left: 0,
            fade_len: (rate / FADES_PER_SEC).max(1) as usize,
            seek: None,
        }
    }

    pub fn fill(&mut self, out: &mut [f32], channels: usize) {
        let selected = self.shared.selected.load(Ordering::Acquire);
        let is_playing = self.shared.playing.load(Ordering::Acquire);
        let target = self.shared.seek.load(Ordering::Acquire);
        if target != NO_SEEK {
            self.seek = Some(usize::try_from(target).unwrap_or(0));
            self.shared.position.store(target, Ordering::Release);
            // Fails if there is a newer target already, which then has its turn next time.
            let seek = &self.shared.seek;
            let _ = seek.compare_exchange(target, NO_SEEK, Ordering::AcqRel, Ordering::Relaxed);
        }

        for frame in out.chunks_mut(channels.max(1)) {
            if self.fade_left == 0 {
                self.change_to(selected, is_playing);
            }
            let mut sample = self.sample(self.voice);
            if self.fade_left > 0 {
                let old = self.fade_left as f32 / self.fade_len as f32;
                sample = sample * (1.0 - old) + self.sample(self.old) * old;
                self.fade_left -= 1;
            }
            frame.fill(sample);
            for voice in [&mut self.voice, &mut self.old] {
                voice.position += usize::from(voice.is_playing);
            }
        }
        let position = self.seek.unwrap_or(self.voice.position);
        self.shared
            .position
            .store(position as u64, Ordering::Release);
    }

    fn change_to(&mut self, selected: usize, is_playing: bool) {
        let is_at_end = self.voice.position + self.fade_len >= self.len;
        let position = match self.seek.take() {
            Some(target) if target < self.len => target,
            None if !is_at_end => self.voice.position,
            _ => 0,
        };
        let new = Voice {
            selected,
            position,
            is_playing,
        };
        if new == self.voice {
            return;
        }
        if new.is_playing || self.voice.is_playing {
            self.old = self.voice;
            self.fade_left = self.fade_len;
        }
        self.voice = new;
    }

    fn sample(&self, voice: Voice) -> f32 {
        let track = self.tracks.get(voice.selected / 2);
        let Some(track) = track.filter(|_| voice.is_playing) else {
            return 0.0;
        };
        let (samples, gain) = match &track.optimised {
            Some(optimised) if voice.selected % 2 == 1 => (optimised, track.gain_optimised),
            _ => (&track.original, track.gain_original),
        };
        samples.get(voice.position).map_or(0.0, |s| s * gain)
    }
}

fn length(tracks: &[PlayTrack]) -> usize {
    tracks.iter().map(|t| t.original.len()).max().unwrap_or(0)
}

fn output() -> Result<(cpal::Device, cpal::SupportedStreamConfig)> {
    let device = cpal::default_host().default_output_device();
    let device = device.ok_or_else(|| MickyError::Other("there is no sound output".into()))?;
    let config = device.default_output_config()?;
    Ok((device, config))
}

/// The rate that tracks need for `Player::open`.
pub fn output_rate() -> Result<u32> {
    Ok(output()?.1.sample_rate())
}

/// Plays on the Mac's default output. Starts paused, on the first original.
pub struct Player {
    shared: Arc<PlayerShared>,
    rate: u32,
    len: usize,
    _stream: cpal::Stream,
    /// Keeps the audio alive longer than the callback does, so it is never freed there.
    _tracks: Vec<PlayTrack>,
}

impl Player {
    /// Close all mics first, or they hear it.
    pub fn open(tracks: Vec<PlayTrack>, rate: u32) -> Result<Self> {
        let (device, config) = output()?;
        if config.sample_rate() != rate {
            let message = "the sound output changed its sample rate, please try again";
            return Err(MickyError::Other(message.into()));
        }
        let shared = Arc::new(PlayerShared::default());
        let mut core = PlayerCore::new(tracks.clone(), rate, shared.clone());
        let channels = usize::from(config.channels());
        let on_error = shared.clone();
        let stream = device.build_output_stream(
            config.config(),
            move |out: &mut [f32], _: &cpal::OutputCallbackInfo| core.fill(out, channels),
            move |error: cpal::Error| {
                // A late buffer is no reason to stop.
                if error.kind() != cpal::ErrorKind::Xrun {
                    on_error.failed.store(true, Ordering::Release);
                }
            },
            None,
        )?;
        stream.play()?;
        Ok(Player {
            shared,
            rate,
            len: length(&tracks),
            _stream: stream,
            _tracks: tracks,
        })
    }

    pub fn select(&self, track: usize, version: Version) {
        self.shared.select(track, version);
    }

    pub fn set_playing(&self, playing: bool) {
        self.shared.set_playing(playing);
    }

    /// Moves by some seconds. Going past the end starts again at the beginning.
    pub fn skip(&self, secs: f64) {
        let target = self.position() + secs;
        let frame = (target.max(0.0) * f64::from(self.rate)) as u64;
        self.shared
            .seek(if frame < self.len as u64 { frame } else { 0 });
    }

    /// In seconds.
    pub fn position(&self) -> f64 {
        self.shared.position() as f64 / f64::from(self.rate)
    }

    pub fn duration(&self) -> f64 {
        self.len as f64 / f64::from(self.rate)
    }

    /// Whether the output is gone, for example unplugged.
    pub fn has_failed(&self) -> bool {
        self.shared.failed.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth::{sine, speech_like, voice_like, white_noise};
    use crate::testing::TempDir;
    use crate::tui::screens::compare::tests::{result, session};
    use crate::wav::write_wav;

    const RATE: u32 = 48_000;
    const FADE: usize = 480;

    /// Two mics with different tones, the first with an optimised version.
    fn tones(secs: f32) -> Vec<PlayTrack> {
        let tone = |hz, db| sine(hz, db, RATE, secs);
        vec![
            PlayTrack::new(tone(300.0, -12.0), Some(tone(500.0, -15.0))),
            PlayTrack::new(tone(400.0, -18.0), None),
        ]
    }

    fn player(tracks: Vec<PlayTrack>) -> (PlayerCore, Arc<PlayerShared>) {
        let shared = Arc::new(PlayerShared::default());
        (PlayerCore::new(tracks, RATE, shared.clone()), shared)
    }

    fn play(core: &mut PlayerCore, frames: usize) -> Vec<f32> {
        let mut out = vec![0.0; frames];
        // An odd size, so that fades cross the ends of buffers.
        out.chunks_mut(331).for_each(|block| core.fill(block, 1));
        out
    }

    fn steepest(x: &[f32]) -> f32 {
        x.windows(2)
            .fold(0f32, |max, w| max.max((w[1] - w[0]).abs()))
    }

    #[test]
    fn all_versions_are_equally_loud_and_none_too_loud() {
        for scale in [0.05f32, 1.0] {
            let voice = |db, seed| {
                let x = speech_like(db, RATE, 4.0, seed);
                x.iter().map(|s| s * scale).collect::<Vec<_>>()
            };
            let mut spiky = voice(-30.0, 3);
            spiky[50_000] = 0.9;
            let mut tracks = vec![
                PlayTrack::new(voice(-15.0, 1), Some(voice(-35.0, 2))),
                PlayTrack::new(spiky, Some(voice_like(-28.0, RATE, 4.0))),
                PlayTrack::new(vec![0.0; 100_000], None),
            ];
            match_gains(&mut tracks, RATE);
            let mut loudness = Vec::new();
            for track in &tracks {
                let versions = [
                    (Some(&track.original), track.gain_original),
                    (track.optimised.as_ref(), track.gain_optimised),
                ];
                for (samples, gain) in versions {
                    let played = samples.map_or(vec![], |x| x.iter().map(|s| s * gain).collect());
                    let peak = played.iter().fold(0f32, |max, s| max.max(s.abs()));
                    assert!(amp_to_db(peak) < -0.999, "{}", amp_to_db(peak));
                    loudness.extend(integrated_lufs(&played, RATE));
                }
            }
            assert_eq!(loudness.len(), 4);
            let spread = |pick: fn(f32, f32) -> f32| loudness.iter().copied().reduce(pick).unwrap();
            assert!(spread(f32::max) - spread(f32::min) < 0.5, "{loudness:?}");
            assert!(spread(f32::max) < TARGET_LUFS + 0.1);
        }
        // Nothing in the way: the target itself.
        let mut quiet = vec![PlayTrack::new(sine(997.0, -40.0, RATE, 2.0), None)];
        match_gains(&mut quiet, RATE);
        assert!((amp_to_db(quiet[0].gain_original) - 20.0).abs() < 0.1);
    }

    #[test]
    fn it_starts_paused_and_plays_the_selected_version_with_its_gain() {
        let mut tracks = tones(1.0);
        tracks[0].gain_optimised = 0.5;
        let (mut core, shared) = player(tracks.clone());
        assert!(play(&mut core, 2_000).iter().all(|s| *s == 0.0));
        assert_eq!(shared.position(), 0);

        shared.set_playing(true);
        shared.select(0, Version::Optimised);
        let out = play(&mut core, 2_000);
        let want = &tracks[0].optimised.as_ref().unwrap()[FADE..2_000];
        assert!(out[FADE..].iter().zip(want).all(|(a, b)| *a == b * 0.5));
        assert_eq!(shared.position(), 2_000);
        // There is none for the second mic, which must not end in silence.
        shared.select(1, Version::Optimised);
        let out = play(&mut core, 2_000);
        assert_eq!(out[FADE..], tracks[1].original[2_000 + FADE..4_000]);
    }

    #[test]
    fn no_change_makes_a_click() {
        let tracks = tones(1.0);
        let steepest_tone = steepest(tracks[0].optimised.as_ref().unwrap());
        // During a fade the loudness changes a little from sample to sample as well.
        let limit = steepest_tone.max(steepest(&tracks[0].original)) + 0.7 / FADE as f32;
        type Change = fn(&PlayerShared);
        let changes: [(&str, Change); 7] = [
            ("play", |s| s.set_playing(true)),
            ("other mic", |s| s.select(1, Version::Original)),
            ("other version", |s| s.select(0, Version::Optimised)),
            ("seek", |s| s.seek(20_011)),
            ("seek and switch", |s| {
                s.seek(30_029);
                s.select(0, Version::Original);
            }),
            ("pause", |s| s.set_playing(false)),
            ("play again", |s| s.set_playing(true)),
        ];
        // Also with changes that come faster than a fade.
        for frames in [100, 331, 1_500] {
            let (mut core, shared) = player(tracks.clone());
            let mut out = Vec::new();
            for (name, change) in &changes {
                change(&shared);
                out.extend(play(&mut core, frames));
                assert!(
                    steepest(&out) <= limit,
                    "{name} after {frames}: {}",
                    steepest(&out)
                );
            }
            // And over the end, back to the start.
            out.extend(play(&mut core, 60_000));
            assert!(steepest(&out) <= limit, "end: {}", steepest(&out));
        }
    }

    #[test]
    fn pausing_and_seeking_keep_the_place() {
        let (mut core, shared) = player(tones(1.0));
        shared.set_playing(true);
        play(&mut core, 5_000);
        shared.set_playing(false);
        play(&mut core, 3_000);
        assert_eq!(shared.position(), 5_000);
        shared.seek(10_000);
        assert_eq!(shared.position(), 10_000, "known before the next buffer");
        assert!(play(&mut core, 1_000).iter().all(|s| *s == 0.0));
        shared.set_playing(true);
        let out = play(&mut core, 1_000);
        assert_eq!(out[FADE..], tones(1.0)[0].original[10_000 + FADE..11_000]);
        // A seek that arrives in the middle of a fade is not lost.
        shared.select(1, Version::Original);
        play(&mut core, 100);
        shared.seek(40_000);
        play(&mut core, 100);
        assert_eq!(shared.position(), 40_000);
        play(&mut core, 1_000);
        assert_eq!(shared.position(), 40_000 + 1_000 - (FADE as u64 - 200));
    }

    #[test]
    fn it_starts_again_at_the_end() {
        let (mut core, shared) = player(tones(1.0));
        shared.set_playing(true);
        play(&mut core, 48_000);
        // The last 10 ms are faded into the first.
        assert_eq!(shared.position(), FADE as u64);
        shared.seek(1_000_000);
        play(&mut core, 1_000);
        assert_eq!(shared.position(), 1_000);
    }

    #[test]
    fn every_channel_gets_the_same() {
        for channels in [1, 2, 6] {
            let (mut core, shared) = player(tones(1.0));
            shared.set_playing(true);
            let mut out = vec![9.0; 2_000 * channels];
            core.fill(&mut out, channels);
            let (mut mono, shared) = player(tones(1.0));
            shared.set_playing(true);
            let mut want = vec![0.0; 2_000];
            mono.fill(&mut want, 1);
            for (frame, want) in out.chunks(channels).zip(want) {
                assert!(frame.iter().all(|s| *s == want));
            }
        }
    }

    #[test]
    fn odd_tracks_are_safe() {
        for tracks in [
            vec![],
            vec![PlayTrack::new(vec![], None)],
            vec![PlayTrack::new(vec![0.1; 100], None)],
        ] {
            let (mut core, shared) = player(tracks);
            shared.set_playing(true);
            shared.select(5, Version::Optimised);
            play(&mut core, 2_000);
            shared.select(0, Version::Original);
            assert!(play(&mut core, 2_000).iter().all(|s| s.abs() <= 0.11));
        }
    }

    #[test]
    fn a_session_is_loaded_from_its_files() {
        let dir = TempDir::new();
        let mut test = session(
            ["a", "b", "c"]
                .map(|n| result(n, -25.0, -60.0, false))
                .to_vec(),
        );
        test.mics[1].optimised_file = Some("b.optimised.wav".into());
        assert!(load(dir.path(), &test, RATE).is_err());

        let write = |file: &str, db, rate| {
            write_wav(&dir.path().join(file), &white_noise(db, rate, 1.0, 1), rate).unwrap();
        };
        std::fs::create_dir(dir.path().join("aligned")).unwrap();
        write("a.wav", -30.0, 16_000);
        write("b.wav", -30.0, 48_000);
        write("aligned/b.wav", -40.0, 48_000);
        write("b.optimised.wav", -20.0, 48_000);
        let loaded = load(dir.path(), &test, 44_100).unwrap();
        assert_eq!((loaded.mics, loaded.rate), (vec![0, 1], 44_100));
        assert!(loaded.tracks.iter().all(|t| t.original.len() == 44_100));
        assert!(loaded.tracks[0].optimised.is_none() && loaded.tracks[1].optimised.is_some());
        // The lined up file was taken: it is 10 dB quieter, which the gain makes up for.
        let gain = loaded.tracks[1].gain_original / loaded.tracks[1].gain_optimised;
        assert!((amp_to_db(gain) - 20.0).abs() < 0.1);

        // A changed session file cannot make it read somewhere else.
        test.mics[0].original_file = "../a.wav".into();
        test.mics[1].original_file = dir.path().join("b.wav").to_str().unwrap().into();
        assert!(load(&dir.path().join("aligned"), &test, RATE).is_err());
    }
}
