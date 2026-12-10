use serde::{Deserialize, Serialize};

/// The numbers that tune the conversation. A dictionary sets only the ones it
/// changes; Gents keeps the defaults, which a layered script fills in.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, schemars::JsonSchema)]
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
    pub const MAX_VOICED: f32 = 1.0;
    pub const MIN_SPEECH_MILLIS_FLOOR: u32 = 16;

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
        }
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
}
