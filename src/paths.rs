//! Where micky keeps its files.

use std::ffi::OsString;
use std::path::PathBuf;

use crate::error::{MickyError, Result};

/// `$MICKY_DATA_DIR` if set, otherwise `~/Library/Application Support/micky`.
/// Only names the directory; it may not exist yet.
pub fn data_dir() -> Result<PathBuf> {
    resolve(std::env::var_os("MICKY_DATA_DIR"), std::env::var_os("HOME"))
}

/// Empty variables count as unset, so nothing lands in the current directory by accident.
fn resolve(data_dir: Option<OsString>, home: Option<OsString>) -> Result<PathBuf> {
    let set = |v: Option<OsString>| v.filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(dir) = set(data_dir) {
        return Ok(dir);
    }
    let home = set(home).ok_or_else(|| {
        MickyError::Other("cannot find your home folder: set HOME or MICKY_DATA_DIR".into())
    })?;
    Ok(home.join("Library/Application Support/micky"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(s: &str) -> Option<OsString> {
        Some(s.into())
    }

    #[test]
    fn override_wins() {
        assert_eq!(
            resolve(os("/tmp/m"), os("/Users/a")).unwrap(),
            PathBuf::from("/tmp/m")
        );
        assert_eq!(
            resolve(os("/tmp/m"), None).unwrap(),
            PathBuf::from("/tmp/m")
        );
    }

    #[test]
    fn defaults_to_application_support() {
        let expected = PathBuf::from("/Users/a/Library/Application Support/micky");
        assert_eq!(resolve(None, os("/Users/a")).unwrap(), expected);
        assert_eq!(resolve(os(""), os("/Users/a")).unwrap(), expected);
    }

    #[test]
    fn no_home_is_an_error() {
        assert!(resolve(None, None).is_err());
        assert!(resolve(None, os("")).is_err());
    }
}
