use serde::{Deserialize, Serialize};

/// The numbers that tune the conversation. A dictionary sets only the ones it
/// changes; Gents keeps the defaults, which a layered script fills in.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct VoiceListening {
    /// Characters said since the last offer; zero never offers.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub chunk_chars: Option<u32>,
    /// A sentence shorter than this waits for the next one.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub min_sentence_chars: Option<u32>,
    /// The earshot score at which a 16 ms frame is voiced.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub voiced: Option<f32>,
    /// The RMS at which a voiced run is the user rather than echo.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub loud_rms: Option<f64>,
    /// The RMS below which a turn's audio is silence.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub silent_rms: Option<f64>,
    /// How long speech over playing audio must last to be the user.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub confirm_millis: Option<u32>,
    /// A turn voiced for less than this is noise.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub min_speech_millis: Option<u32>,
    /// How long after playback ends the speaker's echo may still arrive.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub output_delay_millis: Option<u64>,
    /// A turn longer than this ends as if the user paused.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub max_turn_millis: Option<u32>,
    /// How often the open turn is transcribed again to show it as they speak.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub live_every_millis: Option<u64>,
    /// A phantom transcript in a turn voiced for less than this is dropped.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub phantom_voiced_millis: Option<u32>,
}

impl VoiceListening {
    pub const CHUNK_CHARS: u32 = 300;
    pub const MIN_SENTENCE_CHARS: u32 = 24;
    pub const VOICED: f32 = 0.7;
    pub const LOUD_RMS: f64 = 519.0;
    pub const SILENT_RMS: f64 = 33.0;
    pub const CONFIRM_MILLIS: u32 = 240;
    pub const MIN_SPEECH_MILLIS: u32 = 200;
    pub const OUTPUT_DELAY_MILLIS: u64 = 400;
    pub const MAX_TURN_MILLIS: u32 = 60_000;
    pub const LIVE_EVERY_MILLIS: u64 = 1_000;
    pub const PHANTOM_VOICED_MILLIS: u32 = 400;
    pub const MAX_VOICED: f32 = 1.0;
    /// Signed 16-bit PCM samples lie in `-32768..=32767`, so RMS never exceeds
    /// `32768.0`. Any threshold above this can never be reached by microphone
    /// input.
    pub const MAX_PCM_RMS: f64 = 32_768.0;
    pub const MIN_SPEECH_MILLIS_FLOOR: u32 = 16;
    /// A confirmation span shorter than a frame would confirm nothing.
    pub const CONFIRM_MILLIS_FLOOR: u32 = 16;
    /// A duration past the hosting process's patience is a typo, not a setting.
    pub const MAX_MILLIS: u64 = 600_000;

    pub(crate) fn overlay(&self, later: &VoiceListening) -> VoiceListening {
        VoiceListening {
            chunk_chars: later.chunk_chars.or(self.chunk_chars),
            min_sentence_chars: later.min_sentence_chars.or(self.min_sentence_chars),
            voiced: later.voiced.or(self.voiced),
            loud_rms: later.loud_rms.or(self.loud_rms),
            silent_rms: later.silent_rms.or(self.silent_rms),
            confirm_millis: later.confirm_millis.or(self.confirm_millis),
            min_speech_millis: later.min_speech_millis.or(self.min_speech_millis),
            output_delay_millis: later.output_delay_millis.or(self.output_delay_millis),
            max_turn_millis: later.max_turn_millis.or(self.max_turn_millis),
            live_every_millis: later.live_every_millis.or(self.live_every_millis),
            phantom_voiced_millis: later.phantom_voiced_millis.or(self.phantom_voiced_millis),
        }
    }

    /// Per-field bounds checked on a single dictionary without comparing
    /// against default counterparts, so an overlay can narrow one half of a
    /// paired setting (`chunk_chars` / `min_sentence_chars`, `loud_rms` /
    /// `silent_rms`, `max_turn_millis` / `min_speech_millis`) that another
    /// layer pairs with it. Cross-field checks run in [`Self::violations`]
    /// after layering.
    pub(crate) fn field_violations(&self) -> Vec<String> {
        let mut violations = Vec::new();
        if let Some(voiced) = self.voiced {
            if !(0.0..=Self::MAX_VOICED).contains(&voiced) || !voiced.is_finite() {
                violations.push(format!(
                    "voiced {voiced} must be within 0..={}",
                    Self::MAX_VOICED
                ));
            } else if voiced <= 0.0 {
                violations
                    .push("voiced must be greater than zero, or no frame is speech".to_owned());
            }
        }
        for (name, value) in [("loud_rms", self.loud_rms), ("silent_rms", self.silent_rms)] {
            let Some(value) = value else { continue };
            if !value.is_finite() || value <= 0.0 {
                violations.push(format!(
                    "{name} must be a positive number, or no sound is the user and none is silence"
                ));
            } else if value > Self::MAX_PCM_RMS {
                violations.push(format!(
                    "{name} {value} must not exceed {} (16-bit PCM maximum)",
                    Self::MAX_PCM_RMS
                ));
            }
        }
        if let Some(confirm_millis) = self.confirm_millis {
            if confirm_millis < Self::CONFIRM_MILLIS_FLOOR {
                violations.push(format!(
                    "confirm_millis must be at least {}, or speech over the agent is never confirmed",
                    Self::CONFIRM_MILLIS_FLOOR
                ));
            }
        }
        if let Some(min_speech_millis) = self.min_speech_millis {
            if min_speech_millis < Self::MIN_SPEECH_MILLIS_FLOOR {
                violations.push(format!(
                    "min_speech_millis must be at least {}",
                    Self::MIN_SPEECH_MILLIS_FLOOR
                ));
            }
        }
        for (name, value) in [
            ("confirm_millis", self.confirm_millis.map(u64::from)),
            ("min_speech_millis", self.min_speech_millis.map(u64::from)),
            ("output_delay_millis", self.output_delay_millis),
            ("max_turn_millis", self.max_turn_millis.map(u64::from)),
            ("live_every_millis", self.live_every_millis),
            (
                "phantom_voiced_millis",
                self.phantom_voiced_millis.map(u64::from),
            ),
        ] {
            if let Some(value) = value {
                if value > Self::MAX_MILLIS {
                    violations.push(format!(
                        "{name} {value} is past the most a conversation waits, {}",
                        Self::MAX_MILLIS
                    ));
                }
            }
        }
        violations
    }

    /// Every violation of the bounds a resolved conversation needs (both
    /// per-field bounds and cross-field constraints after layering), named so a
    /// pack author fixes them in one pass. A zero chunk bound and a zero live
    /// interval both mean "never", so they are allowed.
    pub(crate) fn violations(&self) -> Vec<String> {
        let concrete = self.concrete();
        let mut violations = concrete.field_violations();
        if concrete.min_sentence_chars() > concrete.chunk_chars() && concrete.chunk_chars() > 0 {
            violations.push(format!(
                "min_sentence_chars {} must not exceed chunk_chars {}",
                concrete.min_sentence_chars(),
                concrete.chunk_chars()
            ));
        }
        if concrete.silent_rms() > concrete.loud_rms() {
            violations.push(format!(
                "silent_rms {} must not exceed loud_rms {}",
                concrete.silent_rms(),
                concrete.loud_rms()
            ));
        }
        if concrete.max_turn_millis() < concrete.min_speech_millis() {
            violations.push(format!(
                "max_turn_millis {} must be at least min_speech_millis {}",
                concrete.max_turn_millis(),
                concrete.min_speech_millis()
            ));
        }
        violations
    }

    pub(crate) fn concrete(&self) -> VoiceListening {
        VoiceListening {
            chunk_chars: Some(self.chunk_chars()),
            min_sentence_chars: Some(self.min_sentence_chars()),
            voiced: Some(self.voiced()),
            loud_rms: Some(self.loud_rms()),
            silent_rms: Some(self.silent_rms()),
            confirm_millis: Some(self.confirm_millis()),
            min_speech_millis: Some(self.min_speech_millis()),
            output_delay_millis: Some(self.output_delay_millis()),
            max_turn_millis: Some(self.max_turn_millis()),
            live_every_millis: Some(self.live_every_millis()),
            phantom_voiced_millis: Some(self.phantom_voiced_millis()),
        }
    }

    pub fn chunk_chars(&self) -> u32 {
        self.chunk_chars.unwrap_or(Self::CHUNK_CHARS)
    }

    pub fn min_sentence_chars(&self) -> u32 {
        self.min_sentence_chars.unwrap_or(Self::MIN_SENTENCE_CHARS)
    }

    pub fn voiced(&self) -> f32 {
        self.voiced.unwrap_or(Self::VOICED)
    }

    pub fn loud_rms(&self) -> f64 {
        self.loud_rms.unwrap_or(Self::LOUD_RMS)
    }

    pub fn silent_rms(&self) -> f64 {
        self.silent_rms.unwrap_or(Self::SILENT_RMS)
    }

    pub fn confirm_millis(&self) -> u32 {
        self.confirm_millis.unwrap_or(Self::CONFIRM_MILLIS)
    }

    pub fn min_speech_millis(&self) -> u32 {
        self.min_speech_millis.unwrap_or(Self::MIN_SPEECH_MILLIS)
    }

    pub fn output_delay_millis(&self) -> u64 {
        self.output_delay_millis
            .unwrap_or(Self::OUTPUT_DELAY_MILLIS)
    }

    pub fn max_turn_millis(&self) -> u32 {
        self.max_turn_millis.unwrap_or(Self::MAX_TURN_MILLIS)
    }

    pub fn live_every_millis(&self) -> u64 {
        self.live_every_millis.unwrap_or(Self::LIVE_EVERY_MILLIS)
    }

    pub fn phantom_voiced_millis(&self) -> u32 {
        self.phantom_voiced_millis
            .unwrap_or(Self::PHANTOM_VOICED_MILLIS)
    }
}
