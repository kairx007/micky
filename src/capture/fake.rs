//! Mics without hardware, for tests. Time only moves when `pump` is called.

use std::sync::{Arc, Mutex, MutexGuard, Weak};

use crate::capture::MicCapture;
use crate::capture::ring::{CaptureSink, capture_ring};
use crate::devices::{AudioBackend, DeviceList};
use crate::error::{MickyError, Result};
use crate::types::{MicInfo, StreamState};

const BLOCK: u64 = 480;
/// Host time at which every fake begins: any number that is not 0.
const EPOCH_NS: u64 = 1_000_000_000_000;

/// Plays given audio as if mics were recording it. Clones control the same mics. Mics are numbered
/// in the order given to `new`.
#[derive(Clone)]
pub struct FakeBackend(Arc<Mutex<World>>);

struct World {
    mics: Vec<FakeMic>,
    /// Frames pumped so far, counted at the first mic's nominal rate.
    clock: u64,
}

struct FakeMic {
    info: MicInfo,
    audio: Vec<f32>,
    ppm: f64,
    offset_ns: u64,
    open_error: Option<cpal::ErrorKind>,
    drop_next: u64,
    is_plugged_in: bool,
    is_stalled: bool,
    stream: Option<FakeStream>,
}

struct FakeStream {
    sink: CaptureSink,
    /// Gone when the `MicCapture` holding the other end is dropped.
    alive: Weak<()>,
    opened_at: u64,
    frame: u64,
}

impl FakeBackend {
    /// Each mic plays its audio from the start whenever it is opened, then silence. The audio is
    /// mono and is sent to every channel.
    pub fn new(mics: Vec<(MicInfo, Vec<f32>)>) -> Self {
        let mics = mics
            .into_iter()
            .map(|(info, audio)| FakeMic {
                info,
                audio,
                ppm: 0.0,
                offset_ns: 0,
                open_error: None,
                drop_next: 0,
                is_plugged_in: true,
                is_stalled: false,
                stream: None,
            })
            .collect();
        FakeBackend(Arc::new(Mutex::new(World { mics, clock: 0 })))
    }

    /// Moves time on by `frames` at the first mic's nominal rate. Other mics deliver what their
    /// own rate and clock error give for the same time. The rings hold 2 s: pump less than that
    /// between two polls, or audio is dropped as it would be for real.
    pub fn pump(&self, frames: u64) {
        let mut world = self.lock();
        world.clock += frames;
        let clock = world.clock;
        let Some(base_rate) = world.mics.first().map(|m| f64::from(m.info.sample_rate)) else {
            return;
        };
        for mic in &mut world.mics {
            mic.advance(clock, base_rate);
        }
    }

    /// Makes a mic's clock run fast (positive) or slow. Set it before opening the mic.
    pub fn set_ppm(&self, mic: usize, ppm: f64) {
        self.lock().mics[mic].ppm = ppm;
    }

    /// Delays the host time of a mic's audio. Set it before opening the mic.
    pub fn set_start_offset(&self, mic: usize, ns: u64) {
        self.lock().mics[mic].offset_ns = ns;
    }

    /// Loses the next `frames` frames of a mic, as if its ring were full.
    pub fn drop_frames(&self, mic: usize, frames: u64) {
        self.lock().mics[mic].drop_next += frames;
    }

    /// Makes opening a mic fail, or work again with `None`.
    pub fn fail_open(&self, mic: usize, error: Option<cpal::ErrorKind>) {
        self.lock().mics[mic].open_error = error;
    }

    /// Reports a state for an open mic. Once it is not `Running`, no more audio comes until the
    /// mic is opened again.
    pub fn set_state(&self, mic: usize, state: StreamState) {
        if let Some(stream) = &self.lock().mics[mic].stream {
            stream.sink.status().set_state(state);
        }
    }

    /// Unplugs a mic, which also ends its stream, or plugs it in again.
    pub fn plug(&self, mic: usize, is_plugged_in: bool) {
        self.lock().mics[mic].is_plugged_in = is_plugged_in;
        if !is_plugged_in {
            self.set_state(mic, StreamState::Lost);
        }
    }

    /// Changes the rate as another app or a headset would: an open stream ends. `audio` is what
    /// the mic plays from then on, at the new rate. Not for the first mic, which sets the pace.
    pub fn change_rate(&self, mic: usize, rate: u32, audio: Vec<f32>) {
        assert!(mic > 0);
        self.set_state(mic, StreamState::Invalidated);
        let fake = &mut self.lock().mics[mic];
        fake.info.sample_rate = rate;
        fake.audio = audio;
    }

    /// Stops the audio of a mic without any report, as some drivers do, or lets it go on.
    pub fn stall(&self, mic: usize, is_stalled: bool) {
        self.lock().mics[mic].is_stalled = is_stalled;
    }

    pub fn is_open(&self, mic: usize) -> bool {
        let world = self.lock();
        let stream = world.mics[mic].stream.as_ref();
        stream.is_some_and(|s| s.alive.strong_count() > 0)
    }

    fn lock(&self) -> MutexGuard<'_, World> {
        self.0.lock().expect("a test thread panicked")
    }
}

impl FakeMic {
    fn advance(&mut self, clock: u64, base_rate: f64) {
        let Some(stream) = &mut self.stream else {
            return;
        };
        if stream.alive.strong_count() == 0 {
            self.stream = None;
            return;
        }
        if stream.sink.status().state() != StreamState::Running || self.is_stalled {
            return;
        }
        let rate = f64::from(self.info.sample_rate) * (1.0 + self.ppm * 1e-6);
        let secs = |frames: u64| frames as f64 / base_rate;
        // From the total rather than step by step, so rounding never adds up. The nudge keeps
        // whole results whole.
        let due = (secs(clock - stream.opened_at) * rate + 1e-6) as u64;
        while stream.frame < due {
            let dropping = self.drop_next > 0;
            let mut len = (due - stream.frame).min(BLOCK);
            if dropping {
                len = len.min(self.drop_next);
                self.drop_next -= len;
                stream.sink.drop_block(len);
            } else {
                let at = secs(stream.opened_at) + stream.frame as f64 / rate;
                let host_ns = EPOCH_NS + self.offset_ns + (at * 1e9).round() as u64;
                let channels = usize::from(self.info.channels);
                let block: Vec<f32> = (stream.frame..stream.frame + len)
                    .map(|i| self.audio.get(i as usize).copied().unwrap_or(0.0))
                    .flat_map(|s| std::iter::repeat_n(s, channels))
                    .collect();
                stream.sink.write(&block, host_ns);
            }
            stream.frame += len;
        }
    }
}

impl AudioBackend for FakeBackend {
    fn list(&self) -> Result<DeviceList> {
        Ok(DeviceList {
            mics: {
                let world = self.lock();
                let mics = world.mics.iter().filter(|m| m.is_plugged_in);
                mics.map(|m| m.info.clone()).collect()
            },
            skipped: vec![],
        })
    }

    fn open(&self, mic: &MicInfo) -> Result<MicCapture> {
        let mut world = self.lock();
        let opened_at = world.clock;
        let fake = world
            .mics
            .iter_mut()
            .find(|m| m.info.id == mic.id)
            .ok_or_else(|| MickyError::MicNotFound(mic.id.0.clone()))?;
        let gone = (!fake.is_plugged_in).then_some(cpal::ErrorKind::DeviceNotAvailable);
        if let Some(kind) = fake.open_error.or(gone) {
            return Err(MickyError::audio(Some(mic.name.clone()), kind.into()));
        }
        let (sink, source) = capture_ring(fake.info.channels, fake.info.sample_rate);
        let guard = Arc::new(());
        fake.stream = Some(FakeStream {
            sink,
            alive: Arc::downgrade(&guard),
            opened_at,
            frame: 0,
        });
        Ok(MicCapture::new(fake.info.clone(), source, guard))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::clock::fit_clock;
    use crate::capture::multi::MultiRecorder;
    use crate::devices::tests::mic;
    use crate::types::{Recording, Transport};

    fn record(fake: &FakeBackend, frames: u64) -> Vec<Recording> {
        let mics = fake.list().unwrap().mics;
        let (mut rec, _) = MultiRecorder::start(fake, &mics).unwrap();
        for _ in 0..frames / 960 {
            fake.pump(960);
            rec.poll(&mut |_, _| {});
        }
        rec.stop()
    }

    #[test]
    fn rates_clock_errors_and_offsets_show_up_in_the_marks() {
        let slow = MicInfo {
            sample_rate: 16_000,
            channels: 2,
            ..mic("b", "B", Transport::Bluetooth)
        };
        let fake = FakeBackend::new(vec![
            (mic("a", "A", Transport::Usb), vec![0.5; 48_000]),
            (slow, vec![0.25; 16_000]),
        ]);
        fake.set_ppm(0, 80.0);
        fake.set_start_offset(1, 37_000_000);
        let recs = record(&fake, 480_000);
        assert_eq!(recs[0].samples.len(), 480_038);
        assert_eq!(recs[1].samples.len(), 160_000);
        assert_eq!(recs[1].samples[..2], [0.25; 2]);

        let [a, b] = [0, 1].map(|i| fit_clock(&recs[i].marks, recs[i].sample_rate()));
        assert!((a.rate_hz - 48_003.84).abs() < 0.01, "{a:?}");
        assert!((b.rate_hz - 16_000.0).abs() < 0.01, "{b:?}");
        assert!(((b.start_ns - a.start_ns) as i64 - 37_000_000).abs() < 1_000);
    }

    #[test]
    fn reopening_starts_afresh_and_after_the_audio_comes_silence() {
        let fake = FakeBackend::new(vec![(mic("a", "A", Transport::Usb), vec![0.5; 480])]);
        let info = &fake.list().unwrap().mics[0];
        let first = fake.open(info).unwrap();
        fake.set_state(0, StreamState::Invalidated);
        assert_eq!(first.source.state(), StreamState::Invalidated);
        drop(first);
        assert!(!fake.is_open(0));

        let recs = record(&fake, 960);
        assert_eq!(recs[0].state, StreamState::Running);
        assert_eq!(recs[0].samples, [[0.5; 480], [0.0; 480]].concat());
    }
}
