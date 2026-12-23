//! The lock-free path from an audio callback to the rest of micky.
//!
//! Audio and time marks travel in two rings. The audio goes in first and its mark last, so a
//! visible mark means its audio is readable. A block that does not fit is dropped whole, and the
//! frame count still advances, so the reader can put silence exactly where audio is missing.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};

use rtrb::{Consumer, Producer, RingBuffer};

use crate::types::{StreamState, TimeMark};

const RING_SECS: usize = 2;
const RING_MARKS: usize = 4096;

/// 2 s of audio and 4096 marks for a stream with this many interleaved channels.
pub fn capture_ring(channels: u16, sample_rate: u32) -> (CaptureSink, CaptureSource) {
    ring_with_capacity(channels, sample_rate as usize * RING_SECS, RING_MARKS)
}

fn ring_with_capacity(channels: u16, frames: usize, marks: usize) -> (CaptureSink, CaptureSource) {
    assert!(channels > 0, "a stream needs at least one channel");
    let (audio_in, audio_out) = RingBuffer::new(frames);
    let (marks_in, marks_out) = RingBuffer::new(marks);
    let status = CaptureStatus::default();
    let sink = CaptureSink {
        audio: audio_in,
        marks: marks_in,
        channels: usize::from(channels),
        frame: 0,
        status: status.clone(),
    };
    let source = CaptureSource {
        audio: audio_out,
        marks: marks_out,
        next_frame: 0,
        status,
    };
    (sink, source)
}

/// Counters shared by both ends. Every method is real-time safe.
#[derive(Clone, Debug, Default)]
pub struct CaptureStatus(Arc<Counters>);

#[derive(Debug, Default)]
struct Counters {
    dropped: AtomicU64,
    xruns: AtomicU32,
    state: AtomicU8,
}

const RUNNING: u8 = 0;
const INVALIDATED: u8 = 1;
const LOST: u8 = 2;

impl CaptureStatus {
    /// States only get worse: a mic that is gone stays `Lost` whatever is reported later.
    pub fn set_state(&self, state: StreamState) {
        let code = match state {
            StreamState::Running => RUNNING,
            StreamState::Invalidated => INVALIDATED,
            StreamState::Lost => LOST,
        };
        self.0.state.fetch_max(code, Relaxed);
    }

    pub fn state(&self) -> StreamState {
        match self.0.state.load(Relaxed) {
            RUNNING => StreamState::Running,
            INVALIDATED => StreamState::Invalidated,
            _ => StreamState::Lost,
        }
    }

    /// For cpal's error callback, which can run on the real-time thread.
    pub fn on_error(&self, kind: cpal::ErrorKind) {
        match kind {
            cpal::ErrorKind::DeviceNotAvailable => self.set_state(StreamState::Lost),
            cpal::ErrorKind::StreamInvalidated => self.set_state(StreamState::Invalidated),
            cpal::ErrorKind::Xrun => {
                self.0.xruns.fetch_add(1, Relaxed);
            }
            _ => {}
        }
    }
}

/// The writing end, owned by the audio callback.
pub struct CaptureSink {
    audio: Producer<f32>,
    marks: Producer<TimeMark>,
    channels: usize,
    frame: u64,
    status: CaptureStatus,
}

impl CaptureSink {
    /// Averages the channels to mono and queues the block. Real-time safe.
    pub fn write(&mut self, interleaved: &[f32], host_ns: u64) {
        let frames = interleaved.len() / self.channels;
        if frames == 0 {
            return;
        }
        let mark = TimeMark {
            frame: self.frame,
            len: frames as u32,
            host_ns,
        };

        let room = match self.marks.slots() {
            0 => None,
            _ => self.audio.write_chunk_uninit(frames).ok(),
        };
        let Some(chunk) = room else {
            self.drop_block(frames as u64);
            return;
        };
        self.frame += frames as u64;
        let scale = 1.0 / self.channels as f32;
        chunk.fill_from_iter(
            interleaved
                .chunks_exact(self.channels)
                .map(|frame| frame.iter().sum::<f32>() * scale),
        );
        // Cannot fail: a free slot was seen above and only this end fills them.
        let _ = self.marks.push(mark);
    }

    /// Counts a block that is lost. The next one written shows the reader where the gap is.
    pub(crate) fn drop_block(&mut self, frames: u64) {
        self.frame += frames;
        self.status.0.dropped.fetch_add(frames, Relaxed);
    }

    /// A handle for reporting errors and state from outside the audio callback.
    pub fn status(&self) -> CaptureStatus {
        self.status.clone()
    }
}

/// The reading end.
pub struct CaptureSource {
    audio: Consumer<f32>,
    marks: Consumer<TimeMark>,
    next_frame: u64,
    status: CaptureStatus,
}

impl CaptureSource {
    /// Appends everything captured since the last call, with zeros where blocks were dropped, so
    /// that a gap never shifts later audio. Returns the number of samples added.
    pub fn drain(&mut self, audio: &mut Vec<f32>, marks: &mut Vec<TimeMark>) -> usize {
        let before = audio.len();
        while let Ok(mark) = self.marks.pop() {
            let gap = mark.frame.saturating_sub(self.next_frame) as usize;
            audio.resize(audio.len() + gap, 0.0);
            let chunk = self
                .audio
                .read_chunk(mark.len as usize)
                .expect("audio is queued before its mark");
            let (first, second) = chunk.as_slices();
            audio.extend_from_slice(first);
            audio.extend_from_slice(second);
            chunk.commit_all();
            self.next_frame = mark.frame + u64::from(mark.len);
            marks.push(mark);
        }
        audio.len() - before
    }

    pub fn state(&self) -> StreamState {
        self.status.state()
    }

    /// For what the audio system does not report itself.
    pub fn set_state(&self, state: StreamState) {
        self.status.set_state(state);
    }

    pub fn dropped_frames(&self) -> u64 {
        self.status.0.dropped.load(Relaxed)
    }

    /// Overloads reported by the system. They can cost audio that micky never sees.
    pub fn xruns(&self) -> u32 {
        self.status.0.xruns.load(Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drain(source: &mut CaptureSource) -> (Vec<f32>, Vec<TimeMark>) {
        let (mut audio, mut marks) = (Vec::new(), Vec::new());
        let n = source.drain(&mut audio, &mut marks);
        assert_eq!(n, audio.len());
        (audio, marks)
    }

    #[test]
    fn mono_passes_through_with_its_marks() {
        let (mut sink, mut source) = capture_ring(1, 48_000);
        sink.write(&[0.1, 0.2, 0.3], 1_000);
        sink.write(&[], 1_500);
        sink.write(&[-0.4], 2_000);
        let (audio, marks) = drain(&mut source);
        assert_eq!(audio, [0.1, 0.2, 0.3, -0.4]);
        let mark = |frame, len, host_ns| TimeMark {
            frame,
            len,
            host_ns,
        };
        assert_eq!(marks, [mark(0, 3, 1_000), mark(3, 1, 2_000)]);
        assert_eq!(drain(&mut source), (vec![], vec![]));
    }

    #[test]
    fn channels_are_averaged() {
        let (mut sink, mut source) = capture_ring(2, 48_000);
        sink.write(&[1.0, 0.0, 0.5, -0.5, -0.25, -0.75], 0);
        assert_eq!(drain(&mut source).0, [0.5, 0.0, -0.5]);

        let (mut sink, mut source) = capture_ring(4, 48_000);
        sink.write(&[1.0, 0.0, 0.0, 1.0], 0);
        assert_eq!(drain(&mut source).0, [0.5]);
    }

    #[test]
    fn a_block_that_does_not_fit_is_dropped_whole_and_becomes_zeros() {
        let (mut sink, mut source) = ring_with_capacity(1, 8, 8);
        sink.write(&[1.0; 5], 0);
        sink.write(&[2.0; 4], 0); // only 3 free
        sink.write(&[3.0; 3], 0); // fits exactly
        assert_eq!(source.dropped_frames(), 4);
        let (audio, marks) = drain(&mut source);
        assert_eq!(audio, [1., 1., 1., 1., 1., 0., 0., 0., 0., 3., 3., 3.]);
        assert_eq!(marks.iter().map(|m| m.frame).collect::<Vec<_>>(), [0, 9]);

        // The gap can also fall between two drains.
        sink.write(&[4.0; 9], 0);
        assert!(drain(&mut source).0.is_empty());
        sink.write(&[5.0; 2], 0);
        let expected = [vec![0.0; 9], vec![5.0; 2]].concat();
        assert_eq!(drain(&mut source).0, expected);
        assert_eq!(source.dropped_frames(), 13);
    }

    #[test]
    fn running_out_of_marks_also_drops_whole_blocks() {
        let (mut sink, mut source) = ring_with_capacity(1, 100, 2);
        for i in 1..=3 {
            sink.write(&[i as f32; 2], 0);
        }
        assert_eq!(source.dropped_frames(), 2);
        assert_eq!(drain(&mut source).0, [1., 1., 2., 2.]);
        sink.write(&[4.0; 2], 0);
        assert_eq!(drain(&mut source).0, [0., 0., 4., 4.]);
    }

    #[test]
    fn wrapping_around_keeps_every_sample_in_order() {
        let (mut sink, mut source) = ring_with_capacity(1, 10, 10);
        let (mut audio, mut marks) = (Vec::new(), Vec::new());
        let mut sent = 0;
        for block in (1..=7).cycle().take(200) {
            let samples: Vec<f32> = (sent..sent + block).map(|i| i as f32).collect();
            sink.write(&samples, 0);
            sent += block;
            source.drain(&mut audio, &mut marks);
        }
        assert_eq!(source.dropped_frames(), 0);
        assert_eq!(audio, (0..sent).map(|i| i as f32).collect::<Vec<_>>());
    }

    #[test]
    fn works_across_threads() {
        let (mut sink, mut source) = capture_ring(1, 48_000);
        let writer = std::thread::spawn(move || {
            for block in 0..2_000 {
                let samples: Vec<f32> = (0..40).map(|i| (block * 40 + i) as f32).collect();
                sink.write(&samples, 0);
            }
        });
        let (mut audio, mut marks) = (Vec::new(), Vec::new());
        while !writer.is_finished() {
            source.drain(&mut audio, &mut marks);
        }
        source.drain(&mut audio, &mut marks);
        assert_eq!(source.dropped_frames(), 0);
        assert_eq!(audio, (0..80_000).map(|i| i as f32).collect::<Vec<_>>());
    }

    #[test]
    fn errors_become_states_and_counts() {
        let (sink, source) = capture_ring(1, 48_000);
        let status = sink.status();
        assert_eq!(source.state(), StreamState::Running);
        status.on_error(cpal::ErrorKind::Xrun);
        status.on_error(cpal::ErrorKind::Other);
        assert_eq!((source.xruns(), source.state()), (1, StreamState::Running));
        status.on_error(cpal::ErrorKind::StreamInvalidated);
        assert_eq!(source.state(), StreamState::Invalidated);
        status.on_error(cpal::ErrorKind::DeviceNotAvailable);
        status.on_error(cpal::ErrorKind::StreamInvalidated);
        assert_eq!(source.state(), StreamState::Lost);
    }
}
