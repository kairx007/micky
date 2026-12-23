//! Recording several mics at the same time.

use crate::capture::MicCapture;
use crate::devices::AudioBackend;
use crate::error::{MickyError, Result};
use crate::types::{MicInfo, Recording, StreamState, TimeMark};

/// One track per mic. Nothing happens in the background: call `poll` about every 20 ms, and never
/// less often than the 2 s that the capture rings hold.
pub struct MultiRecorder {
    tracks: Vec<Track>,
    keep: bool,
}

struct Track {
    capture: MicCapture,
    samples: Vec<f32>,
    marks: Vec<TimeMark>,
    /// Device frames read so far, and how many of them came before this recording.
    read: u64,
    base: u64,
    dropped_before: u64,
}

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
                Ok(capture) => tracks.push(Track {
                    capture,
                    samples: Vec::new(),
                    marks: Vec::new(),
                    read: 0,
                    base: 0,
                    dropped_before: 0,
                }),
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
            let new = track
                .capture
                .source
                .drain(&mut track.samples, &mut track.marks);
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
    }

    /// `true` starts a new recording at frame 0 with the next audio polled. `false` is for
    /// monitoring: audio only passes through `on_block`, so memory does not grow.
    pub fn keep_audio(&mut self, keep: bool) {
        self.keep = keep;
        for track in &mut self.tracks {
            track.samples = Vec::new();
            track.marks = Vec::new();
            track.base = track.read;
            track.dropped_before = track.capture.source.dropped_frames();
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
        self.tracks[track].capture.source.xruns()
    }

    /// The open mics, in track order, with the rates they were really opened with.
    pub fn mics(&self) -> Vec<MicInfo> {
        self.tracks.iter().map(|t| t.capture.mic.clone()).collect()
    }

    pub fn states(&self) -> Vec<StreamState> {
        self.tracks
            .iter()
            .map(|t| t.capture.source.state())
            .collect()
    }

    /// Reads what is left, then stops all mics. A lost mic keeps the audio it delivered.
    pub fn stop(mut self) -> Vec<Recording> {
        self.poll(&mut |_, _| {});
        self.tracks
            .into_iter()
            .map(|t| Recording {
                dropped_frames: t.dropped(),
                state: t.capture.source.state(),
                mic: t.capture.mic,
                samples: t.samples,
                marks: t.marks,
            })
            .collect()
    }
}

impl Track {
    fn dropped(&self) -> u64 {
        self.capture.source.dropped_frames() - self.dropped_before
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::fake::FakeBackend;
    use crate::devices::tests::mic;
    use crate::synth::white_noise;
    use crate::types::Transport;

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
