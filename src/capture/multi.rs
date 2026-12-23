//! Recording several mics at the same time.

use crate::capture::MicCapture;
use crate::devices::AudioBackend;
use crate::error::{MickyError, Result};
use crate::types::{MicInfo, Recording, StreamState, TimeMark, Transport};

/// One track per mic. Nothing happens in the background: call `poll` about every 20 ms, and never
/// less often than the 2 s that the capture rings hold.
pub struct MultiRecorder {
    tracks: Vec<Track>,
    keep: bool,
}

struct Track {
    /// With the rate the mic was opened with last.
    mic: MicInfo,
    /// `None` after reopening failed.
    capture: Option<MicCapture>,
    /// What to report while there is no capture.
    last_state: StreamState,
    samples: Vec<f32>,
    marks: Vec<TimeMark>,
    /// Device frames read so far, and how many of them came before this recording.
    read: u64,
    base: u64,
    dropped_before: u64,
    /// Polls in a row without audio.
    idle: u32,
}

/// 2 s without audio from one mic while others deliver means that it is gone. Some drivers stop
/// without an error.
const MAX_IDLE: u32 = 100;
/// A headset needs time to switch to call mode before its first audio.
const MAX_IDLE_BLUETOOTH_START: u32 = 200;
/// Another mic that delivered this recently counts as delivering.
const RECENT: u32 = 25;

impl MultiRecorder {
    /// Opens every mic and starts keeping audio. The second value lists the mics that failed; it
    /// is an error only if none opens.
    pub fn start(
        backend: &dyn AudioBackend,
        mics: &[MicInfo],
    ) -> Result<(Self, Vec<(MicInfo, MickyError)>)> {
        let (mut tracks, mut failed) = (Vec::new(), Vec::new());
        for mic in mics {
            match backend.open(mic) {
                Ok(capture) => tracks.push(Track::new(capture)),
                Err(e) => failed.push((mic.clone(), e)),
            }
        }
        if tracks.is_empty() {
            // A refused permission explains all the others, so it is the one to report.
            let denied = failed
                .iter()
                .position(|(_, e)| matches!(e, MickyError::PermissionDenied));
            return Err(match failed.is_empty() {
                true => MickyError::NoMics,
                false => failed.swap_remove(denied.unwrap_or(0)).1,
            });
        }
        Ok((MultiRecorder { tracks, keep: true }, failed))
    }

    /// Drains all mics and calls `on_block(track, new_samples)` for each one with new audio.
    pub fn poll(&mut self, on_block: &mut dyn FnMut(usize, &[f32])) {
        for (i, track) in self.tracks.iter_mut().enumerate() {
            let (first_sample, first_mark) = (track.samples.len(), track.marks.len());
            let Some(capture) = &mut track.capture else {
                continue;
            };
            let new = capture.source.drain(&mut track.samples, &mut track.marks);
            track.idle = if new > 0 { 0 } else { track.idle + 1 };
            track.read += new as u64;
            for mark in &mut track.marks[first_mark..] {
                mark.frame -= track.base;
            }
            if new > 0 {
                on_block(i, &track.samples[first_sample..]);
            }
            if !self.keep {
                track.samples.clear();
                track.marks.clear();
            }
        }
        self.find_stalled();
    }

    fn find_stalled(&self) {
        let is_running = |t: &Track| t.state() == StreamState::Running;
        for (i, track) in self.tracks.iter().enumerate() {
            let is_starting = track.read == 0 && track.mic.transport == Transport::Bluetooth;
            let limit = match is_starting {
                true => MAX_IDLE_BLUETOOTH_START,
                false => MAX_IDLE,
            };
            let mut others = self.tracks.iter().enumerate().filter(|(j, _)| *j != i);
            // A mic that changed its rate has its own explanation.
            if is_running(track)
                && track.idle >= limit
                && others.any(|(_, t)| is_running(t) && t.idle < RECENT)
                && let Some(capture) = &track.capture
            {
                capture.source.set_state(StreamState::Lost);
            }
        }
    }

    /// Closes a mic and opens it again, at whatever rate it has now. Its audio so far is
    /// forgotten. If it fails, the mic stays closed and keeps its state.
    pub fn reopen(&mut self, track: usize, backend: &dyn AudioBackend) -> Result<()> {
        let track = &mut self.tracks[track];
        track.last_state = track.state();
        // First, because a mic must not be opened twice.
        track.capture = None;
        *track = Track::new(backend.open(&track.mic)?);
        Ok(())
    }

    /// `true` starts a new recording at frame 0 with the next audio polled. `false` is for
    /// monitoring: audio only passes through `on_block`, so memory does not grow.
    pub fn keep_audio(&mut self, keep: bool) {
        self.keep = keep;
        for track in &mut self.tracks {
            track.samples = Vec::new();
            track.marks = Vec::new();
            track.base = track.read;
            track.dropped_before = track.dropped_ever();
        }
    }

    /// Frames stored in this recording, including zeros put in for dropped audio.
    pub fn frames(&self, track: usize) -> u64 {
        self.tracks[track].samples.len() as u64
    }

    /// Frames dropped during this recording because `poll` came too late.
    pub fn dropped_frames(&self, track: usize) -> u64 {
        self.tracks[track].dropped()
    }

    /// Overloads the system reported since the mic was opened.
    pub fn xruns(&self, track: usize) -> u32 {
        let capture = self.tracks[track].capture.as_ref();
        capture.map_or(0, |c| c.source.xruns())
    }

    /// The open mics, in track order, with the rates they were really opened with.
    pub fn mics(&self) -> Vec<MicInfo> {
        self.tracks.iter().map(|t| t.mic.clone()).collect()
    }

    pub fn states(&self) -> Vec<StreamState> {
        self.tracks.iter().map(Track::state).collect()
    }

    /// Reads what is left, then stops all mics. A lost mic keeps the audio it delivered.
    pub fn stop(mut self) -> Vec<Recording> {
        self.poll(&mut |_, _| {});
        self.tracks
            .into_iter()
            .map(|t| Recording {
                dropped_frames: t.dropped(),
                state: t.state(),
                mic: t.mic,
                samples: t.samples,
                marks: t.marks,
            })
            .collect()
    }
}

impl Track {
    fn new(capture: MicCapture) -> Self {
        Track {
            mic: capture.mic.clone(),
            capture: Some(capture),
            last_state: StreamState::Running,
            samples: Vec::new(),
            marks: Vec::new(),
            read: 0,
            base: 0,
            dropped_before: 0,
            idle: 0,
        }
    }

    fn state(&self) -> StreamState {
        let capture = self.capture.as_ref();
        capture.map_or(self.last_state, |c| c.source.state())
    }

    fn dropped_ever(&self) -> u64 {
        let capture = self.capture.as_ref();
        capture.map_or(0, |c| c.source.dropped_frames())
    }

    fn dropped(&self) -> u64 {
        self.dropped_ever().saturating_sub(self.dropped_before)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::fake::FakeBackend;
    use crate::devices::tests::mic;
    use crate::synth::white_noise;

    #[test]
    fn a_mic_that_stops_silently_counts_as_lost() {
        let usb = |id| {
            (
                mic(id, id, Transport::Usb),
                white_noise(-20.0, 48_000, 9.0, 1),
            )
        };
        let headset = (mic("h", "h", Transport::Bluetooth), vec![0.1; 500_000]);
        let fake = FakeBackend::new(vec![usb("a"), usb("b"), headset]);
        let mics = fake.list().unwrap().mics;
        let (mut rec, _) = MultiRecorder::start(&fake, &mics).unwrap();
        let mut run = |polls: u32| {
            for _ in 0..polls {
                fake.pump(960);
                rec.poll(&mut |_, _| {});
            }
            rec.states()
        };
        use StreamState::*;
        fake.stall(2, true);
        run(10);
        fake.stall(1, true);
        assert_eq!(run(99), [Running, Running, Running]);
        assert_eq!(run(1), [Running, Lost, Running]);
        // The headset has not delivered anything yet, and gets longer.
        assert_eq!(run(89), [Running, Lost, Running]);
        assert_eq!(run(1), [Running, Lost, Lost]);
        // With nothing to compare with, it may be the whole system that is busy.
        fake.stall(0, true);
        assert_eq!(run(300)[0], Running);
    }

    #[test]
    fn reopening_takes_the_new_rate_or_leaves_the_mic_closed() {
        let (fake, mics, _) = two();
        let (mut rec, _) = MultiRecorder::start(&fake, &mics).unwrap();
        fake.pump(960);
        rec.poll(&mut |_, _| {});
        fake.change_rate(1, 16_000, vec![0.5; 16_000]);
        fake.fail_open(1, Some(cpal::ErrorKind::DeviceBusy));
        assert!(rec.reopen(1, &fake).is_err());
        assert!(!fake.is_open(1));
        fake.pump(960);
        rec.poll(&mut |_, _| {});
        assert_eq!(rec.states()[1], StreamState::Invalidated);

        fake.fail_open(1, None);
        rec.reopen(1, &fake).unwrap();
        fake.pump(960);
        rec.poll(&mut |_, _| {});
        assert_eq!(rec.states(), [StreamState::Running; 2]);
        assert_eq!((rec.mics()[1].sample_rate, rec.frames(1)), (16_000, 320));
        assert_eq!(rec.stop()[1].samples, vec![0.5; 320]);
    }

    /// Two mics with 2 s of different audio each.
    fn two() -> (FakeBackend, Vec<MicInfo>, [Vec<f32>; 2]) {
        let mics = vec![
            mic("a", "Mic A", Transport::Usb),
            mic("b", "Mic B", Transport::BuiltIn),
        ];
        let audio = [1, 2].map(|seed| white_noise(-20.0, 48_000, 2.0, seed));
        let fake = FakeBackend::new(mics.iter().cloned().zip(audio.clone()).collect());
        (fake, mics, audio)
    }

    fn start(fake: &FakeBackend, mics: &[MicInfo]) -> MultiRecorder {
        let (rec, failed) = MultiRecorder::start(fake, mics).unwrap();
        assert!(failed.is_empty());
        rec
    }

    #[test]
    fn two_mics_record_together() {
        let (fake, mics, audio) = two();
        let mut rec = start(&fake, &mics);
        assert_eq!(rec.mics(), mics);
        let mut heard = [vec![], vec![]];
        for _ in 0..50 {
            fake.pump(960);
            rec.poll(&mut |track, new| heard[track].extend_from_slice(new));
        }
        fake.pump(100); // left for the final drain in `stop`
        assert_eq!(rec.frames(0), 48_000);
        let recs = rec.stop();
        for i in 0..2 {
            assert_eq!(recs[i].mic, mics[i]);
            assert_eq!(recs[i].samples, audio[i][..48_100]);
            assert_eq!(heard[i], audio[i][..48_000]);
            assert_eq!(recs[i].dropped_frames, 0);
            assert_eq!(recs[i].state, StreamState::Running);
            let marked: u64 = recs[i].marks.iter().map(|m| u64::from(m.len)).sum();
            assert_eq!(marked, 48_100);
        }
        assert!(!fake.is_open(0) && !fake.is_open(1));
    }

    #[test]
    fn one_mic_failing_to_open_does_not_stop_the_other() {
        let (fake, mics, audio) = two();
        fake.fail_open(0, Some(cpal::ErrorKind::DeviceBusy));
        let (rec, failed) = MultiRecorder::start(&fake, &mics).unwrap();
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].0, mics[0]);
        fake.pump(480);
        let recs = rec.stop();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].samples, audio[1][..480]);
    }

    #[test]
    fn no_mic_opening_is_an_error() {
        let (fake, mics, _) = two();
        fake.fail_open(0, Some(cpal::ErrorKind::DeviceBusy));
        fake.fail_open(1, Some(cpal::ErrorKind::PermissionDenied));
        let failure = |mics| MultiRecorder::start(&fake, mics).err();
        assert!(matches!(failure(&mics), Some(MickyError::PermissionDenied)));
        assert!(matches!(
            failure(&mics[..1]),
            Some(MickyError::Audio { .. })
        ));
        assert!(matches!(failure(&[]), Some(MickyError::NoMics)));
    }

    #[test]
    fn a_mic_lost_midway_keeps_its_audio() {
        let (fake, mics, audio) = two();
        let mut rec = start(&fake, &mics);
        fake.pump(4_800);
        rec.poll(&mut |_, _| {});
        fake.pump(1_000);
        fake.set_state(0, StreamState::Lost);
        fake.pump(4_800);
        rec.poll(&mut |_, _| {});
        assert_eq!(rec.states(), [StreamState::Lost, StreamState::Running]);
        let recs = rec.stop();
        assert_eq!(recs[0].samples, audio[0][..5_800]);
        assert_eq!(recs[0].state, StreamState::Lost);
        assert_eq!(recs[1].samples, audio[1][..10_600]);
    }

    #[test]
    fn dropped_audio_becomes_silence_in_place() {
        let (fake, mics, audio) = two();
        let rec = start(&fake, &mics);
        fake.pump(1_000);
        fake.drop_frames(1, 500);
        fake.pump(1_000);
        let recs = rec.stop();
        assert_eq!(recs[0].samples, audio[0][..2_000]);
        assert_eq!(recs[1].dropped_frames, 500);
        assert_eq!(recs[1].samples[..1_000], audio[1][..1_000]);
        assert_eq!(recs[1].samples[1_000..1_500], [0.0; 500]);
        assert_eq!(recs[1].samples[1_500..], audio[1][1_500..2_000]);
    }

    #[test]
    fn monitoring_stores_nothing_and_a_new_recording_starts_at_0() {
        let (fake, mics, audio) = two();
        let mut rec = start(&fake, &mics);
        rec.keep_audio(false);
        fake.drop_frames(0, 300);
        let mut heard = 0;
        for _ in 0..10 {
            fake.pump(480);
            rec.poll(&mut |track, new| heard += if track == 0 { new.len() } else { 0 });
            assert_eq!(rec.frames(0), 0);
        }
        assert_eq!(heard, 4_800);
        assert_eq!(rec.dropped_frames(0), 300);

        rec.keep_audio(true);
        fake.pump(960);
        rec.poll(&mut |_, _| {});
        assert_eq!(rec.frames(0), 960);
        let recs = rec.stop();
        assert_eq!(recs[0].samples, audio[0][4_800..5_760]);
        assert_eq!(recs[0].marks[0].frame, 0);
        assert_eq!(recs[0].dropped_frames, 0);
    }
}
