//! Tests saved on disk, one directory each.

use std::fs::{self, DirBuilder};
use std::io::ErrorKind;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use crate::error::{MickyError, Result};
use crate::guided::SCHEMA;
use crate::types::{MicId, MicTuning, SessionRecord};

const SESSION_FILE: &str = "session.json";

#[derive(Clone, Debug, PartialEq)]
pub struct SessionSummary {
    pub id: String,
    pub created_unix: i64,
    pub mic_names: Vec<String>,
    pub pick_name: Option<String>,
    pub top_score: Option<f32>,
    /// On disk, with all recordings.
    pub bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Listing {
    /// Newest first.
    pub sessions: Vec<SessionSummary>,
    /// Folders that are not a session this version can read. They are left alone.
    pub skipped: usize,
}

fn sessions(root: &Path) -> PathBuf {
    root.join("sessions")
}

/// Where the files of a session are.
pub fn session_dir(root: &Path, id: &str) -> PathBuf {
    sessions(root).join(id)
}

/// Makes a directory for a new session and names it after the local time. Its name is the id.
/// Only the user can look inside, because it will hold recordings of a voice.
pub fn new_session(root: &Path) -> Result<PathBuf> {
    create_unused(&sessions(root), &now())
}

/// Makes a directory for the files of `micky record`, in the same way.
pub fn new_recording(root: &Path) -> Result<PathBuf> {
    create_unused(&root.join("recordings"), &now())
}

/// Makes a private directory for files that will be deleted again.
pub fn new_scratch(temporary: &Path) -> Result<PathBuf> {
    create_unused(temporary, &format!("micky-{}", std::process::id()))
}

fn now() -> String {
    let now = jiff::ZonedDateTime::now();
    now.strftime("%Y%m%d-%H%M%S").to_string()
}

fn create_unused(sessions: &Path, id: &str) -> Result<PathBuf> {
    let mut builder = DirBuilder::new();
    builder.mode(0o700);
    builder.recursive(true).create(sessions)?;
    // From here on an existing directory is an error, so no session can land in an older one.
    builder.recursive(false);
    let mut path = sessions.join(id);
    let mut n = 2;
    loop {
        match builder.create(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                path = sessions.join(format!("{id}-{n}"));
                n += 1;
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// Writes `session.json` into the session's directory, which must exist. A crash halfway leaves
/// the earlier file or none, never a broken one.
pub fn save(root: &Path, session: &SessionRecord) -> Result<()> {
    let dir = session_dir(root, &session.id);
    let draft = dir.join("session.json.tmp");
    fs::write(&draft, serde_json::to_string_pretty(session)?)?;
    fs::rename(draft, dir.join(SESSION_FILE))?;
    Ok(())
}

pub fn list(root: &Path) -> Result<Listing> {
    let mut listing = Listing::default();
    let entries = match fs::read_dir(sessions(root)) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(listing),
        entries => entries?,
    };
    for entry in entries {
        let entry = entry?;
        // Of the entry itself, so links are not followed.
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let id = entry.file_name().to_string_lossy().into_owned();
        match load(root, &id) {
            Ok(session) => listing
                .sessions
                .push(summary(&session, size(&entry.path()))),
            Err(_) => listing.skipped += 1,
        }
    }
    let key = |s: &SessionSummary| (s.created_unix, s.id.clone());
    listing.sessions.sort_by_key(|s| std::cmp::Reverse(key(s)));
    Ok(listing)
}

fn summary(session: &SessionRecord, bytes: u64) -> SessionSummary {
    let pick = session.suggestion.pick.as_ref();
    let picked = session.mics.iter().find(|m| Some(&m.mic.id) == pick);
    let scores = session.mics.iter().filter_map(|m| m.score.as_ref());
    SessionSummary {
        id: session.id.clone(),
        created_unix: session.created_unix,
        mic_names: session.mics.iter().map(|m| m.mic.name.clone()).collect(),
        pick_name: picked.map(|m| m.mic.name.clone()),
        top_score: scores.map(|s| s.total).reduce(f32::max),
        bytes,
    }
}

/// Of all files below a directory. What cannot be read counts as nothing.
fn size(dir: &Path) -> u64 {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    let sizes = entries.map(|entry| match entry.metadata() {
        Ok(data) if data.is_dir() => size(&entry.path()),
        Ok(data) => data.len(),
        Err(_) => 0,
    });
    sizes.sum()
}

/// The directory of a session that exists. The id must be one that micky makes, and the directory
/// a real one, so that neither `..` nor a link can lead anywhere else.
fn existing(root: &Path, id: &str) -> Result<PathBuf> {
    let is_id = id.starts_with(|c: char| c.is_ascii_digit())
        && id.chars().all(|c| c.is_ascii_digit() || c == '-');
    let path = session_dir(root, id);
    match is_id && fs::symlink_metadata(&path).is_ok_and(|data| data.is_dir()) {
        true => Ok(path),
        false => Err(MickyError::Other(format!("there is no test called {id:?}"))),
    }
}

pub fn load(root: &Path, id: &str) -> Result<SessionRecord> {
    #[derive(serde::Deserialize)]
    struct Schema {
        schema: u32,
    }
    let json = fs::read(existing(root, id)?.join(SESSION_FILE))?;
    // First, because the rest of an unknown schema may look like anything.
    let Schema { schema } = serde_json::from_slice(&json)?;
    if schema != SCHEMA {
        let message = format!("this test was saved by another version of micky (schema {schema})");
        return Err(MickyError::Other(message));
    }
    let session = serde_json::from_slice(&json)?;
    // The folder decides, in case it was renamed or copied.
    Ok(SessionRecord {
        id: id.into(),
        ..session
    })
}

/// Deletes a session with all its recordings.
pub fn delete(root: &Path, id: &str) -> Result<()> {
    Ok(fs::remove_dir_all(existing(root, id)?)?)
}

/// The settings that suited a mic in the newest test that heard a voice on it.
pub fn latest_tuning(root: &Path, mic: &MicId) -> Option<MicTuning> {
    let sessions = list(root).ok()?.sessions.into_iter();
    let mut mics = sessions
        .filter_map(|s| load(root, &s.id).ok())
        .flat_map(|s| s.mics);
    // Without a voice there was nothing to tune for.
    let found = mics.find(|m| m.mic.id == *mic && m.metrics.speech_db.is_some());
    found.map(|m| m.tuning)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;
    use crate::tui::screens::compare::tests::{result, session};
    use std::os::unix::fs::PermissionsExt;

    fn write(root: &Path, id: &str, created_unix: i64, mics: &[&str]) -> SessionRecord {
        let mics = mics.iter().enumerate();
        let mics = mics.map(|(i, name)| result(name, -25.0, -60.0 + 15.0 * i as f32, false));
        let record = SessionRecord {
            id: id.into(),
            created_unix,
            ..session(mics.collect())
        };
        fs::create_dir_all(session_dir(root, id)).unwrap();
        save(root, &record).unwrap();
        record
    }

    fn ids(root: &Path) -> Vec<String> {
        let sessions = list(root).unwrap().sessions;
        sessions.into_iter().map(|s| s.id).collect()
    }

    #[test]
    fn saved_sessions_are_listed_loaded_and_deleted() {
        let dir = TempDir::new();
        let root = dir.path();
        assert_eq!(list(root).unwrap(), Listing::default());

        let old = write(root, "20261201-090000", 100, &["Good", "Bad"]);
        write(root, "20261203-090000", 300, &["Good"]);
        write(root, "20261202-090000", 200, &["Good"]);
        write(root, "20261202-090000-2", 200, &["Good"]);
        let newest_first = [
            "20261203-090000",
            "20261202-090000-2",
            "20261202-090000",
            "20261201-090000",
        ];
        assert_eq!(ids(root), newest_first);
        assert_eq!(load(root, &old.id).unwrap(), old);

        // Recordings count too, also those one level down.
        let place = session_dir(root, &old.id);
        fs::create_dir(place.join("aligned")).unwrap();
        fs::write(place.join("aligned/good.wav"), [0; 5_000]).unwrap();
        let json = fs::metadata(place.join(SESSION_FILE)).unwrap().len();
        let summary = list(root).unwrap().sessions.remove(3);
        assert_eq!(summary.bytes, 5_000 + json);
        assert_eq!(summary.mic_names, ["Good", "Bad"]);
        assert_eq!(summary.pick_name.as_deref(), Some("Good"));
        assert_eq!(
            summary.top_score,
            old.mics[0].score.as_ref().map(|s| s.total)
        );

        delete(root, &old.id).unwrap();
        assert!(!place.exists());
        assert_eq!(ids(root), newest_first[..3]);
        assert!(load(root, &old.id).is_err());
    }

    #[test]
    fn what_cannot_be_read_is_counted_and_left_alone() {
        let dir = TempDir::new();
        let root = dir.path();
        let good = write(root, "20261201-090000", 100, &["Good"]);
        let file = |id: &str, text: &str| {
            fs::create_dir(session_dir(root, id)).unwrap();
            fs::write(session_dir(root, id).join(SESSION_FILE), text).unwrap();
        };
        file("1", "{ not json");
        file("2", "");
        let json = serde_json::to_string(&good).unwrap();
        file("3", &json.replace("\"schema\":1", "\"schema\":2"));
        file("4", "{\"schema\":1}");
        file("my own folder", &json);
        fs::create_dir(session_dir(root, "5")).unwrap();
        // Not folders, so not worth counting.
        fs::write(session_dir(root, ".DS_Store"), "x").unwrap();
        std::os::unix::fs::symlink(session_dir(root, &good.id), session_dir(root, "6")).unwrap();

        let listing = list(root).unwrap();
        assert_eq!((listing.sessions.len(), listing.skipped), (1, 6));
        assert_eq!(fs::read_dir(sessions(root)).unwrap().count(), 9);
        let error = load(root, "3").unwrap_err().to_string();
        assert!(error.contains("another version"), "{error}");
    }

    #[test]
    fn a_copied_folder_is_a_session_of_its_own() {
        let dir = TempDir::new();
        let root = dir.path();
        let record = write(root, "1", 100, &["Good"]);
        fs::create_dir(session_dir(root, "2")).unwrap();
        let json = serde_json::to_string(&record).unwrap();
        fs::write(session_dir(root, "2").join(SESSION_FILE), json).unwrap();
        assert_eq!(ids(root), ["2", "1"]);
    }

    #[test]
    fn delete_reaches_only_real_sessions() {
        let dir = TempDir::new();
        let root = dir.path().join("data");
        write(&root, "20261201-090000", 100, &["Good"]);
        let outside = dir.path().join("20261111-111111");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("precious"), "x").unwrap();
        std::os::unix::fs::symlink(&outside, session_dir(&root, "20261111-111111")).unwrap();
        fs::write(session_dir(&root, "7"), "a file").unwrap();

        for id in [
            "",
            ".",
            "..",
            "-",
            "../sessions/20261201-090000",
            "../../20261111-111111",
            outside.to_str().unwrap(),
            "20261111-111111",
            "20261201-090000/",
            "20261201-0900",
            "7",
        ] {
            assert!(delete(&root, id).is_err(), "{id}");
            assert!(load(&root, id).is_err(), "{id}");
        }
        assert!(outside.join("precious").exists());
        assert!(session_dir(&root, "7").exists());
        assert_eq!(ids(&root), ["20261201-090000"]);
        // A link inside a session goes, what it points at stays.
        let link = session_dir(&root, "20261201-090000").join("link");
        std::os::unix::fs::symlink(&outside, link).unwrap();
        delete(&root, "20261201-090000").unwrap();
        assert!(outside.join("precious").exists());
    }

    #[test]
    fn the_newest_tuning_of_a_mic_is_found() {
        let dir = TempDir::new();
        let root = dir.path();
        let tuned = |id: &str, time, gain_db, heard: bool| {
            let mut record = write(root, id, time, &["A", "B"]);
            record.mics[1].tuning.gain_db = gain_db;
            if !heard {
                record.mics[1].metrics.speech_db = None;
            }
            save(root, &record).unwrap();
        };
        let gain = |name: &str| latest_tuning(root, &MicId(name.into())).map(|t| t.gain_db);
        assert_eq!(gain("B"), None);
        tuned("2", 200, 7.0, true);
        tuned("1", 100, 3.0, true);
        assert_eq!(gain("B"), Some(7.0));
        // Nobody spoke in the newest one.
        tuned("3", 300, 0.0, false);
        assert_eq!((gain("B"), gain("C")), (Some(7.0), None));
    }

    #[test]
    fn sessions_get_private_directories_of_their_own() {
        let dir = TempDir::new();
        let root = dir.path().join("data");
        let path = new_session(&root).unwrap();
        let id = path.file_name().unwrap().to_str().unwrap();
        assert!(id.len() >= 15 && id.chars().all(|c| c.is_ascii_digit() || c == '-'));
        for private in [&path, &sessions(&root)] {
            let mode = fs::metadata(private).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        let names: Vec<PathBuf> = (0..3)
            .map(|_| create_unused(&sessions(&root), "20261223-130000").unwrap())
            .collect();
        for (name, end) in names.iter().zip(["130000", "130000-2", "130000-3"]) {
            assert!(name.to_str().unwrap().ends_with(end), "{name:?}");
        }
    }
}
