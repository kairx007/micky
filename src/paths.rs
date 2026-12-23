//! Where micky keeps its files.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::PathBuf;

use crate::error::{MickyError, Result};

/// `$MICKY_DATA_DIR` if set, otherwise `~/Library/Application Support/micky`.
/// Only names the directory; it may not exist yet.
pub fn data_dir() -> Result<PathBuf> {
    resolve(std::env::var_os("MICKY_DATA_DIR"), std::env::var_os("HOME"))
}

/// A file name stem for each mic name, in order: lower case, with runs of anything but letters and
/// digits turned into one `-`. Equal ones get `-2`, `-3` and so on.
pub fn slugs<'a>(names: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut taken = HashSet::new();
    names
        .into_iter()
        .map(|name| {
            let base = slug(name);
            let mut candidate = base.clone();
            let mut n = 2;
            while !taken.insert(candidate.clone()) {
                candidate = format!("{base}-{n}");
                n += 1;
            }
            candidate
        })
        .collect()
}

fn slug(name: &str) -> String {
    // macOS allows 255 bytes per file name; a letter takes at most 4.
    const MAX_CHARS: usize = 50;
    let lower = name.to_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let short: String = words.join("-").chars().take(MAX_CHARS).collect();
    match short.trim_end_matches('-') {
        "" => "mic".into(),
        s => s.into(),
    }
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
    fn slugs_are_plain_file_names() {
        let one = |name| slugs([name]).remove(0);
        assert_eq!(one("USB2.0 Device"), "usb2-0-device");
        assert_eq!(one("  Büro / Mikrofon!"), "büro-mikrofon");
        assert_eq!(one("../../etc"), "etc");
        assert_eq!(one("..."), "mic");
        assert!(one(&"x y".repeat(200)).len() <= 50);
    }

    #[test]
    fn equal_slugs_are_numbered() {
        assert_eq!(
            slugs(["USB Mic", "usb-mic", "Other", "USB Mic 2", "USB Mic"]),
            ["usb-mic", "usb-mic-2", "other", "usb-mic-2-2", "usb-mic-3"]
        );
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
