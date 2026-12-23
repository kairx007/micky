//! Recording to files, with a cleaned-up copy if wanted.

#[cfg(test)]
use std::path::Path;
use std::path::PathBuf;

use crate::error::Result;
use crate::optimiser::live::LiveOptimiser;
use crate::paths::slugs;
use crate::types::{MicInfo, MicTuning, Preset, StreamState};
use crate::wav::WavStream;

#[derive(Clone, Debug, PartialEq)]
pub struct TakeRequest {
    pub mics: Vec<(MicInfo, MicTuning)>,
    /// `None` saves the originals only.
    pub preset: Option<Preset>,
    /// Created if needed. Files that are there already are never replaced: new ones get `-2`.
    pub dir: PathBuf,
}

/// What a take left behind for one mic.
#[derive(Clone, Debug, PartialEq)]
pub struct TakeFile {
    pub mic: MicInfo,
    pub original: PathBuf,
    /// Missing if not wanted or if it failed.
    pub optimised: Option<PathBuf>,
    pub secs: f64,
    pub dropped_frames: u64,
    pub state: StreamState,
}

/// The files of one mic while a take is running.
pub struct TakeTrack {
    mic: MicInfo,
    original_path: PathBuf,
    /// `None` once closed.
    original: Option<WavStream>,
    optimised_path: Option<PathBuf>,
    optimiser: Option<LiveOptimiser>,
    frames: u64,
}

impl TakeTrack {
    /// Creates the files for `mics`, which are the ones of `request` that opened. Failing
    /// optimisers are described in the second value; a failing original is an error.
    pub fn create(request: &TakeRequest, mics: &[MicInfo]) -> Result<(Vec<Self>, Vec<String>)> {
        std::fs::create_dir_all(&request.dir)?;
        let mut problems = Vec::new();
        let names = slugs(mics.iter().map(|m| m.name.as_str()));
        let tracks = mics.iter().zip(names).map(|(mic, name)| {
            let paths = |name: &str| {
                let path = |end| request.dir.join(format!("{name}{end}"));
                [path(".wav"), path(".optimised.wav")]
            };
            let is_free = |name: &String| paths(name).iter().all(|p| !p.exists());
            let numbered = (2..).map(|n| format!("{name}-{n}"));
            let mut names = std::iter::once(name.clone()).chain(numbered);
            let name = names.find(is_free).expect("numbers do not end");
            let [original_path, optimised_path] = paths(&name);
            let mut track = TakeTrack {
                original: Some(WavStream::create(&original_path, mic.sample_rate)?),
                original_path,
                mic: mic.clone(),
                optimised_path: None,
                optimiser: None,
                frames: 0,
            };
            if let Some(preset) = request.preset {
                let wanted = request.mics.iter().find(|(m, _)| m.id == mic.id);
                let tuning = wanted.map(|(_, t)| t.clone()).unwrap_or_default();
                let path = optimised_path;
                match LiveOptimiser::new(mic.sample_rate, preset, &tuning, &path) {
                    Ok(optimiser) => {
                        track.optimiser = Some(optimiser);
                        track.optimised_path = Some(path);
                    }
                    Err(e) => problems.push(track.optimiser_problem(&e)),
                }
            }
            Ok(track)
        });
        Ok((tracks.collect::<Result<_>>()?, problems))
    }

    /// Saves new audio. The original comes first, and nothing that happens to the cleaned-up copy
    /// touches it. Returns what went wrong.
    pub fn push(&mut self, x: &[f32]) -> Vec<String> {
        let mut problems = Vec::new();
        let Some(original) = &mut self.original else {
            return problems;
        };
        if let Err(e) = original.write(x) {
            problems.push(self.original_problem(&e));
            problems.extend(self.close());
            return problems;
        }
        self.frames += x.len() as u64;
        if let Some(optimiser) = &mut self.optimiser
            && let Err(e) = optimiser.push(x)
        {
            problems.push(self.drop_optimised(&e));
        }
        problems
    }

    /// Completes the files. More audio is ignored from then on. Returns what went wrong.
    pub fn close(&mut self) -> Vec<String> {
        let mut problems = Vec::new();
        if let Some(Err(e)) = self.original.take().map(WavStream::finalize) {
            problems.push(self.original_problem(&e));
        }
        if let Some(Err(e)) = self.optimiser.take().map(LiveOptimiser::finish) {
            problems.push(self.drop_optimised(&e));
        }
        problems
    }

    /// Saved so far.
    pub fn secs(&self) -> f64 {
        self.frames as f64 / f64::from(self.mic.sample_rate)
    }

    pub fn is_open(&self) -> bool {
        self.original.is_some()
    }

    /// Call it after `close`.
    pub fn into_file(self, dropped_frames: u64, state: StreamState) -> TakeFile {
        TakeFile {
            secs: self.secs(),
            mic: self.mic,
            original: self.original_path,
            optimised: self.optimised_path,
            dropped_frames,
            state,
        }
    }

    /// Gives up on the cleaned-up copy. A part of one would only mislead, and on a full disk the
    /// original needs the room.
    fn drop_optimised(&mut self, e: &dyn std::fmt::Display) -> String {
        self.optimiser = None;
        if let Some(path) = self.optimised_path.take() {
            let _ = std::fs::remove_file(path);
        }
        self.optimiser_problem(e)
    }

    fn optimiser_problem(&self, e: &dyn std::fmt::Display) -> String {
        let name = &self.mic.name;
        format!("{name}: no optimised file, the original is not affected ({e})")
    }

    fn original_problem(&self, e: &dyn std::fmt::Display) -> String {
        format!("{}: recording stopped ({e})", self.mic.name)
    }

    #[cfg(test)]
    pub fn break_optimised(&mut self, any_file: &Path) {
        self.optimiser.as_mut().unwrap().break_file(any_file);
    }

    #[cfg(test)]
    pub fn break_original(&mut self, any_file: &Path) {
        self.original = Some(WavStream::broken(any_file, self.mic.sample_rate));
    }
}
