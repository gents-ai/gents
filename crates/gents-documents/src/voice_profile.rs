use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use serde::{Deserialize, Serialize};

/// How a client holds a hands-free voice conversation: the speech services it
/// calls, when a turn ends, and what it says and understands around approvals.
/// Lean: `ConfigDocuments.Collection.voiceProfile`, `VoiceProfile.violations`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct VoiceProfile {
    pub voice_profile_id: String,
    pub node_did: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub description: Option<String>,
    /// The Agent a conversation talks to. A pack writes
    /// `gents:agent-slot:<slot>` and the install rewrites it.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub agent_did: Option<String>,
    /// The conversation language, e.g. `en`.
    pub language: String,
    pub transcription: VoiceTranscription,
    pub speech: VoiceSpeech,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null"
    )]
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    pub turn: VoiceTurn,
    /// The dictionaries this conversation's words come from, in order: later
    /// ones win, per `VoiceDictionary`.
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "typescript", ts(as = "Option<Vec<String>>", optional = nullable))]
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    pub dictionary_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub created_at: Option<String>,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "typescript", ts(as = "Option<Vec<String>>", optional = nullable))]
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    pub tags: Vec<String>,
}

/// An OpenAI-style `/v1/audio/transcriptions` endpoint; `prompt` is the
/// vocabulary hint the model hears before it transcribes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct VoiceTranscription {
    pub url: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub prompt: Option<String>,
}

/// An OpenAI-style `/v1/audio/speech` endpoint returning raw 16-bit mono PCM
/// at `sample_rate`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct VoiceSpeech {
    pub url: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub voice: Option<String>,
    pub sample_rate: u32,
    /// Fields added to every speech request for options the server takes
    /// beyond the OpenAI ones, such as mlx-audio's `stream`,
    /// `streaming_interval`, `instruct` and `lang_code`. They may not name a
    /// field Gents sets itself (`model`, `input`, `voice`, `response_format`),
    /// and the response must stay raw PCM.
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    #[cfg_attr(
        feature = "typescript",
        ts(
            as = "Option<BTreeMap<String, crate::eval_definition::TsUnknown>>",
            optional = nullable
        )
    )]
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    pub options: BTreeMap<String, serde_json::Value>,
}

impl VoiceSpeech {
    /// The request fields Gents sets on every speech request, which
    /// `options` may not name. Lean: `VoiceProfile.reservedSpeechOptionKeys`.
    pub const RESERVED_OPTIONS: [&'static str; 4] = ["model", "input", "voice", "response_format"];
}

/// When a turn ends. `quick_pause_millis` ends a turn whose words read as
/// finished, `pause_millis` any turn, and `echo_guard_millis` ignores the
/// speaker's own tail. Transcription punctuates nearly every pause as a
/// finished sentence, so `quick_pause_millis` must outlast a breath or a
/// moment's thought.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct VoiceTurn {
    pub pause_millis: u32,
    pub quick_pause_millis: u32,
    pub echo_guard_millis: u32,
}

impl Default for VoiceTurn {
    fn default() -> Self {
        Self {
            pause_millis: 1_500,
            quick_pause_millis: 800,
            echo_guard_millis: 250,
        }
    }
}

/// Typed validation violations matching `VoiceProfile.Violation` in Lean.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceProfileViolation {
    EmptyVoiceProfileId,
    EmptyNodeDid,
    EmptyAgentDid,
    EmptyLanguage,
    EmptyTranscriptionModel,
    EmptySpeechModel,
    InvalidTranscriptionUrl,
    InvalidSpeechUrl,
    SampleRateOutOfRange,
    ReservedSpeechOption,
    PauseMillisOutOfRange,
    QuickPauseMillisOutOfRange,
    EchoGuardMillisOutOfRange,
    EmptyDictionaryId,
    DuplicateDictionaryId,
}

impl VoiceProfile {
    pub const MIN_SAMPLE_RATE: u32 = 8_000;
    pub const MAX_SAMPLE_RATE: u32 = 48_000;
    pub const MIN_PAUSE_MILLIS: u32 = 200;
    pub const MAX_PAUSE_MILLIS: u32 = 5_000;
    pub const MIN_QUICK_PAUSE_MILLIS: u32 = 100;
    pub const MAX_ECHO_GUARD_MILLIS: u32 = 2_000;

    /// Every rule a stored or pack-authored profile satisfies, reported
    /// together so a caller can fix them in one pass.
    /// Lean: `VoiceProfile.violations`.
    pub fn validation_violations(&self) -> Vec<String> {
        self.diagnose()
            .into_iter()
            .map(|(_, message)| message)
            .collect()
    }

    /// Lean: `VoiceProfile.isValid`, `clientSignedCreateCollection "VoiceProfile"`.
    pub fn validate(&self) -> Result<()> {
        let violations = self.validation_violations();
        if violations.is_empty() {
            Ok(())
        } else {
            anyhow::bail!(violations.join("; "))
        }
    }

    fn diagnose(&self) -> Vec<(VoiceProfileViolation, String)> {
        let id = self.voice_profile_id.trim();
        let mut violations = Vec::new();
        self.check_identity(id, &mut violations);
        self.check_endpoints(id, &mut violations);
        self.check_turn(id, &mut violations);
        self.check_dictionaries(id, &mut violations);
        violations
    }

    fn check_identity(&self, id: &str, violations: &mut Vec<(VoiceProfileViolation, String)>) {
        if self.voice_profile_id.trim().is_empty() {
            violations.push((
                VoiceProfileViolation::EmptyVoiceProfileId,
                format!("voice profile {id} voice_profile_id must not be empty"),
            ));
        }
        if self.node_did.trim().is_empty() {
            violations.push((
                VoiceProfileViolation::EmptyNodeDid,
                format!("voice profile {id} node_did must not be empty"),
            ));
        }
        if self
            .agent_did
            .as_deref()
            .is_some_and(|agent_did| agent_did.trim().is_empty())
        {
            violations.push((
                VoiceProfileViolation::EmptyAgentDid,
                format!("voice profile {id} agent_did must not be empty"),
            ));
        }
        if self.language.trim().is_empty() {
            violations.push((
                VoiceProfileViolation::EmptyLanguage,
                format!("voice profile {id} language must not be empty"),
            ));
        }
        if self.transcription.model.trim().is_empty() {
            violations.push((
                VoiceProfileViolation::EmptyTranscriptionModel,
                format!("voice profile {id} transcription model must not be empty"),
            ));
        }
        if self.speech.model.trim().is_empty() {
            violations.push((
                VoiceProfileViolation::EmptySpeechModel,
                format!("voice profile {id} speech model must not be empty"),
            ));
        }
    }

    fn check_endpoints(&self, id: &str, violations: &mut Vec<(VoiceProfileViolation, String)>) {
        for (kind, name, url) in [
            (
                VoiceProfileViolation::InvalidTranscriptionUrl,
                "transcription",
                self.transcription.url.as_str(),
            ),
            (
                VoiceProfileViolation::InvalidSpeechUrl,
                "speech",
                self.speech.url.as_str(),
            ),
        ] {
            let valid = url::Url::parse(url)
                .is_ok_and(|parsed| matches!(parsed.scheme(), "http" | "https"));
            if !valid {
                violations.push((
                    kind,
                    format!("voice profile {id} {name} url must be an absolute http or https URL"),
                ));
            }
        }
        let sample_rate = self.speech.sample_rate;
        if !(Self::MIN_SAMPLE_RATE..=Self::MAX_SAMPLE_RATE).contains(&sample_rate) {
            violations.push((
                VoiceProfileViolation::SampleRateOutOfRange,
                format!(
                    "voice profile {id} speech sample_rate {sample_rate} must be within {}..={}",
                    Self::MIN_SAMPLE_RATE,
                    Self::MAX_SAMPLE_RATE
                ),
            ));
        }
        let reserved: Vec<&str> = self
            .speech
            .options
            .keys()
            .map(String::as_str)
            .filter(|key| VoiceSpeech::RESERVED_OPTIONS.contains(key))
            .collect();
        if !reserved.is_empty() {
            violations.push((
                VoiceProfileViolation::ReservedSpeechOption,
                format!(
                    "voice profile {id} speech options must not set {}, which Gents sets itself",
                    reserved.join(", ")
                ),
            ));
        }
    }

    fn check_turn(&self, id: &str, violations: &mut Vec<(VoiceProfileViolation, String)>) {
        let pause = self.turn.pause_millis;
        if !(Self::MIN_PAUSE_MILLIS..=Self::MAX_PAUSE_MILLIS).contains(&pause) {
            violations.push((
                VoiceProfileViolation::PauseMillisOutOfRange,
                format!(
                    "voice profile {id} turn pause_millis {pause} must be within {}..={}",
                    Self::MIN_PAUSE_MILLIS,
                    Self::MAX_PAUSE_MILLIS
                ),
            ));
        }
        let quick = self.turn.quick_pause_millis;
        if quick < Self::MIN_QUICK_PAUSE_MILLIS || quick > pause {
            violations.push((
                VoiceProfileViolation::QuickPauseMillisOutOfRange,
                format!(
                    "voice profile {id} turn quick_pause_millis {quick} must be within {}..={pause}",
                    Self::MIN_QUICK_PAUSE_MILLIS
                ),
            ));
        }
        let echo_guard = self.turn.echo_guard_millis;
        if echo_guard > Self::MAX_ECHO_GUARD_MILLIS {
            violations.push((
                VoiceProfileViolation::EchoGuardMillisOutOfRange,
                format!(
                    "voice profile {id} turn echo_guard_millis {echo_guard} must be within 0..={}",
                    Self::MAX_ECHO_GUARD_MILLIS
                ),
            ));
        }
    }

    fn check_dictionaries(&self, id: &str, violations: &mut Vec<(VoiceProfileViolation, String)>) {
        if self
            .dictionary_ids
            .iter()
            .any(|dict| dict.trim().is_empty())
        {
            violations.push((
                VoiceProfileViolation::EmptyDictionaryId,
                format!("voice profile {id} dictionary_ids must not carry an empty id"),
            ));
        }
        let mut seen = BTreeSet::new();
        for dictionary in &self.dictionary_ids {
            let trimmed = dictionary.trim();
            if !trimmed.is_empty() && !seen.insert(trimmed) {
                violations.push((
                    VoiceProfileViolation::DuplicateDictionaryId,
                    format!("voice profile {id} dictionary_ids names {dictionary:?} twice"),
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_lean_vocab::families::voice_profile_validation as lean_validation;
    use serde_json::{json, Value};

    fn valid() -> Value {
        json!({
            "voice_profile_id": "desk",
            "node_did": "did:key:n",
            "display_name": "Desk",
            "agent_did": "did:key:agent",
            "language": "en",
            "transcription": {
                "url": "http://127.0.0.1:8080/v1/audio/transcriptions",
                "model": "whisper-1",
                "prompt": "Gents, DefraDB, ACP"
            },
            "speech": {
                "url": "https://voice.example.com/v1/audio/speech",
                "model": "tts-1",
                "voice": "alloy",
                "sample_rate": 24000
            },
            "turn": {"pause_millis": 700, "quick_pause_millis": 250, "echo_guard_millis": 250},
            "dictionary_ids": ["gents-voice", "fred-voice"],
            "tags": ["home"]
        })
    }

    fn profile(value: Value) -> VoiceProfile {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn voice_profile_validation_matches_lean() {
        lean_validation::replay::<VoiceProfileViolation>(|input| {
            let document = VoiceProfile {
                voice_profile_id: input.voice_profile_id.clone(),
                node_did: input.node_did.clone(),
                display_name: None,
                description: None,
                agent_did: input.agent_did.clone(),
                language: input.language.clone(),
                transcription: VoiceTranscription {
                    url: input.transcription_url.clone(),
                    model: input.transcription_model.clone(),
                    prompt: None,
                },
                speech: VoiceSpeech {
                    url: input.speech_url.clone(),
                    model: input.speech_model.clone(),
                    voice: None,
                    sample_rate: u32::try_from(input.sample_rate).expect("sample_rate fits u32"),
                    options: input
                        .speech_option_keys
                        .iter()
                        .map(|key| (key.clone(), Value::Bool(true)))
                        .collect(),
                },
                turn: VoiceTurn {
                    pause_millis: u32::try_from(input.pause_millis).expect("pause_millis fits u32"),
                    quick_pause_millis: u32::try_from(input.quick_pause_millis)
                        .expect("quick_pause_millis fits u32"),
                    echo_guard_millis: u32::try_from(input.echo_guard_millis)
                        .expect("echo_guard_millis fits u32"),
                },
                dictionary_ids: input.dictionary_ids.clone(),
                created_at: None,
                tags: Vec::new(),
            };
            let diagnosed = document.diagnose();
            let messages = document.validation_violations();
            assert_eq!(messages.len(), diagnosed.len(), "{}", input.name);
            assert_eq!(
                document.validate().is_ok(),
                diagnosed.is_empty(),
                "{}",
                input.name
            );
            diagnosed.into_iter().map(|(kind, _)| kind).collect()
        });
    }

    #[test]
    fn a_valid_profile_passes_and_null_defaults_deserialize() {
        let document = profile(valid());
        document.validate().unwrap();
        let minimal_with_nulls = json!({
            "voice_profile_id": "desk", "node_did": "did:key:n", "language": "en",
            "transcription": {"url": "http://h/v1/audio/transcriptions", "model": "m"},
            "speech": {"url": "https://h/v1/audio/speech", "model": "m", "sample_rate": 8000, "options": null},
            "turn": null,
            "dictionary_ids": null
        });
        let document = profile(minimal_with_nulls);
        document.validate().unwrap();
        assert_eq!(
            document.turn,
            VoiceTurn {
                pause_millis: 1_500,
                quick_pause_millis: 800,
                echo_guard_millis: 250
            }
        );
        assert!(document.dictionary_ids.is_empty());
    }

    #[test]
    fn duplicate_dictionary_id_is_rejected_with_clear_message() {
        let mut value = valid();
        value["dictionary_ids"] = json!(["gents-voice", "gents-voice"]);
        let error = format!("{:#}", profile(value).validate().unwrap_err());
        assert!(
            error.contains("dictionary_ids names \"gents-voice\" twice"),
            "{error}"
        );
    }

    #[test]
    fn speech_options_round_trip_and_a_reserved_one_is_named() {
        let mut value = valid();
        value["speech"]["options"] =
            json!({"stream": true, "streaming_interval": 0.32, "instruct": "Calm."});
        let document = profile(value.clone());
        document.validate().unwrap();
        assert_eq!(document.speech.options["streaming_interval"], json!(0.32));
        assert_eq!(
            serde_json::to_value(&document).unwrap()["speech"],
            value["speech"]
        );

        value["speech"]["options"] = json!({"model": "other", "stream": true});
        let error = format!("{:#}", profile(value).validate().unwrap_err());
        assert!(
            error.contains("speech options must not set model, which Gents sets itself"),
            "{error}"
        );
    }
}
