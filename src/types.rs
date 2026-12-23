//! Data types shared by every part of micky.
//!
//! Levels are RMS dB relative to 1.0 (a full-scale sine is -3.01 dBFS) with a floor of -120.
//! They must never be NaN or infinite: JSON would turn those into `null`.

use serde::{Deserialize, Serialize};

/// cpal's `DeviceId` as text: `coreaudio:<uid>`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MicId(pub String);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    BuiltIn,
    Usb,
    Bluetooth,
    Virtual,
    Aggregate,
    Continuity,
    Other,
    Unknown,
}

impl Transport {
    /// Only true virtual drivers. An aggregate device wraps real hardware.
    pub fn is_virtual(self) -> bool {
        self == Transport::Virtual
    }

    /// For people to read.
    pub fn label(self) -> &'static str {
        match self {
            Transport::BuiltIn => "Built-in",
            Transport::Usb => "USB",
            Transport::Bluetooth => "Bluetooth",
            Transport::Virtual => "Virtual",
            Transport::Aggregate => "Aggregate",
            Transport::Continuity => "Continuity",
            Transport::Other => "Other",
            Transport::Unknown => "Unknown",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MicInfo {
    pub id: MicId,
    pub name: String,
    pub transport: Transport,
    pub sample_rate: u32,
    pub channels: u16,
    pub is_default: bool,
}

impl MicInfo {
    /// Using the mic of a headset switches the whole headset to call mode.
    pub fn is_bluetooth(&self) -> bool {
        self.transport == Transport::Bluetooth
    }

    /// For people to read.
    pub fn channels_label(&self) -> String {
        match self.channels {
            1 => "mono".into(),
            2 => "stereo".into(),
            n => n.to_string(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionStatus {
    Authorized,
    Denied,
    Restricted,
    NotDetermined,
    Unknown,
}

/// Why a mic delivered nothing but exact zeros.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZeroCause {
    PermissionDenied,
    VirtualIdle,
    MutedOrHardware,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamState {
    Running,
    /// Unplugged.
    Lost,
    /// The device's sample rate changed.
    Invalidated,
}

/// One callback block. `frame` counts device frames, including dropped ones.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TimeMark {
    pub frame: u64,
    pub len: u32,
    pub host_ns: u64,
}

/// A mic's measured clock: its true rate and the host time of frame 0.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClockFit {
    pub start_ns: u64,
    pub rate_hz: f64,
    pub reliable: bool,
}

/// Mono audio from one mic at its own rate, with gaps filled by zeros.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Recording {
    pub mic: MicInfo,
    pub samples: Vec<f32>,
    pub marks: Vec<TimeMark>,
    pub dropped_frames: u64,
    pub state: StreamState,
}

impl Recording {
    pub fn sample_rate(&self) -> u32 {
        self.mic.sample_rate
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LevelReading {
    pub rms_db: f32,
    pub peak_db: f32,
    pub peak_hold_db: f32,
    pub clipping: bool,
}

/// Third-octave band levels.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Spectrum {
    pub centers_hz: Vec<f32>,
    pub levels_db: Vec<f32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HumReport {
    pub base_hz: f32,
    pub level_db: f32,
    pub present: bool,
}

/// Measured on original audio only, never on optimised audio.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MicMetrics {
    pub noise_db: f32,
    pub speech_db: Option<f32>,
    pub snr_db: Option<f32>,
    pub peak_db: f32,
    pub clip_events: u32,
    pub clip_pct: f32,
    pub hum: HumReport,
    pub low_hz: Option<f32>,
    pub high_hz: Option<f32>,
    pub speech_spectrum: Spectrum,
    pub noise_spectrum: Spectrum,
    pub all_zero: bool,
    pub dropped_frames: u64,
    /// Share of the silence, in percent, that is exactly zero. Real background noise never is.
    #[serde(default)]
    pub zero_pct: f32,
}

impl MicMetrics {
    /// A 16-bit mic without a gate reaches this only with noise below about -84 dBFS, which no
    /// ordinary mic manages. A gate that flickers between zero and the smallest step gave 23 to
    /// 53% in each second.
    const GATE_PCT: f32 = 20.0;

    /// Whether the mic seems to switch itself off when nobody speaks. Its noise then reads lower,
    /// and its speech-to-noise higher, than what is heard along with a voice.
    pub fn has_noise_gate(&self) -> bool {
        !self.all_zero && self.zero_pct >= Self::GATE_PCT
    }
}

/// Points earned per part; `total` is 0..=100.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MicScore {
    pub total: f32,
    pub snr: f32,
    pub bandwidth: f32,
    pub clipping: f32,
    pub level: f32,
    pub hum: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Suggestion {
    pub pick: Option<MicId>,
    pub close_call: bool,
    pub reason: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Preset {
    /// Light clean-up
    Natural,
    /// For most recordings
    #[default]
    ClearVoice,
    /// Strong clean-up
    NoisyRoom,
}

impl SessionRecord {
    /// The result in a few words.
    pub fn verdict(&self) -> String {
        let pick = self.suggestion.pick.as_ref();
        let pick = self.mics.iter().find(|m| Some(&m.mic.id) == pick);
        match pick {
            _ if self.suggestion.close_call => "Too close to call".into(),
            Some(pick) => format!("Best mic: {}", pick.mic.name),
            None => "No suggestion".into(),
        }
    }
}

impl Preset {
    pub const ALL: [Preset; 3] = [Preset::Natural, Preset::ClearVoice, Preset::NoisyRoom];

    /// For people to read.
    pub fn label(self) -> &'static str {
        match self {
            Preset::Natural => "Natural",
            Preset::ClearVoice => "Clear Voice",
            Preset::NoisyRoom => "Noisy Room",
        }
    }

    /// The one after this, starting again after the last.
    pub fn next(self) -> Self {
        let at = Self::ALL.iter().position(|p| *p == self).unwrap_or(0);
        Self::ALL[(at + 1) % Self::ALL.len()]
    }
}

/// Optimiser settings fitted to one mic.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MicTuning {
    pub gain_db: f32,
    pub hum_base_hz: Option<f32>,
    pub low_cut_hz: f32,
    pub low_mid_db: f32,
    pub presence_db: f32,
    pub air_db: f32,
}

/// Changes nothing but rumble.
impl Default for MicTuning {
    fn default() -> Self {
        MicTuning {
            gain_db: 0.0,
            hum_base_hz: None,
            low_cut_hz: 80.0,
            low_mid_db: 0.0,
            presence_db: 0.0,
            air_db: 0.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MicResult {
    pub mic: MicInfo,
    pub metrics: MicMetrics,
    pub score: Option<MicScore>,
    pub zero_cause: Option<ZeroCause>,
    pub state: StreamState,
    pub tuning: MicTuning,
    /// File name inside the session directory.
    pub original_file: String,
    /// File name inside the session directory.
    pub optimised_file: Option<String>,
}

/// One guided test, saved as `session.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionRecord {
    pub schema: u32,
    pub id: String,
    pub created_unix: i64,
    pub preset: Preset,
    pub mics: Vec<MicResult>,
    pub suggestion: Suggestion,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mic(id: &str, transport: Transport) -> MicInfo {
        MicInfo {
            id: MicId(id.into()),
            name: format!("Mic \"{id}\" é"),
            transport,
            sample_rate: 44_100,
            channels: 2,
            is_default: true,
        }
    }

    fn spectrum(offset: f32) -> Spectrum {
        Spectrum {
            centers_hz: vec![50.0, 63.0, 1000.0, 20_000.0],
            levels_db: vec![-120.0, -63.1 + offset, -33.333_332 + offset, -0.1],
        }
    }

    fn filled_session() -> SessionRecord {
        let full = MicResult {
            mic: mic("coreaudio:usb", Transport::Usb),
            metrics: MicMetrics {
                noise_db: -61.7,
                speech_db: Some(-23.4),
                snr_db: Some(38.299_99),
                peak_db: -3.01,
                clip_events: 2,
                clip_pct: 0.012_345,
                hum: HumReport {
                    base_hz: 50.0,
                    level_db: -71.3,
                    present: true,
                },
                low_hz: Some(100.0),
                high_hz: Some(12_500.0),
                speech_spectrum: spectrum(0.0),
                noise_spectrum: spectrum(-30.1),
                all_zero: false,
                dropped_frames: u64::MAX,
                zero_pct: 12.5,
            },
            score: Some(MicScore {
                total: 87.6,
                snr: 37.7,
                bandwidth: 20.0,
                clipping: 13.1,
                level: 15.0,
                hum: 1.8,
            }),
            zero_cause: None,
            state: StreamState::Running,
            tuning: MicTuning {
                gain_db: 3.4,
                hum_base_hz: Some(50.0),
                low_cut_hz: 80.0,
                low_mid_db: -1.25,
                presence_db: 0.7,
                air_db: -1.5,
            },
            original_file: "usb.wav".into(),
            optimised_file: Some("usb.optimised.wav".into()),
        };
        let mut empty = full.clone();
        empty.mic = mic("coreaudio:builtin", Transport::BuiltIn);
        empty.metrics.speech_db = None;
        empty.metrics.snr_db = None;
        empty.metrics.low_hz = None;
        empty.metrics.high_hz = None;
        empty.metrics.all_zero = true;
        empty.score = None;
        empty.zero_cause = Some(ZeroCause::MutedOrHardware);
        empty.state = StreamState::Lost;
        empty.tuning.hum_base_hz = None;
        empty.optimised_file = None;
        SessionRecord {
            schema: 1,
            id: "20261223-130000".into(),
            created_unix: 1_798_030_800,
            preset: Preset::NoisyRoom,
            suggestion: Suggestion {
                pick: Some(full.mic.id.clone()),
                close_call: false,
                reason: "Only mic with usable speech.".into(),
            },
            mics: vec![full, empty],
        }
    }

    #[test]
    fn session_survives_json_round_trip() {
        let session = filled_session();
        for json in [
            serde_json::to_string(&session).unwrap(),
            serde_json::to_string_pretty(&session).unwrap(),
        ] {
            let back: SessionRecord = serde_json::from_str(&json).unwrap();
            assert_eq!(back, session);
        }
    }

    #[test]
    fn enums_and_ids_use_plain_snake_case_strings() {
        let json = |v: serde_json::Result<String>| v.unwrap();
        assert_eq!(
            json(serde_json::to_string(&Transport::BuiltIn)),
            r#""built_in""#
        );
        assert_eq!(
            json(serde_json::to_string(&Preset::ClearVoice)),
            r#""clear_voice""#
        );
        assert_eq!(
            json(serde_json::to_string(&ZeroCause::VirtualIdle)),
            r#""virtual_idle""#
        );
        assert_eq!(
            json(serde_json::to_string(&PermissionStatus::NotDetermined)),
            r#""not_determined""#
        );
        assert_eq!(json(serde_json::to_string(&StreamState::Lost)), r#""lost""#);
        assert_eq!(
            json(serde_json::to_string(&MicId("coreaudio:x".into()))),
            r#""coreaudio:x""#
        );
    }

    #[test]
    fn only_virtual_transport_is_virtual() {
        assert!(Transport::Virtual.is_virtual());
        for t in [
            Transport::BuiltIn,
            Transport::Usb,
            Transport::Bluetooth,
            Transport::Aggregate,
            Transport::Continuity,
            Transport::Other,
            Transport::Unknown,
        ] {
            assert!(!t.is_virtual(), "{t:?}");
        }
    }

    #[test]
    fn clear_voice_is_the_default_preset() {
        assert_eq!(Preset::default(), Preset::ClearVoice);
    }

    #[test]
    fn recording_rate_is_the_mics_rate() {
        let rec = Recording {
            mic: mic("a", Transport::Usb),
            samples: vec![],
            marks: vec![],
            dropped_frames: 0,
            state: StreamState::Running,
        };
        assert_eq!(rec.sample_rate(), 44_100);
    }
}
