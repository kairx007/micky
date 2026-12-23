//! The guided test: a few seconds of silence, then reading aloud, with all mics recording at once.

use std::ops::Range;
use std::path::Path;

use crate::align::align;
use crate::analysis::analyse_mic;
use crate::analysis::score::{score, suggest};
use crate::capture::multi::MultiRecorder;
use crate::engine::LiveReading;
use crate::error::{MickyError, Result};
use crate::optimiser::presets::tune;
use crate::optimiser::{CHAIN_RATE, optimise};
use crate::paths::slugs;
use crate::permission;
use crate::types::{
    MicInfo, MicMetrics, MicResult, PermissionStatus, Preset, Recording, SessionRecord,
    StreamState, ZeroCause,
};
use crate::wav::write_wav;

/// Holds plosives, hissing sounds and a full range of vowels.
pub const READING_TEXT: &str = "The quick brown fox jumps over the lazy dog, while six big jet \
    planes zoom past the quiet village. She sells fresh fish by the shore, and thirty-three \
    thieves thought they thrilled the throne.";

pub const SCHEMA: u32 = 1;

/// A mic that was lost is lined up with the others only if it recorded this much speech. The
/// others are cut to its length.
const MIN_LOST_SECS: usize = 3;
const ALIGNED_DIR: &str = "aligned";

/// Where a session keeps the version of an original that is in step with the other mics.
pub fn aligned_file(original_file: &str) -> String {
    format!("{ALIGNED_DIR}/{original_file}")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestStep {
    /// For Bluetooth mics to deliver sound at a steady rate.
    Waiting,
    Countdown,
    Silence,
    GetReady,
    Speech,
    Analysing,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TestProgress {
    pub step: TestStep,
    pub remaining_secs: f32,
    /// How long the whole step takes.
    pub step_secs: f32,
    pub live: Vec<LiveReading>,
    /// Names of the mics that `Waiting` is for.
    pub waiting_for: Vec<String>,
}

/// Seconds per step.
#[derive(Clone, Debug, PartialEq)]
pub struct TestPlan {
    /// Lets the mics settle as well.
    pub countdown: f32,
    pub silence: f32,
    pub ready: f32,
    pub speech: f32,
}

impl Default for TestPlan {
    fn default() -> Self {
        TestPlan {
            countdown: 3.0,
            silence: 5.0,
            ready: 1.5,
            speech: 10.0,
        }
    }
}

impl TestPlan {
    fn steps(&self) -> [(TestStep, f32); 4] {
        [
            (TestStep::Countdown, self.countdown),
            (TestStep::Silence, self.silence),
            (TestStep::GetReady, self.ready),
            (TestStep::Speech, self.speech),
        ]
    }
}

/// Where the two parts lie in the recording of one mic, in samples.
#[derive(Clone, Debug, PartialEq)]
pub struct TestCuts {
    pub silence: Range<usize>,
    pub speech: Range<usize>,
}

/// What `GuidedTest::advance` found.
#[derive(Clone, Debug, PartialEq)]
pub enum Advance {
    Running,
    /// Everything is recorded.
    Done,
    Failed(&'static str),
}

/// Follows the steps while a recorder runs. Time is counted in recorded audio, not on a clock, so
/// a slow computer cannot shift a cut.
pub struct GuidedTest {
    pub preset: Preset,
    plan: TestPlan,
    elapsed: f64,
    /// Frames of every mic at the end of each step so far.
    ends: Vec<Vec<usize>>,
    total_frames: u64,
    idle_polls: u32,
}

impl GuidedTest {
    /// 3 s without audio from any mic, at a poll every 20 ms.
    const MAX_IDLE_POLLS: u32 = 150;

    pub fn new(plan: TestPlan, preset: Preset) -> Self {
        GuidedTest {
            preset,
            plan,
            elapsed: 0.0,
            ends: Vec::new(),
            total_frames: 0,
            idle_polls: 0,
        }
    }

    /// Call it after every poll of `recorder`, which must keep its audio since the test began.
    pub fn advance(&mut self, recorder: &MultiRecorder) -> Advance {
        let (mics, states) = (recorder.mics(), recorder.states());
        let frames: Vec<u64> = (0..mics.len()).map(|i| recorder.frames(i)).collect();
        if states.iter().all(|s| *s != StreamState::Running) {
            return Advance::Failed("every mic was disconnected during the test");
        }
        let total = frames.iter().sum();
        self.idle_polls = match total == self.total_frames {
            true => self.idle_polls + 1,
            false => 0,
        };
        self.total_frames = total;
        if self.idle_polls >= Self::MAX_IDLE_POLLS {
            return Advance::Failed("no audio arrived from any mic for 3 seconds");
        }

        // The mic that is furthest along, so one that is lost or stuck does not hold up the rest.
        for ((mic, state), frames) in mics.iter().zip(states).zip(&frames) {
            if state == StreamState::Running {
                let secs = *frames as f64 / f64::from(mic.sample_rate);
                self.elapsed = self.elapsed.max(secs);
            }
        }
        while self.ends.len() < 4 && self.elapsed >= self.end_of(self.ends.len()) {
            self.ends.push(frames.iter().map(|f| *f as usize).collect());
        }
        match self.ends.len() {
            4 => Advance::Done,
            _ => Advance::Running,
        }
    }

    /// When a step ends, in seconds since the start.
    fn end_of(&self, step: usize) -> f64 {
        let steps = &self.plan.steps()[..=step];
        steps.iter().map(|(_, secs)| f64::from(*secs)).sum()
    }

    pub fn progress(&self, live: Vec<LiveReading>) -> TestProgress {
        let at = self.ends.len();
        let Some((step, step_secs)) = self.plan.steps().get(at).copied() else {
            return TestProgress {
                step: TestStep::Analysing,
                remaining_secs: 0.0,
                step_secs: 0.0,
                live,
                waiting_for: vec![],
            };
        };
        TestProgress {
            step,
            remaining_secs: (self.end_of(at) - self.elapsed) as f32,
            step_secs,
            live,
            waiting_for: vec![],
        }
    }

    /// One per mic, once `advance` has returned `Done`.
    pub fn cuts(&self) -> Vec<TestCuts> {
        let [start, silence, ready, speech] = &self.ends[..] else {
            return vec![];
        };
        (0..start.len())
            .map(|i| TestCuts {
                silence: start[i]..silence[i],
                speech: ready[i]..speech[i],
            })
            .collect()
    }
}

/// Measures all mics and writes their files into `dir`, whose name becomes the session's id.
/// Everything is measured on original audio.
pub fn build_session(
    recs: Vec<Recording>,
    cuts: &[TestCuts],
    preset: Preset,
    permission: PermissionStatus,
    dir: &Path,
) -> Result<SessionRecord> {
    let metrics: Vec<MicMetrics> = std::thread::scope(|scope| {
        let workers: Vec<_> = recs
            .iter()
            .zip(cuts)
            .map(|(rec, cuts)| scope.spawn(|| measure(rec, cuts)))
            .collect();
        workers.into_iter().map(join).collect()
    });
    let causes: Vec<Option<ZeroCause>> = (0..recs.len())
        .map(|i| {
            let silent = metrics[i].all_zero && !recs[i].samples.is_empty();
            let others = recs.iter().zip(&metrics).enumerate();
            let other_has_signal = others
                .filter(|(j, _)| *j != i)
                .any(|(_, (r, m))| !m.all_zero && !r.mic.transport.is_virtual());
            silent.then(|| {
                permission::diagnose_zeros(permission, recs[i].mic.transport, other_has_signal)
            })
        })
        .collect();
    if !causes.is_empty()
        && causes
            .iter()
            .all(|c| *c == Some(ZeroCause::PermissionDenied))
    {
        return Err(MickyError::PermissionDenied);
    }

    let suggestion = suggest(&comparable(&recs, &metrics));
    let aligned = align_all(&recs, cuts)?;
    std::fs::create_dir(dir.join(ALIGNED_DIR))?;
    let names = slugs(recs.iter().map(|r| r.mic.name.as_str()));
    let mics = std::thread::scope(|scope| {
        let workers: Vec<_> = recs
            .into_iter()
            .zip(metrics)
            .zip(causes)
            .zip(names)
            .zip(aligned)
            .map(|((((rec, metrics), cause), name), aligned)| {
                scope.spawn(move || save_mic(rec, aligned, metrics, cause, &name, preset, dir))
            })
            .collect();
        workers.into_iter().map(join).collect::<Result<Vec<_>>>()
    })?;
    let id = dir.file_name().unwrap_or_default().to_string_lossy();
    Ok(SessionRecord {
        schema: SCHEMA,
        id: id.into_owned(),
        created_unix: jiff::Timestamp::now().as_second(),
        preset,
        mics,
        suggestion,
    })
}

/// A panic in a worker goes on in the caller, as it would without threads.
fn join<T>(worker: std::thread::ScopedJoinHandle<T>) -> T {
    worker
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

fn measure(rec: &Recording, cuts: &TestCuts) -> MicMetrics {
    let part = |range: &Range<usize>| {
        let end = range.end.min(rec.samples.len());
        &rec.samples[range.start.min(end)..end]
    };
    let (silence, speech) = (part(&cuts.silence), part(&cuts.speech));
    analyse_mic(silence, speech, rec.sample_rate(), rec.dropped_frames)
}

/// The recordings at 48 kHz and in step with each other, for listening. `None` for a mic that has
/// too little to join.
fn align_all(recs: &[Recording], cuts: &[TestCuts]) -> Result<Vec<Option<Vec<f32>>>> {
    let joins = |rec: &Recording, cuts: &TestCuts| {
        let speech = rec.samples.len().saturating_sub(cuts.speech.start);
        let is_long = speech >= MIN_LOST_SECS * rec.sample_rate() as usize;
        !rec.samples.is_empty() && (rec.state == StreamState::Running || is_long)
    };
    let joined: Vec<bool> = recs.iter().zip(cuts).map(|(r, c)| joins(r, c)).collect();
    let chosen = recs
        .iter()
        .zip(cuts)
        .zip(&joined)
        .filter(|(_, joins)| **joins);
    let (chosen, speech): (Vec<_>, Vec<_>) = chosen
        .map(|((rec, cuts), _)| (rec, cuts.speech.clone()))
        .unzip();
    let mut tracks = align(&chosen, &speech)?.tracks.into_iter();
    let track = |joins: bool| if joins { tracks.next() } else { None };
    let tracks = joined.into_iter().map(track);
    Ok(tracks.map(|t| t.filter(|t| !t.is_empty())).collect())
}

/// The mics as `suggest` should see them. One that was lost is not to be recommended, however good
/// its beginning was.
fn comparable(recs: &[Recording], metrics: &[MicMetrics]) -> Vec<(MicInfo, MicMetrics)> {
    let mics = recs.iter().zip(metrics).map(|(rec, metrics)| {
        let mut metrics = metrics.clone();
        if rec.state != StreamState::Running {
            (metrics.speech_db, metrics.snr_db) = (None, None);
        }
        (rec.mic.clone(), metrics)
    });
    mics.collect()
}

fn save_mic(
    rec: Recording,
    aligned: Option<Vec<f32>>,
    metrics: MicMetrics,
    zero_cause: Option<ZeroCause>,
    name: &str,
    preset: Preset,
    dir: &Path,
) -> Result<MicResult> {
    let rate = rec.sample_rate();
    let original_file = format!("{name}.wav");
    write_wav(&dir.join(&original_file), &rec.samples, rate)?;
    let tuning = tune(&metrics);
    let optimised_file = format!("{name}.optimised.wav");
    // From the aligned version if there is one, so that both switch without a jump in time.
    let optimised = match &aligned {
        Some(aligned) => {
            write_wav(&dir.join(aligned_file(&original_file)), aligned, CHAIN_RATE)?;
            optimise(aligned, CHAIN_RATE, preset, &tuning)?
        }
        None => optimise(&rec.samples, rate, preset, &tuning)?,
    };
    write_wav(&dir.join(&optimised_file), &optimised, CHAIN_RATE)?;
    Ok(MicResult {
        score: match rec.state {
            StreamState::Running => score(&metrics),
            _ => None,
        },
        mic: rec.mic,
        metrics,
        zero_cause,
        state: rec.state,
        tuning,
        original_file,
        optimised_file: Some(optimised_file),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::capture::fake::FakeBackend;
    use crate::devices::AudioBackend;
    use crate::devices::tests::mic;
    use crate::synth::{mix, silence, voice_like, white_noise};
    use crate::testing::TempDir;
    use crate::types::Transport;
    use crate::wav::read_wav;

    /// Half the usual silence and speech, so that tests stay quick.
    pub fn short_plan() -> TestPlan {
        TestPlan {
            countdown: 0.5,
            silence: 2.5,
            ready: 0.5,
            speech: 3.0,
        }
    }

    /// What a mic hears during `short_plan`.
    pub fn heard(voice_db: f32, noise_db: f32, rate: u32, seed: u64) -> Vec<f32> {
        let voice = [silence(rate, 3.4), voice_like(voice_db, rate, 3.6)].concat();
        mix(&[&white_noise(noise_db, rate, 7.0, seed), &voice])
    }

    fn recording(name: &str, samples: Vec<f32>) -> Recording {
        Recording {
            mic: mic(name, name, Transport::Usb),
            samples,
            marks: vec![],
            dropped_frames: 0,
            state: StreamState::Running,
        }
    }

    fn cuts() -> TestCuts {
        TestCuts {
            silence: 24_000..144_000,
            speech: 168_000..312_000,
        }
    }

    fn build(recs: Vec<Recording>, preset: Preset) -> SessionRecord {
        let dir = TempDir::new();
        let cuts = vec![cuts(); recs.len()];
        build_session(
            recs,
            &cuts,
            preset,
            PermissionStatus::Authorized,
            dir.path(),
        )
        .unwrap()
    }

    #[test]
    fn cuts_follow_the_plan() {
        let slow = MicInfo {
            sample_rate: 16_000,
            ..mic("b", "B", Transport::Bluetooth)
        };
        let fake = FakeBackend::new(vec![
            (mic("a", "A", Transport::Usb), vec![]),
            (slow, vec![]),
        ]);
        let mics = fake.list().unwrap().mics;
        let (mut recorder, _) = MultiRecorder::start(&fake, &mics).unwrap();
        let plan = TestPlan::default();
        let mut test = GuidedTest::new(plan.clone(), Preset::Natural);
        let mut seen = vec![];
        let mut result = Advance::Running;
        // Blocks that never fit the steps.
        while result == Advance::Running {
            fake.pump(1_111);
            recorder.poll(&mut |_, _| {});
            result = test.advance(&recorder);
            let now = test.progress(vec![]);
            assert!(now.remaining_secs <= now.step_secs && now.remaining_secs >= 0.0);
            if seen.last() != Some(&now.step) {
                seen.push(now.step);
            }
        }
        assert_eq!(result, Advance::Done);
        use TestStep::*;
        assert_eq!(seen, [Countdown, Silence, GetReady, Speech, Analysing]);
        for (cuts, rate) in test.cuts().iter().zip([48_000.0, 16_000.0]) {
            let wanted = [3.0, 8.0, 9.5, 19.5];
            let got = [
                cuts.silence.start,
                cuts.silence.end,
                cuts.speech.start,
                cuts.speech.end,
            ];
            for (got, want) in got.iter().zip(wanted) {
                let error = *got as f64 / rate - want;
                assert!((0.0..0.05).contains(&error), "{error} s at {want} s");
            }
        }
    }

    #[test]
    fn a_test_without_audio_ends() {
        let fake = FakeBackend::new(vec![(mic("a", "A", Transport::Usb), vec![])]);
        let mics = fake.list().unwrap().mics;
        let (mut recorder, _) = MultiRecorder::start(&fake, &mics).unwrap();
        let mut test = GuidedTest::new(TestPlan::default(), Preset::Natural);
        fake.pump(960);
        recorder.poll(&mut |_, _| {});
        for _ in 0..150 {
            assert_eq!(test.advance(&recorder), Advance::Running);
        }
        assert!(matches!(test.advance(&recorder), Advance::Failed(_)));
    }

    #[test]
    fn the_preset_changes_no_measurement() {
        let recs = || vec![recording("A", heard(-25.0, -60.0, 48_000, 1))];
        let all = Preset::ALL.map(|p| build(recs(), p));
        for session in &all[1..] {
            assert_eq!(session.mics, all[0].mics);
            assert_eq!(session.suggestion, all[0].suggestion);
        }
        assert!(all[0].mics[0].score.is_some());
    }

    #[test]
    fn a_session_holds_originals_and_optimised_files() {
        let dir = TempDir::new();
        let audio = heard(-25.0, -60.0, 48_000, 1);
        let recs = vec![
            recording("Mic", audio.clone()),
            recording("Mic", audio.clone()),
        ];
        let allowed = PermissionStatus::Authorized;
        let session = build_session(
            recs,
            &[cuts(), cuts()],
            Preset::Natural,
            allowed,
            dir.path(),
        );
        let session = session.unwrap();
        assert_eq!(
            session.id,
            dir.path().file_name().unwrap().to_str().unwrap()
        );
        assert_eq!(session.schema, 1);
        for (mic, name) in session.mics.iter().zip(["mic", "mic-2"]) {
            assert_eq!(mic.original_file, format!("{name}.wav"));
            let (original, _) = read_wav(&dir.path().join(&mic.original_file)).unwrap();
            assert!(original == audio);
            let optimised = dir.path().join(mic.optimised_file.as_ref().unwrap());
            assert_eq!(read_wav(&optimised).unwrap().0.len(), audio.len());
            let aligned = dir.path().join(aligned_file(&mic.original_file));
            assert!(read_wav(&aligned).unwrap() == (audio.clone(), 48_000));
        }
    }

    #[test]
    fn a_lost_mic_is_lined_up_only_with_enough_speech() {
        // The speech begins at 3.5 s.
        for (secs, joins) in [(6.6, true), (6.4, false), (2.0, false)] {
            let audio = heard(-25.0, -60.0, 48_000, 1);
            let mut lost = recording("Lost", audio[..(secs * 48_000.0) as usize].to_vec());
            lost.state = StreamState::Lost;
            let dir = TempDir::new();
            let recs = vec![lost, recording("Kept", audio.clone())];
            let allowed = PermissionStatus::Authorized;
            let cuts = [cuts(), cuts()];
            let session = build_session(recs, &cuts, Preset::Natural, allowed, dir.path()).unwrap();
            let len = |file: &str| read_wav(&dir.path().join(file)).map(|(x, _)| x.len()).ok();
            let common = if joins {
                (secs * 48_000.0) as usize
            } else {
                audio.len()
            };
            assert_eq!(len("aligned/lost.wav"), joins.then_some(common));
            assert_eq!(len("aligned/kept.wav"), Some(common));
            assert_eq!(len("lost.optimised.wav"), len("lost.wav"));
            assert!(session.mics[0].score.is_none());
        }
    }

    #[test]
    fn a_noise_gate_flatters_a_mic_and_is_noticed() {
        let open = heard(-25.0, -60.0, 48_000, 1);
        // The same mic with a gate that shuts whenever nobody speaks.
        let mut gated = open.clone();
        gated[..163_200].fill(0.0);
        let session = build(
            vec![recording("Open", open), recording("Gated", gated)],
            Preset::Natural,
        );
        let [open, gated] = &session.mics[..] else {
            panic!()
        };
        assert!((open.metrics.noise_db + 60.0).abs() < 0.5);
        assert_eq!(
            (gated.metrics.noise_db, gated.metrics.snr_db),
            (-120.0, Some(90.0))
        );
        assert!(!open.metrics.has_noise_gate() && gated.metrics.has_noise_gate());
        // The formula is the same for both, so the gate brings points for the noise it hides.
        let points = |mic: &MicResult| mic.score.as_ref().unwrap().snr;
        assert!(
            points(gated) == 40.0 && points(open) < 34.0,
            "{}",
            points(open)
        );
    }

    #[test]
    fn all_mics_silent_for_lack_of_permission_is_an_error() {
        let recs = || {
            vec![
                recording("A", silence(48_000, 7.0)),
                recording("B", silence(48_000, 7.0)),
            ]
        };
        let run = |recs: Vec<Recording>, permission| {
            let dir = TempDir::new();
            let session = build_session(
                recs,
                &[cuts(), cuts()],
                Preset::Natural,
                permission,
                dir.path(),
            );
            (session, std::fs::read_dir(dir.path()).unwrap().count())
        };
        let (session, files) = run(recs(), PermissionStatus::Denied);
        assert!(matches!(session, Err(MickyError::PermissionDenied)));
        assert_eq!(files, 0);

        // With permission it is a result like any other.
        let (session, _) = run(recs(), PermissionStatus::Authorized);
        let session = session.unwrap();
        assert_eq!(session.mics[0].zero_cause, Some(ZeroCause::MutedOrHardware));
        assert_eq!(session.suggestion.pick, None);
    }
}
