//! macOS microphone permission.
#![allow(unsafe_code)]

use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};

use crate::error::{MickyError, Result};
use crate::types::{PermissionStatus, Transport, ZeroCause};

pub const DENIED_MESSAGE: &str = "macOS is not allowing microphone access. Open System Settings > \
     Privacy & Security > Microphone, turn on your terminal app (or the app that started herdr), \
     then restart it.";

/// What macOS says about the app hosting this process. It can be wrong when a multiplexer such as
/// herdr hosts the shell, so captured samples are checked as well.
pub fn status() -> PermissionStatus {
    // SAFETY: a constant exported by AVFoundation.
    let Some(audio) = (unsafe { AVMediaTypeAudio }) else {
        return PermissionStatus::Unknown;
    };
    // SAFETY: the audio media type is one of the two this method accepts.
    match unsafe { AVCaptureDevice::authorizationStatusForMediaType(audio) } {
        AVAuthorizationStatus::Authorized => PermissionStatus::Authorized,
        AVAuthorizationStatus::Denied => PermissionStatus::Denied,
        AVAuthorizationStatus::Restricted => PermissionStatus::Restricted,
        AVAuthorizationStatus::NotDetermined => PermissionStatus::NotDetermined,
        _ => PermissionStatus::Unknown,
    }
}

/// Fails when macOS has already said no. An undecided status passes: opening a mic makes macOS ask.
pub fn check(status: PermissionStatus) -> Result<()> {
    match status {
        PermissionStatus::Denied | PermissionStatus::Restricted => {
            Err(MickyError::PermissionDenied)
        }
        PermissionStatus::Authorized
        | PermissionStatus::NotDetermined
        | PermissionStatus::Unknown => Ok(()),
    }
}

/// Explains a mic that delivered only exact zeros.
pub fn diagnose_zeros(
    status: PermissionStatus,
    transport: Transport,
    other_real_mic_has_signal: bool,
) -> ZeroCause {
    if transport.is_virtual() {
        ZeroCause::VirtualIdle
    } else if other_real_mic_has_signal || status == PermissionStatus::Authorized {
        // Permission covers all mics at once, so a working one proves it is granted.
        ZeroCause::MutedOrHardware
    } else {
        ZeroCause::PermissionDenied
    }
}

pub fn zero_message(cause: ZeroCause) -> &'static str {
    match cause {
        ZeroCause::PermissionDenied => DENIED_MESSAGE,
        ZeroCause::VirtualIdle => {
            "This is a virtual input and no app is sending sound to it right now."
        }
        ZeroCause::MutedOrHardware => {
            "The mic is on but completely silent. Check for a mute switch on the mic, and that the \
             laptop lid is open: closing it turns the built-in mic off."
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use PermissionStatus::*;

    #[test]
    fn a_virtual_mic_is_idle_whatever_else_is_true() {
        for status in [Authorized, Denied, Restricted, NotDetermined, Unknown] {
            for other in [false, true] {
                assert_eq!(
                    diagnose_zeros(status, Transport::Virtual, other),
                    ZeroCause::VirtualIdle
                );
            }
        }
    }

    #[test]
    fn another_working_mic_rules_out_permission() {
        for status in [Authorized, Denied, Restricted, NotDetermined, Unknown] {
            assert_eq!(
                diagnose_zeros(status, Transport::Usb, true),
                ZeroCause::MutedOrHardware
            );
        }
    }

    #[test]
    fn granted_permission_points_at_the_hardware() {
        assert_eq!(
            diagnose_zeros(Authorized, Transport::BuiltIn, false),
            ZeroCause::MutedOrHardware
        );
    }

    #[test]
    fn otherwise_permission_is_the_cause() {
        for status in [Denied, Restricted, NotDetermined, Unknown] {
            assert_eq!(
                diagnose_zeros(status, Transport::BuiltIn, false),
                ZeroCause::PermissionDenied
            );
        }
    }

    #[test]
    fn only_a_definite_no_stops_a_capture() {
        for status in [Denied, Restricted] {
            assert_eq!(check(status).unwrap_err().exit_code(), 3);
        }
        for status in [Authorized, NotDetermined, Unknown] {
            assert!(check(status).is_ok());
        }
    }

    #[test]
    fn messages_name_the_fix() {
        let denied = zero_message(ZeroCause::PermissionDenied);
        assert!(denied.contains("Privacy & Security > Microphone") && denied.contains("restart"));
        let hardware = zero_message(ZeroCause::MutedOrHardware);
        assert!(hardware.contains("mute switch") && hardware.contains("lid"));
    }
}
