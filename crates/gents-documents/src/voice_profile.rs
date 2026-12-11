use std::collections::BTreeSet;

use anyhow::Result;
use serde::{Deserialize, Serialize};

/// How a client holds a hands-free voice conversation: the speech services it
/// calls, when a turn ends, and what it says and understands around approvals.
/// Lean: `ConfigDocuments.Collection.voiceProfile`, `VoiceProfile.violations`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, schemars::JsonSchema)]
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
    #[schemars(transform = crate::accepts_null)]
    pub turn: VoiceTurn,
    pub phrases: VoicePhrases,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub created_at: Option<String>,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "typescript", ts(as = "Option<Vec<String>>", optional = nullable))]
    #[schemars(transform = crate::accepts_null)]
    pub tags: Vec<String>,
}

/// An OpenAI-style `/v1/audio/transcriptions` endpoint; `prompt` is the
/// vocabulary hint the model hears before it transcribes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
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
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct VoiceSpeech {
    pub url: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub voice: Option<String>,
    pub sample_rate: u32,
}

/// When a turn ends. `quick_pause_millis` ends a turn whose words read as
/// finished, `pause_millis` any turn, and `echo_guard_millis` ignores the
/// speaker's own tail. Transcription punctuates nearly every pause as a
/// finished sentence, so `quick_pause_millis` must outlast a breath or a
/// moment's thought.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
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

/// What the client says and understands around approvals.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct VoicePhrases {
    pub say: VoiceSay,
    pub yes: Vec<String>,
    pub no: Vec<String>,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null"
    )]
    #[schemars(transform = crate::accepts_null)]
    pub fillers: Vec<String>,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null"
    )]
    #[schemars(transform = crate::accepts_null)]
    pub corrections: Vec<VoiceCorrection>,
}

/// The sentences the client speaks; `approval` contains `{question}`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct VoiceSay {
    pub approval: String,
    pub approval_again: String,
    pub approved: String,
    pub denied: String,
    pub no_answer: String,
}

/// A case-insensitive pattern the client rewrites in transcribed speech (a
/// misheard name or a homophone).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct VoiceCorrection {
    pub pattern: String,
    pub replacement: String,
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
    PauseMillisOutOfRange,
    QuickPauseMillisOutOfRange,
    EchoGuardMillisOutOfRange,
    ApprovalMissingQuestionSlot,
    EmptySayApproval,
    EmptySayApprovalAgain,
    EmptySayApproved,
    EmptySayDenied,
    EmptySayNoAnswer,
    EmptyYesList,
    BlankYesWord,
    EmptyNoList,
    BlankNoWord,
    OverlappingYesNoWord,
    InvalidCorrectionPattern,
}

impl VoiceProfile {
    pub const MIN_SAMPLE_RATE: u32 = 8_000;
    pub const MAX_SAMPLE_RATE: u32 = 48_000;
    pub const MIN_PAUSE_MILLIS: u32 = 200;
    pub const MAX_PAUSE_MILLIS: u32 = 5_000;
    pub const MIN_QUICK_PAUSE_MILLIS: u32 = 100;
    pub const MAX_ECHO_GUARD_MILLIS: u32 = 2_000;
    pub const APPROVAL_QUESTION: &'static str = "{question}";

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
        self.check_say(id, &mut violations);
        self.check_phrase_words(id, &mut violations);
        self.check_corrections(id, &mut violations);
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

    fn check_say(&self, id: &str, violations: &mut Vec<(VoiceProfileViolation, String)>) {
        let say = &self.phrases.say;
        if !say.approval.contains(Self::APPROVAL_QUESTION) {
            violations.push((
                VoiceProfileViolation::ApprovalMissingQuestionSlot,
                format!(
                    "voice profile {id} phrases say approval must contain {}",
                    Self::APPROVAL_QUESTION
                ),
            ));
        }
        for (kind, name, value) in [
            (
                VoiceProfileViolation::EmptySayApproval,
                "approval",
                say.approval.as_str(),
            ),
            (
                VoiceProfileViolation::EmptySayApprovalAgain,
                "approval_again",
                say.approval_again.as_str(),
            ),
            (
                VoiceProfileViolation::EmptySayApproved,
                "approved",
                say.approved.as_str(),
            ),
            (
                VoiceProfileViolation::EmptySayDenied,
                "denied",
                say.denied.as_str(),
            ),
            (
                VoiceProfileViolation::EmptySayNoAnswer,
                "no_answer",
                say.no_answer.as_str(),
            ),
        ] {
            if value.trim().is_empty() {
                violations.push((
                    kind,
                    format!("voice profile {id} phrases say {name} must not be empty"),
                ));
            }
        }
    }

    fn check_phrase_words(&self, id: &str, violations: &mut Vec<(VoiceProfileViolation, String)>) {
        for (empty_kind, blank_kind, name, words) in [
            (
                VoiceProfileViolation::EmptyYesList,
                VoiceProfileViolation::BlankYesWord,
                "yes",
                &self.phrases.yes,
            ),
            (
                VoiceProfileViolation::EmptyNoList,
                VoiceProfileViolation::BlankNoWord,
                "no",
                &self.phrases.no,
            ),
        ] {
            if words.is_empty() {
                violations.push((
                    empty_kind,
                    format!("voice profile {id} phrases {name} must name at least one word"),
                ));
            }
            if words.iter().any(|word| word.trim().is_empty()) {
                violations.push((
                    blank_kind,
                    format!("voice profile {id} phrases {name} must not carry an empty word"),
                ));
            }
        }
        let yes_words: BTreeSet<String> = self
            .phrases
            .yes
            .iter()
            .map(|word| word.trim().to_lowercase())
            .filter(|word| !word.is_empty())
            .collect();
        if self.phrases.no.iter().any(|word| {
            let normalized = word.trim().to_lowercase();
            !normalized.is_empty() && yes_words.contains(&normalized)
        }) {
            violations.push((
                VoiceProfileViolation::OverlappingYesNoWord,
                format!("voice profile {id} phrases yes and no must not share a word"),
            ));
        }
    }

    fn check_corrections(&self, id: &str, violations: &mut Vec<(VoiceProfileViolation, String)>) {
        for correction in &self.phrases.corrections {
            if regex::RegexBuilder::new(&correction.pattern)
                .case_insensitive(true)
                .build()
                .is_err()
            {
                violations.push((
                    VoiceProfileViolation::InvalidCorrectionPattern,
                    format!(
                        "voice profile {id} phrases correction pattern {:?} must be a valid regex",
                        correction.pattern
                    ),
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
            "phrases": {
                "say": {
                    "approval": "The agent asks: {question}. Say yes or no.",
                    "approval_again": "Still waiting: {question}. Yes or no?",
                    "approved": "Approved.",
                    "denied": "Denied.",
                    "no_answer": "No answer, so I will not do it."
                },
                "yes": ["yes", "yeah"],
                "no": ["no", "nope"],
                "fillers": ["um", "uh"],
                "corrections": [{"pattern": "defra db", "replacement": "DefraDB"}]
            },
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
                },
                turn: VoiceTurn {
                    pause_millis: u32::try_from(input.pause_millis).expect("pause_millis fits u32"),
                    quick_pause_millis: u32::try_from(input.quick_pause_millis)
                        .expect("quick_pause_millis fits u32"),
                    echo_guard_millis: u32::try_from(input.echo_guard_millis)
                        .expect("echo_guard_millis fits u32"),
                },
                phrases: VoicePhrases {
                    say: VoiceSay {
                        approval: input.say_approval.clone(),
                        approval_again: input.say_approval_again.clone(),
                        approved: input.say_approved.clone(),
                        denied: input.say_denied.clone(),
                        no_answer: input.say_no_answer.clone(),
                    },
                    yes: input.yes.clone(),
                    no: input.no.clone(),
                    fillers: Vec::new(),
                    corrections: input
                        .correction_patterns
                        .iter()
                        .map(|pattern| VoiceCorrection {
                            pattern: pattern.clone(),
                            replacement: "x".to_owned(),
                        })
                        .collect(),
                },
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
            "speech": {"url": "https://h/v1/audio/speech", "model": "m", "sample_rate": 8000},
            "turn": null,
            "phrases": {
                "say": {
                    "approval": "{question}?", "approval_again": "{question}?",
                    "approved": "ok", "denied": "no", "no_answer": "hmm"
                },
                "yes": ["yes"], "no": ["no"],
                "fillers": null,
                "corrections": null
            }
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
        assert!(document.phrases.fillers.is_empty());
        assert!(document.phrases.corrections.is_empty());
    }

    #[test]
    fn shared_yes_and_no_word_is_rejected_with_clear_message() {
        let mut value = valid();
        value["phrases"]["yes"] = json!(["yes"]);
        value["phrases"]["no"] = json!(["yes"]);
        let error = format!("{:#}", profile(value).validate().unwrap_err());
        assert!(
            error.contains("phrases yes and no must not share a word"),
            "{error}"
        );
    }
}
