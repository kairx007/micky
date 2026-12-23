//! Tests saved on disk, one directory each.

use std::fs::{self, DirBuilder};
use std::io::ErrorKind;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use crate::error::Result;
use crate::types::SessionRecord;

const SESSION_FILE: &str = "session.json";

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
    let id = jiff::ZonedDateTime::now()
        .strftime("%Y%m%d-%H%M%S")
        .to_string();
    create_unused(&sessions(root), &id)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;
    use std::os::unix::fs::PermissionsExt;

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
