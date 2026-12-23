//! Finding and opening microphones.

mod transport;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::capture::MicCapture;
use crate::capture::ring::capture_ring;
use crate::error::{MickyError, Result};
use crate::permission;
use crate::types::{MicId, MicInfo};

/// What `AudioBackend::list` found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DeviceList {
    /// Every input, virtual ones included, in display order.
    pub mics: Vec<MicInfo>,
    /// One message per device left out because it could not describe itself. Returned rather than
    /// printed, because stderr would write over the full-screen app.
    pub skipped: Vec<String>,
}

/// Where mics come from, so tests can run without hardware.
pub trait AudioBackend: Send {
    fn list(&self) -> Result<DeviceList>;
    /// The mic is running when this returns.
    fn open(&self, mic: &MicInfo) -> Result<MicCapture>;
}

/// The real devices of this Mac.
pub struct CpalBackend;

impl AudioBackend for CpalBackend {
    fn list(&self) -> Result<DeviceList> {
        let host = cpal::default_host();
        let default_id = host.default_input_device().and_then(|d| d.id().ok());
        let (mut mics, mut skipped) = (Vec::new(), Vec::new());
        for device in host.devices()? {
            match describe(&device, default_id.as_ref()) {
                Ok(Some(mic)) => mics.push(mic),
                Ok(None) => {}
                Err(e) => {
                    let name = device
                        .description()
                        .map_or_else(|_| "an audio device".into(), |d| d.name().to_owned());
                    skipped.push(format!("skipping {name}: {e}"));
                }
            }
        }
        sort(&mut mics);
        Ok(DeviceList { mics, skipped })
    }

    fn open(&self, mic: &MicInfo) -> Result<MicCapture> {
        permission::check(permission::status())?;
        open_device(mic).map_err(|e| MickyError::audio(Some(mic.name.clone()), e))
    }
}

fn open_device(mic: &MicInfo) -> std::result::Result<MicCapture, cpal::Error> {
    let device = cpal::default_host()
        .device_by_id(&mic.id.0.parse()?)
        .ok_or(cpal::ErrorKind::DeviceNotAvailable)?;
    // Always the current format: asking for another rate would change the device for every app.
    let config = device.default_input_config()?.config();
    let (mut sink, source) = capture_ring(config.channels, config.sample_rate);
    let status = sink.status();
    let stream = device.build_input_stream(
        config,
        move |data: &[f32], info: &cpal::InputCallbackInfo| {
            sink.write(data, info.timestamp().capture.as_nanos() as u64);
        },
        move |e| status.on_error(e.kind()),
        None,
    )?;
    stream.play()?;
    let mic = MicInfo {
        sample_rate: config.sample_rate,
        channels: config.channels,
        ..mic.clone()
    };
    Ok(MicCapture::new(mic, source, stream))
}

/// `None` for a device that cannot record, such as speakers.
fn describe(
    device: &cpal::Device,
    default_id: Option<&cpal::DeviceId>,
) -> std::result::Result<Option<MicInfo>, cpal::Error> {
    // Not `supports_input()`: it also says no when the question failed, which would hide a broken
    // mic without a word, and says yes to an input that has no channels.
    if !device.supported_input_configs()?.any(|c| c.channels() > 0) {
        return Ok(None);
    }
    let id = device.id()?;
    let config = device.default_input_config()?;
    Ok(Some(MicInfo {
        name: device.description()?.name().to_owned(),
        transport: transport::transport_for_uid(id.id()),
        sample_rate: config.sample_rate(),
        channels: config.channels(),
        is_default: default_id == Some(&id),
        id: MicId(id.to_string()),
    }))
}

/// The default first, then real mics by name, then virtual ones by name. The id settles equal
/// names, so the order never changes between two calls.
fn sort(mics: &mut [MicInfo]) {
    mics.sort_by_cached_key(|m| {
        (
            !m.is_default,
            m.transport.is_virtual(),
            m.name.to_lowercase(),
            m.id.0.clone(),
        )
    });
}

pub fn visible(mics: &[MicInfo], show_virtual: bool) -> Vec<MicInfo> {
    mics.iter()
        .filter(|m| show_virtual || !m.transport.is_virtual())
        .cloned()
        .collect()
}

/// Finds one mic by its exact id, or else by part of its name, ignoring case.
pub fn find_mic(mics: &[MicInfo], query: &str) -> Result<MicInfo> {
    if let Some(mic) = mics.iter().find(|m| m.id.0 == query) {
        return Ok(mic.clone());
    }
    let wanted = query.trim().to_lowercase();
    let matches: Vec<&MicInfo> = mics
        .iter()
        .filter(|m| !wanted.is_empty() && m.name.to_lowercase().contains(&wanted))
        .collect();
    match matches[..] {
        [] => Err(MickyError::MicNotFound(query.into())),
        [mic] => Ok(mic.clone()),
        // With the ids, because two mics of one model share a name.
        _ => Err(MickyError::AmbiguousMic(
            query.into(),
            matches
                .iter()
                .map(|m| format!("{} ({})", m.name, m.id.0))
                .collect(),
        )),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::types::Transport;

    pub(crate) fn mic(id: &str, name: &str, transport: Transport) -> MicInfo {
        MicInfo {
            id: MicId(id.into()),
            name: name.into(),
            transport,
            sample_rate: 48_000,
            channels: 1,
            is_default: false,
        }
    }

    fn names(mics: &[MicInfo]) -> Vec<&str> {
        mics.iter().map(|m| m.name.as_str()).collect()
    }

    fn desk() -> Vec<MicInfo> {
        vec![
            mic("c:teams", "Microsoft Teams Audio", Transport::Virtual),
            mic("c:usb-b", "USB Mic", Transport::Usb),
            mic("c:loop", "Loopback", Transport::Virtual),
            mic("c:usb-a", "USB Mic", Transport::Usb),
            MicInfo {
                is_default: true,
                ..mic("c:mac", "MacBook Air Microphone", Transport::BuiltIn)
            },
            mic("c:all", "all inputs", Transport::Aggregate),
        ]
    }

    #[test]
    fn default_then_real_then_virtual() {
        let mut mics = desk();
        sort(&mut mics);
        let ids: Vec<&str> = mics.iter().map(|m| m.id.0.as_str()).collect();
        assert_eq!(
            ids,
            ["c:mac", "c:all", "c:usb-a", "c:usb-b", "c:loop", "c:teams"]
        );
        let mut reversed = desk();
        reversed.reverse();
        sort(&mut reversed);
        assert_eq!(reversed, mics);
    }

    #[test]
    fn a_virtual_default_still_comes_first() {
        let mut mics = desk();
        mics.iter_mut().for_each(|m| m.is_default = false);
        mics[0].is_default = true;
        sort(&mut mics);
        assert_eq!(mics[0].name, "Microsoft Teams Audio");
    }

    #[test]
    fn only_virtual_mics_are_hidden() {
        let mics = desk();
        assert_eq!(visible(&mics, true), mics);
        assert_eq!(
            names(&visible(&mics, false)),
            ["USB Mic", "USB Mic", "MacBook Air Microphone", "all inputs"]
        );
    }

    #[test]
    fn finds_by_id_or_part_of_the_name() {
        let mics = desk();
        assert_eq!(find_mic(&mics, "c:usb-b").unwrap().id.0, "c:usb-b");
        assert_eq!(find_mic(&mics, "macBOOK").unwrap().id.0, "c:mac");
        assert_eq!(find_mic(&mics, "teams").unwrap().id.0, "c:teams");
    }

    #[test]
    fn an_exact_id_beats_names_containing_it() {
        let mics = [
            mic("yeti", "Snowball", Transport::Usb),
            mic("x", "Yeti", Transport::Usb),
        ];
        assert_eq!(find_mic(&mics, "yeti").unwrap().name, "Snowball");
    }

    #[test]
    fn ambiguous_names_are_listed_with_their_ids() {
        match find_mic(&desk(), "usb") {
            Err(MickyError::AmbiguousMic(query, found)) => {
                assert_eq!(query, "usb");
                assert_eq!(found, ["USB Mic (c:usb-b)", "USB Mic (c:usb-a)"]);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn unknown_and_empty_queries_find_nothing() {
        for (mics, query) in [
            (desk(), "nope"),
            (desk(), ""),
            (desk(), "  "),
            (vec![], "usb"),
        ] {
            let found = find_mic(&mics, query);
            assert!(
                matches!(found, Err(MickyError::MicNotFound(_))),
                "{found:?}"
            );
        }
    }

    /// Runs anywhere: a machine without a mic gives an empty list, not an error.
    #[test]
    fn listing_real_devices_works_with_or_without_mics() {
        let mics = CpalBackend.list().unwrap().mics;
        for mic in &mics {
            assert!(mic.channels > 0 && mic.sample_rate > 0, "{mic:?}");
            assert_eq!(find_mic(&mics, &mic.id.0).unwrap(), *mic);
        }
        assert!(mics.iter().filter(|m| m.is_default).count() <= 1);
    }
}
