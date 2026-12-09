use anyhow::Result;
use serde::{Deserialize, Serialize};

/// How a client holds a hands-free voice conversation: the speech services it
/// calls, when a turn ends, and what it says and understands around approvals.
/// Lean: `ConfigDocuments.Collection.voiceProfile`.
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

/// When a turn ends. `quick_pause_millis` ends a short turn, `pause_millis` a
/// long one, and `echo_guard_millis` ignores the speaker's own tail.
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
            pause_millis: 700,
            quick_pause_millis: 250,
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
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null"
    )]
    pub read: VoiceRead,
    pub yes: Vec<String>,
    pub no: Vec<String>,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null"
    )]
    pub fillers: Vec<String>,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null"
    )]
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
    /// Asked when a reply's chunk was long and more of it is ready.
    pub more: String,
}

/// What the client says for text that reads badly aloud; each is a phrase the
/// sentence is rewritten into, so a `#123` is read as "pull request 123".
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct VoiceRead {
    pub pull_request: String,
    pub link: String,
    pub commit: String,
    pub version: String,
}

impl Default for VoiceRead {
    fn default() -> Self {
        Self {
            pull_request: "pull request".into(),
            link: "a link".into(),
            commit: "commit".into(),
            version: "version".into(),
        }
    }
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
    pub fn validation_violations(&self) -> Vec<String> {
        let id = self.voice_profile_id.trim();
        let mut violations = Vec::new();
        for (name, value) in [
            ("voice_profile_id", self.voice_profile_id.as_str()),
            ("node_did", self.node_did.as_str()),
        ] {
            if value.trim().is_empty() {
                violations.push(format!("voice profile {id} {name} must not be empty"));
            }
        }
        if self
            .agent_did
            .as_deref()
            .is_some_and(|agent_did| agent_did.trim().is_empty())
        {
            violations.push(format!("voice profile {id} agent_did must not be empty"));
        }
        if self.language.trim().is_empty() {
            violations.push(format!("voice profile {id} language must not be empty"));
        }
        if self.transcription.model.trim().is_empty() {
            violations.push(format!(
                "voice profile {id} transcription model must not be empty"
            ));
        }
        if self.speech.model.trim().is_empty() {
            violations.push(format!(
                "voice profile {id} speech model must not be empty"
            ));
        }
        for (name, url) in [
            ("transcription", self.transcription.url.as_str()),
            ("speech", self.speech.url.as_str()),
        ] {
            let parsed = match url::Url::parse(url) {
                Ok(parsed) => parsed,
                Err(_) => {
                    violations.push(format!(
                        "voice profile {id} {name} url must be an absolute http or https URL"
                    ));
                    continue;
                }
            };
            if !matches!(parsed.scheme(), "http" | "https") {
                violations.push(format!(
                    "voice profile {id} {name} url must be an absolute http or https URL"
                ));
            }
        }
        let sample_rate = self.speech.sample_rate;
        if !(Self::MIN_SAMPLE_RATE..=Self::MAX_SAMPLE_RATE).contains(&sample_rate) {
            violations.push(format!(
                "voice profile {id} speech sample_rate {sample_rate} must be within {}..={}",
                Self::MIN_SAMPLE_RATE,
                Self::MAX_SAMPLE_RATE
            ));
        }
        let pause = self.turn.pause_millis;
        if !(Self::MIN_PAUSE_MILLIS..=Self::MAX_PAUSE_MILLIS).contains(&pause) {
            violations.push(format!(
                "voice profile {id} turn pause_millis {pause} must be within {}..={}",
                Self::MIN_PAUSE_MILLIS,
                Self::MAX_PAUSE_MILLIS
            ));
        }
        let quick = self.turn.quick_pause_millis;
        if quick < Self::MIN_QUICK_PAUSE_MILLIS || quick > pause {
            violations.push(format!(
                "voice profile {id} turn quick_pause_millis {quick} must be within {}..={pause}",
                Self::MIN_QUICK_PAUSE_MILLIS
            ));
        }
        let echo_guard = self.turn.echo_guard_millis;
        if echo_guard > Self::MAX_ECHO_GUARD_MILLIS {
            violations.push(format!(
                "voice profile {id} turn echo_guard_millis {echo_guard} must be within 0..={}",
                Self::MAX_ECHO_GUARD_MILLIS
            ));
        }
        let say = &self.phrases.say;
        if !say.approval.contains(Self::APPROVAL_QUESTION) {
            violations.push(format!(
                "voice profile {id} phrases say approval must contain {}",
                Self::APPROVAL_QUESTION
            ));
        }
        for (name, value) in [
            ("approval", say.approval.as_str()),
            ("approval_again", say.approval_again.as_str()),
            ("approved", say.approved.as_str()),
            ("denied", say.denied.as_str()),
            ("no_answer", say.no_answer.as_str()),
            ("more", say.more.as_str()),
        ] {
            if value.trim().is_empty() {
                violations.push(format!(
                    "voice profile {id} phrases say {name} must not be empty"
                ));
            }
        }
        let read = &self.phrases.read;
        for (name, value) in [
            ("pull_request", read.pull_request.as_str()),
            ("link", read.link.as_str()),
            ("commit", read.commit.as_str()),
            ("version", read.version.as_str()),
        ] {
            if value.trim().is_empty() {
                violations.push(format!("voice profile {id} phrases read {name} must not be empty"));
            }
        }
        for (name, words) in [
            ("yes", &self.phrases.yes),
            ("no", &self.phrases.no),
        ] {
            if words.is_empty() {
                violations.push(format!(
                    "voice profile {id} phrases {name} must name at least one word"
                ));
            }
            if words.iter().any(|word| word.trim().is_empty()) {
                violations.push(format!(
                    "voice profile {id} phrases {name} must not carry an empty word"
                ));
            }
        }
        for correction in &self.phrases.corrections {
            if regex::RegexBuilder::new(&correction.pattern)
                .case_insensitive(true)
                .build()
                .is_err()
            {
                violations.push(format!(
                    "voice profile {id} phrases correction pattern {:?} must be a valid regex",
                    correction.pattern
                ));
            }
        }
        violations
    }

    /// Lean: `clientSignedCreateCollection "VoiceProfile"`.
    pub fn validate(&self) -> Result<()> {
        let violations = self.validation_violations();
        if violations.is_empty() {
            Ok(())
        } else {
            anyhow::bail!(violations.join("; "))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
                    "no_answer": "No answer, so I will not do it.",
                    "more": "Want the rest?"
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
    fn a_valid_profile_passes_and_turn_defaults_end_a_turn_slowly() {
        let document = profile(valid());
        document.validate().unwrap();
        let minimal = json!({
            "voice_profile_id": "desk", "node_did": "did:key:n", "language": "en",
            "transcription": {"url": "http://h/v1/audio/transcriptions", "model": "m"},
            "speech": {"url": "https://h/v1/audio/speech", "model": "m", "sample_rate": 8000},
            "phrases": {
                "say": {
                    "approval": "{question}?", "approval_again": "{question}?",
                    "approved": "ok", "denied": "no", "no_answer": "hmm",
                    "more": "Want the rest?"
                },
                "yes": ["yes"], "no": ["no"]
            }
        });
        let document = profile(minimal);
        document.validate().unwrap();
        assert_eq!(
            document.turn,
            VoiceTurn {
                pause_millis: 700,
                quick_pause_millis: 250,
                echo_guard_millis: 250
            }
        );
    }

    #[test]
    fn every_rule_is_reported_without_stopping_at_the_first() {
        for (path, replacement, expected) in [
            (vec!["voice_profile_id"], json!(" "), "voice_profile_id must not be empty"),
            (vec!["node_did"], json!(""), "node_did must not be empty"),
            (vec!["agent_did"], json!(""), "agent_did must not be empty"),
            (vec!["language"], json!(" "), "language must not be empty"),
            (
                vec!["transcription", "model"],
                json!(""),
                "transcription model must not be empty",
            ),
            (
                vec!["speech", "model"],
                json!(" "),
                "speech model must not be empty",
            ),
            (
                vec!["transcription", "url"],
                json!("ftp://h/v1/audio/transcriptions"),
                "transcription url must be an absolute http or https URL",
            ),
            (
                vec!["speech", "url"],
                json!("not a url"),
                "speech url must be an absolute http or https URL",
            ),
            (
                vec!["speech", "sample_rate"],
                json!(7999),
                "speech sample_rate 7999",
            ),
            (
                vec!["speech", "sample_rate"],
                json!(48001),
                "speech sample_rate 48001",
            ),
            (
                vec!["turn", "pause_millis"],
                json!(199),
                "turn pause_millis 199",
            ),
            (
                vec!["turn", "pause_millis"],
                json!(5001),
                "turn pause_millis 5001",
            ),
            (
                vec!["turn", "quick_pause_millis"],
                json!(99),
                "turn quick_pause_millis 99",
            ),
            (
                vec!["turn", "quick_pause_millis"],
                json!(701),
                "turn quick_pause_millis 701 must be within 100..=700",
            ),
            (
                vec!["turn", "echo_guard_millis"],
                json!(2001),
                "turn echo_guard_millis 2001",
            ),
            (
                vec!["phrases", "say", "approval"],
                json!("The agent asks a question."),
                "approval must contain {question}",
            ),
            (
                vec!["phrases", "say", "approved"],
                json!(" "),
                "phrases say approved must not be empty",
            ),
            (
                vec!["phrases", "say", "more"],
                json!(" "),
                "phrases say more must not be empty",
            ),
            (
                vec!["phrases", "read"],
                json!({"pull_request": "pull request", "link": "", "commit": "commit", "version": "version"}),
                "phrases read link must not be empty",
            ),
            (vec!["phrases", "yes"], json!([]), "phrases yes must name at least one word"),
            (
                vec!["phrases", "no"],
                json!(["no", ""]),
                "phrases no must not carry an empty word",
            ),
            (
                vec!["phrases", "corrections"],
                json!([{"pattern": "(", "replacement": "x"}]),
                "correction pattern",
            ),
        ] {
            let mut value = valid();
            let mut target = &mut value;
            for key in &path {
                target = &mut target[*key];
            }
            *target = replacement;
            let error = format!("{:#}", profile(value).validate().unwrap_err());
            assert!(error.contains(expected), "{path:?}: {error}");
        }
    }

    #[test]
    fn a_profile_reports_every_violation_at_once() {
        let mut value = valid();
        value["language"] = json!("");
        value["speech"]["sample_rate"] = json!(123);
        value["turn"]["echo_guard_millis"] = json!(9000);
        let violations = profile(value).validation_violations();
        assert_eq!(violations.len(), 3, "{violations:?}");
    }
}
