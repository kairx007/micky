//! The one error type, and the process exit code each error maps to.

use std::fmt;

pub type Result<T> = std::result::Result<T, MickyError>;

#[derive(Debug)]
pub enum MickyError {
    Audio {
        mic: Option<String>,
        source: cpal::Error,
    },
    PermissionDenied,
    NoMics,
    /// The app was started without a terminal to draw on.
    NotATerminal,
    MicNotFound(String),
    /// The query and a description of each mic it matched.
    AmbiguousMic(String, Vec<String>),
    Io(std::io::Error),
    Wav(hound::Error),
    Json(serde_json::Error),
    /// The command line asks for something impossible.
    Usage(String),
    /// The user ended a command before it had a result.
    Cancelled,
    Other(String),
}

impl MickyError {
    /// Wraps a cpal error, keeping a refused permission recognisable as one.
    pub fn audio(mic: Option<String>, source: cpal::Error) -> Self {
        match source.kind() {
            cpal::ErrorKind::PermissionDenied => MickyError::PermissionDenied,
            _ => MickyError::Audio { mic, source },
        }
    }

    /// 1 general, 2 wrong usage (also used by clap itself), 3 permission denied, 4 no usable mic.
    pub fn exit_code(&self) -> u8 {
        match self {
            MickyError::NotATerminal | MickyError::Usage(_) => 2,
            MickyError::PermissionDenied => 3,
            MickyError::NoMics | MickyError::MicNotFound(_) => 4,
            MickyError::Audio { .. }
            | MickyError::AmbiguousMic(..)
            | MickyError::Io(_)
            | MickyError::Wav(_)
            | MickyError::Json(_)
            | MickyError::Cancelled
            | MickyError::Other(_) => 1,
        }
    }

    /// For scripts, in JSON output. These never change.
    pub fn code(&self) -> &'static str {
        match self {
            MickyError::Audio { .. } => "audio",
            MickyError::PermissionDenied => "permission_denied",
            MickyError::NoMics => "no_mics",
            MickyError::NotATerminal => "not_a_terminal",
            MickyError::MicNotFound(_) => "mic_not_found",
            MickyError::AmbiguousMic(..) => "ambiguous_mic",
            MickyError::Io(_) => "io",
            MickyError::Wav(_) => "wav",
            MickyError::Json(_) => "json",
            MickyError::Usage(_) => "usage",
            MickyError::Cancelled => "cancelled",
            MickyError::Other(_) => "other",
        }
    }
}

impl fmt::Display for MickyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MickyError::Audio {
                mic: Some(mic),
                source,
            } => write!(f, "{mic}: {source}"),
            MickyError::Audio { mic: None, source } => write!(f, "audio error: {source}"),
            MickyError::PermissionDenied => f.write_str(crate::permission::DENIED_MESSAGE),
            MickyError::NoMics => f.write_str("no usable microphone found"),
            MickyError::NotATerminal => {
                f.write_str("the app needs a terminal. To see your microphones, run: micky list")
            }
            MickyError::MicNotFound(query) => {
                write!(f, "no microphone matches \"{query}\"; see `micky list`")
            }
            MickyError::AmbiguousMic(query, names) => write!(
                f,
                "\"{query}\" matches more than one microphone: {}",
                names.join(", ")
            ),
            MickyError::Io(e) => write!(f, "file error: {e}"),
            MickyError::Wav(e) => write!(f, "WAV error: {e}"),
            MickyError::Json(e) => write!(f, "JSON error: {e}"),
            MickyError::Cancelled => f.write_str("cancelled"),
            MickyError::Usage(message) | MickyError::Other(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for MickyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            MickyError::Audio { source, .. } => Some(source),
            MickyError::Io(e) => Some(e),
            MickyError::Wav(e) => Some(e),
            MickyError::Json(e) => Some(e),
            MickyError::PermissionDenied
            | MickyError::NoMics
            | MickyError::NotATerminal
            | MickyError::MicNotFound(_)
            | MickyError::AmbiguousMic(..)
            | MickyError::Usage(_)
            | MickyError::Cancelled
            | MickyError::Other(_) => None,
        }
    }
}

impl From<cpal::Error> for MickyError {
    fn from(e: cpal::Error) -> Self {
        MickyError::audio(None, e)
    }
}

impl From<std::io::Error> for MickyError {
    fn from(e: std::io::Error) -> Self {
        MickyError::Io(e)
    }
}

impl From<hound::Error> for MickyError {
    fn from(e: hound::Error) -> Self {
        MickyError::Wav(e)
    }
}

impl From<serde_json::Error> for MickyError {
    fn from(e: serde_json::Error) -> Self {
        MickyError::Json(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::error::Error as _;

    #[test]
    fn exit_codes() {
        let io = || std::io::Error::other("disk");
        let json = serde_json::from_str::<u32>("x").unwrap_err();
        let cases = [
            (MickyError::PermissionDenied, 3),
            (MickyError::NoMics, 4),
            (MickyError::NotATerminal, 2),
            (MickyError::MicNotFound("x".into()), 4),
            (MickyError::AmbiguousMic("x".into(), vec![]), 1),
            (MickyError::Io(io()), 1),
            (MickyError::Wav(hound::Error::IoError(io())), 1),
            (MickyError::Json(json), 1),
            (MickyError::Other("x".into()), 1),
        ];
        for (error, code) in cases {
            assert_eq!(error.exit_code(), code, "{error}");
        }
    }

    #[test]
    fn cpal_errors_keep_their_meaning() {
        let denied = cpal::Error::new(cpal::ErrorKind::PermissionDenied);
        assert!(matches!(
            MickyError::from(denied),
            MickyError::PermissionDenied
        ));

        let gone = cpal::Error::new(cpal::ErrorKind::DeviceNotAvailable);
        let e = MickyError::audio(Some("USB Mic".into()), gone);
        assert_eq!(e.exit_code(), 1);
        assert!(e.to_string().starts_with("USB Mic: "));
        assert!(e.source().is_some());
    }

    #[test]
    fn messages_say_what_to_do() {
        let denied = MickyError::PermissionDenied.to_string();
        assert!(denied.contains("System Settings > Privacy & Security > Microphone"));
        assert!(denied.contains("restart"));

        let both = MickyError::AmbiguousMic("usb".into(), vec!["USB A".into(), "USB B".into()]);
        assert!(both.to_string().ends_with("USB A, USB B"));
    }
}
