//! How a device is connected, asked from CoreAudio because cpal does not report it on macOS.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr::{NonNull, null};

use objc2_core_audio::*;
use objc2_core_foundation::CFString;

use crate::types::Transport;

/// `uid` is the CoreAudio UID, without cpal's `coreaudio:` prefix. Any failure gives `Unknown`.
pub(crate) fn transport_for_uid(uid: &str) -> Transport {
    let uid = CFString::from_str(uid);
    let system = kAudioObjectSystemObject as AudioObjectID;
    read_u32(
        system,
        kAudioHardwarePropertyTranslateUIDToDevice,
        Some(&uid),
    )
    // An unknown UID is not an error: CoreAudio answers with the null object.
    .filter(|device| *device != kAudioObjectUnknown)
    .and_then(|device| read_u32(device, kAudioDevicePropertyTransportType, None))
    .map_or(Transport::Unknown, from_code)
}

/// Reads a global-scope property holding a `u32` (which `AudioObjectID` also is).
fn read_u32(
    object: AudioObjectID,
    selector: AudioObjectPropertySelector,
    qualifier: Option<&CFString>,
) -> Option<u32> {
    let address = AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMain,
    };
    // The qualifier is the CFString reference itself, so CoreAudio gets a pointer to a pointer.
    let string: *const CFString = qualifier.map_or(null(), |q| q);
    let (qualifier_size, qualifier_data) = match qualifier {
        Some(_) => (
            size_of::<*const CFString>() as u32,
            (&raw const string).cast::<c_void>(),
        ),
        None => (0, null()),
    };
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: every pointer refers to a local that outlives the call, `qualifier` keeps the string
    // alive, and `size` is the size of `value`, so CoreAudio cannot write past it.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&address),
            qualifier_size,
            qualifier_data,
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast(),
        )
    };
    (status == 0 && size as usize == size_of::<u32>()).then_some(value)
}

fn from_code(code: u32) -> Transport {
    // The plain ContinuityCapture code is deprecated, but older macOS versions report it.
    #[allow(non_upper_case_globals, deprecated)]
    match code {
        kAudioDeviceTransportTypeUnknown => Transport::Unknown,
        kAudioDeviceTransportTypeBuiltIn => Transport::BuiltIn,
        kAudioDeviceTransportTypeUSB => Transport::Usb,
        kAudioDeviceTransportTypeBluetooth | kAudioDeviceTransportTypeBluetoothLE => {
            Transport::Bluetooth
        }
        kAudioDeviceTransportTypeVirtual => Transport::Virtual,
        kAudioDeviceTransportTypeAggregate | kAudioDeviceTransportTypeAutoAggregate => {
            Transport::Aggregate
        }
        kAudioDeviceTransportTypeContinuityCapture
        | kAudioDeviceTransportTypeContinuityCaptureWired
        | kAudioDeviceTransportTypeContinuityCaptureWireless => Transport::Continuity,
        _ => Transport::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_transport_code_is_mapped() {
        // Written as the four-character codes from Apple's header, not the constants used above.
        let cases = [
            (b"bltn", Transport::BuiltIn),
            (b"usb ", Transport::Usb),
            (b"blue", Transport::Bluetooth),
            (b"blea", Transport::Bluetooth),
            (b"virt", Transport::Virtual),
            (b"grup", Transport::Aggregate),
            (b"fgrp", Transport::Aggregate),
            (b"ccap", Transport::Continuity),
            (b"ccwd", Transport::Continuity),
            (b"ccwl", Transport::Continuity),
            (b"thun", Transport::Other),
            (b"hdmi", Transport::Other),
            (b"zzzz", Transport::Other),
            (&[0; 4], Transport::Unknown),
        ];
        for (code, expected) in cases {
            assert_eq!(from_code(u32::from_be_bytes(*code)), expected, "{code:?}");
        }
    }

    #[test]
    fn a_missing_device_is_unknown() {
        assert_eq!(transport_for_uid("no-such-device"), Transport::Unknown);
        assert_eq!(transport_for_uid(""), Transport::Unknown);
    }
}
