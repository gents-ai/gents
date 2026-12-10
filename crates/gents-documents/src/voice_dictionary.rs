use anyhow::Result;
use serde::{Deserialize, Serialize};

/// The words a hands-free voice conversation speaks and understands, with the
/// numbers that tune it. Every field is optional: a dictionary carries only
/// what it changes, and a profile layers dictionaries in order.
///
/// Layering (`VoiceScript::resolve`):
/// - `say` strings override per key;
/// - a phrase list (`yes`, `no`, `fillers`, `rest`) is replaced whole by the
///   last dictionary that sets it, never merged;
/// - `corrections` and `rewrites` append in order, and later rewrites run
///   after earlier ones.
///
/// After layering, an overlap between `yes` and `no`, `yes` and `rest`, or
/// `no` and `rest` is refused, because the grammar reads any `no` word as a no
/// and a `rest` word must never answer a tool approval. Patterns are compiled
/// and capped when the script is built, not mid-turn.
///
/// Lean: `ConfigDocuments.Collection.voiceDictionary`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct VoiceDictionary {
    pub dictionary_id: String,
    pub node_did: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub description: Option<String>,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null"
    )]
    pub say: VoiceSayings,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "typescript", ts(as = "Option<Vec<String>>", optional = nullable))]
    #[schemars(transform = crate::accepts_null)]
    pub yes: Vec<String>,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "typescript", ts(as = "Option<Vec<String>>", optional = nullable))]
    #[schemars(transform = crate::accepts_null)]
    pub no: Vec<String>,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "typescript", ts(as = "Option<Vec<String>>", optional = nullable))]
    #[schemars(transform = crate::accepts_null)]
    pub fillers: Vec<String>,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "typescript", ts(as = "Option<Vec<String>>", optional = nullable))]
    #[schemars(transform = crate::accepts_null)]
    /// The words that ask to hear the rest of a long reply. They are separate
    /// from `yes`: a yes answers a tool approval, and a rest word must not.
    pub rest: Vec<String>,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "typescript", ts(as = "Option<Vec<VoiceCorrection>>", optional = nullable))]
    #[schemars(transform = crate::accepts_null)]
    pub corrections: Vec<VoiceCorrection>,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "typescript", ts(as = "Option<Vec<VoiceRewrite>>", optional = nullable))]
    #[schemars(transform = crate::accepts_null)]
    pub rewrites: Vec<VoiceRewrite>,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null"
    )]
    pub numbers: VoiceNumbers,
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

/// Every sentence the conversation speaks. A dictionary sets only the ones it
/// changes; a layered script must set all of them.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct VoiceSayings {
    /// Asked when the agent waits on a tool call; `{question}` is the
    /// approval's own question.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub approval: Option<String>,
    /// Asked again when the answer was neither yes nor no.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub approval_again: Option<String>,
    /// Said once a tool call is allowed.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub approved: Option<String>,
    /// Said once a tool call is denied.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub denied: Option<String>,
    /// Said when an approval went away unanswered.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub no_answer: Option<String>,
    /// Asked when a reply chunk reached its bound and more of it is kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub more: Option<String>,
    /// The note a turn opens with once the user cut the agent off, with
    /// `{heard}` where the last words they heard go.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub note_cut_off: Option<String>,
    /// The note for a turn cut off before any of the reply was heard.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub note_cut_off_early: Option<String>,
}

/// A case-insensitive pattern rewritten in transcribed speech, such as a
/// misheard name.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct VoiceCorrection {
    /// The transcript text to find, as a case-insensitive regex.
    pub pattern: String,
    /// What the transcript reads after the correction.
    pub replacement: String,
}

/// One ordered rewrite applied to a sentence before it is spoken: `pattern` is
/// a regex, `replacement` its `$`-templated text, and `unless` patterns skip
/// the rewrite for a match that also matches one of them.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct VoiceRewrite {
    /// What the sentence is matched on, as a regex.
    pub pattern: String,
    /// What the match reads, with `$1`-style groups from the pattern.
    pub replacement: String,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "typescript", ts(as = "Option<Vec<String>>", optional = nullable))]
    #[schemars(transform = crate::accepts_null)]
    /// Patterns that skip this rewrite for a match they also match.
    pub unless: Vec<String>,
}

/// The numbers that tune the conversation, in `voice_listening`.
pub use super::voice_listening::VoiceListening as VoiceNumbers;

/// The required `say` keys, in the order a report names them.
pub const SAY_KEYS: [&str; 8] = [
    "approval",
    "approval_again",
    "approved",
    "denied",
    "no_answer",
    "more",
    "note_cut_off",
    "note_cut_off_early",
];

impl VoiceSayings {
    /// The key's value, when this dictionary sets it.
    pub fn get(&self, key: &str) -> Option<&str> {
        let value = match key {
            "approval" => &self.approval,
            "approval_again" => &self.approval_again,
            "approved" => &self.approved,
            "denied" => &self.denied,
            "no_answer" => &self.no_answer,
            "more" => &self.more,
            "note_cut_off" => &self.note_cut_off,
            "note_cut_off_early" => &self.note_cut_off_early,
            _ => return None,
        };
        value.as_deref()
    }

    fn set(&mut self, key: &str, value: String) {
        let slot = match key {
            "approval" => &mut self.approval,
            "approval_again" => &mut self.approval_again,
            "approved" => &mut self.approved,
            "denied" => &mut self.denied,
            "no_answer" => &mut self.no_answer,
            "more" => &mut self.more,
            "note_cut_off" => &mut self.note_cut_off,
            "note_cut_off_early" => &mut self.note_cut_off_early,
            _ => return,
        };
        *slot = Some(value);
    }
}

impl VoiceDictionary {
    pub const MAX_PHRASES: usize = 256;
    pub const MAX_PHRASE_BYTES: usize = 64;
    pub const MAX_REWRITES: usize = 64;
    pub const MAX_CORRECTIONS: usize = 512;
    pub const MAX_PATTERN_BYTES: usize = 512;
    pub const APPROVAL_QUESTION: &'static str = "{question}";
    pub const HEARD_QUOTE: &'static str = "{heard}";

    /// Every rule one dictionary satisfies on its own, reported together so a
    /// pack author fixes them in one pass.
    pub fn validation_violations(&self) -> Vec<String> {
        let id = self.dictionary_id.trim();
        let mut violations = Vec::new();
        for (name, value) in [
            ("dictionary_id", self.dictionary_id.as_str()),
            ("node_did", self.node_did.as_str()),
        ] {
            if value.trim().is_empty() {
                violations.push(format!("voice dictionary {id} {name} must not be empty"));
            }
        }
        for key in SAY_KEYS {
            let Some(value) = self.say.get(key) else {
                continue;
            };
            if value.trim().is_empty() {
                violations.push(format!("voice dictionary {id} say {key} must not be empty"));
            }
        }
        if let Some(approval) = self.say.approval.as_deref() {
            if !approval.contains(Self::APPROVAL_QUESTION) {
                violations.push(format!(
                    "voice dictionary {id} say approval must contain {}",
                    Self::APPROVAL_QUESTION
                ));
            }
        }
        if let Some(note) = self.say.note_cut_off.as_deref() {
            if !note.starts_with(gents_protocol::voice_note::MARKER) {
                violations.push(format!(
                    "voice dictionary {id} say note_cut_off must start with {}",
                    gents_protocol::voice_note::MARKER
                ));
            }
            if !note.contains(Self::HEARD_QUOTE) {
                violations.push(format!(
                    "voice dictionary {id} say note_cut_off must contain {}",
                    Self::HEARD_QUOTE
                ));
            }
        }
        if let Some(note) = self.say.note_cut_off_early.as_deref() {
            if !note.starts_with(gents_protocol::voice_note::MARKER) {
                violations.push(format!(
                    "voice dictionary {id} say note_cut_off_early must start with {}",
                    gents_protocol::voice_note::MARKER
                ));
            }
        }
        for (name, list) in [
            ("yes", &self.yes),
            ("no", &self.no),
            ("fillers", &self.fillers),
            ("rest", &self.rest),
        ] {
            if list.len() > Self::MAX_PHRASES {
                violations.push(format!(
                    "voice dictionary {id} {name} has {} phrases, at most {}",
                    list.len(),
                    Self::MAX_PHRASES
                ));
            }
            for word in list {
                let word = word.trim();
                if word.is_empty() {
                    violations.push(format!(
                        "voice dictionary {id} {name} must not carry an empty phrase"
                    ));
                } else if word.len() > Self::MAX_PHRASE_BYTES {
                    violations.push(format!(
                        "voice dictionary {id} {name} carries a phrase longer than {} bytes",
                        Self::MAX_PHRASE_BYTES
                    ));
                }
            }
        }
        if self.rewrites.len() > Self::MAX_REWRITES {
            violations.push(format!(
                "voice dictionary {id} has {} rewrites, at most {}",
                self.rewrites.len(),
                Self::MAX_REWRITES
            ));
        }
        if self.corrections.len() > Self::MAX_CORRECTIONS {
            violations.push(format!(
                "voice dictionary {id} has {} corrections, at most {}",
                self.corrections.len(),
                Self::MAX_CORRECTIONS
            ));
        }
        for rewrite in &self.rewrites {
            violations.extend(pattern_violation(id, "rewrite", &rewrite.pattern, false));
            for unless in &rewrite.unless {
                violations.extend(pattern_violation(id, "rewrite unless", unless, false));
            }
        }
        for correction in &self.corrections {
            violations.extend(pattern_violation(
                id,
                "correction",
                &correction.pattern,
                true,
            ));
        }
        violations
    }

    /// Lean: `clientSignedCreateCollection "VoiceDictionary"`.
    pub fn validate(&self) -> Result<()> {
        let violations = self.validation_violations();
        if violations.is_empty() {
            Ok(())
        } else {
            anyhow::bail!(violations.join("; "))
        }
    }
}

fn pattern_violation(id: &str, kind: &str, pattern: &str, case_insensitive: bool) -> Vec<String> {
    let mut violations = Vec::new();
    if pattern.trim().is_empty() {
        violations.push(format!(
            "voice dictionary {id} {kind} pattern must not be empty"
        ));
        return violations;
    }
    if pattern.len() > VoiceDictionary::MAX_PATTERN_BYTES {
        violations.push(format!(
            "voice dictionary {id} {kind} pattern is longer than {} bytes",
            VoiceDictionary::MAX_PATTERN_BYTES
        ));
        return violations;
    }
    if let Err(error) = compile(pattern, case_insensitive) {
        violations.push(format!(
            "voice dictionary {id} {kind} pattern {pattern:?} must be a valid regex: {error}"
        ));
    }
    violations
}

pub(crate) fn compile(pattern: &str, case_insensitive: bool) -> Result<regex::Regex, regex::Error> {
    let mut builder = regex::RegexBuilder::new(pattern);
    builder.case_insensitive(case_insensitive);
    builder.build()
}

/// The grammar's word split: ASCII letters lowered, `’` read as `'`, and
/// anything but letters, digits, `'` and non-ASCII characters splitting words.
/// Lean `Voice.words`.
pub fn words(text: &str) -> Vec<String> {
    let kept: String = text
        .chars()
        .map(|c| {
            let c = if c == '’' {
                '\''
            } else {
                c.to_ascii_lowercase()
            };
            if c.is_ascii_alphanumeric() || c == '\'' || !c.is_ascii() {
                c
            } else {
                ' '
            }
        })
        .collect();
    kept.split(' ')
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

/// A phrase as the grammar compares it: its words joined by single spaces.
pub fn phrase_key(phrase: &str) -> String {
    words(phrase).join(" ")
}

/// Whether `phrase`'s words appear whole somewhere in `words`.
pub fn mentions(words: &[String], phrase: &[String]) -> bool {
    !phrase.is_empty() && words.windows(phrase.len()).any(|window| window == phrase)
}

/// Whether any phrase of `right` reads inside a phrase of `left`, or the same
/// as one: `"no"` inside `"no problem"`, and `"no"` itself. Two phrases that
/// only share a filler (`"not"` and `"why not"`) do not read alike, since a no
/// is read wherever it appears and a yes only by covering the whole answer.
///
/// A no phrase inside a yes phrase answers no, and a yes inside a rest phrase
/// says the rest where a rest must never answer an approval. Lean
/// `Voice.shares`.
pub fn shares(left: &[String], right: &[String]) -> bool {
    left.iter().any(|phrase| {
        let key = words(phrase);
        if key.is_empty() {
            return false;
        }
        right.iter().any(|other| mentions(&key, &words(other)))
    })
}

/// Whether a layered script's phrase lists cannot be used: any yes word that
/// reads inside a no or a rest word, any no word inside a yes word, answers
/// the wrong question. Lean `Voice.overlaps`.
pub fn overlaps(yes: &[String], no: &[String], rest: &[String]) -> bool {
    shares(yes, no)
        || shares(no, yes)
        || shares(yes, rest)
        || shares(rest, yes)
        || shares(no, rest)
        || shares(rest, no)
}

/// Every `say` sentence, resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceSay {
    pub approval: String,
    pub approval_again: String,
    pub approved: String,
    pub denied: String,
    pub no_answer: String,
    pub more: String,
    pub note_cut_off: String,
    pub note_cut_off_early: String,
}

impl VoiceSay {
    /// The approval question read aloud: the dictionary's `approval` with the
    /// tool's own question in `{question}`.
    pub fn ask(&self, question: &str) -> String {
        self.approval
            .replace(VoiceDictionary::APPROVAL_QUESTION, question)
    }

    /// The note a turn opens with after the user cut the reply off, quoting
    /// the last words they heard.
    pub fn cut_off(&self, heard: &[String]) -> String {
        let words: Vec<&str> = heard
            .iter()
            .flat_map(|said| said.split_whitespace())
            .collect();
        if words.is_empty() {
            return self.note_cut_off_early.clone();
        }
        let start = words.len().saturating_sub(8);
        let lead = if start > 0 { "…" } else { "" };
        let quoted = words[start..].join(" ").replace('"', "'");
        self.note_cut_off
            .replace(VoiceDictionary::HEARD_QUOTE, &format!("{lead}{quoted}"))
    }
}

/// The resolved script: every string, list and number one conversation uses,
/// built by `VoiceScript::resolve` from the profile's dictionaries in order.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceScript {
    pub say: VoiceSay,
    pub yes: Vec<String>,
    pub no: Vec<String>,
    pub fillers: Vec<String>,
    pub rest: Vec<String>,
    pub corrections: Vec<VoiceCorrection>,
    pub rewrites: Vec<VoiceRewrite>,
    pub numbers: VoiceNumbers,
}

/// One rewrite with its patterns compiled.
#[derive(Debug, Clone)]
pub struct CompiledRewrite {
    pub pattern: regex::Regex,
    pub replacement: String,
    pub unless: Vec<regex::Regex>,
}

/// A script with every pattern compiled, which is what a conversation runs.
#[derive(Debug, Clone)]
pub struct CompiledScript {
    pub script: VoiceScript,
    pub rewrites: Vec<CompiledRewrite>,
    pub corrections: Vec<(regex::Regex, String)>,
}

impl CompiledScript {
    pub fn say(&self) -> &VoiceSay {
        &self.script.say
    }

    /// The numbers a conversation runs with; `resolve` filled every one.
    pub fn numbers(&self) -> &VoiceNumbers {
        &self.script.numbers
    }
}

impl VoiceScript {
    /// Layers `dictionaries` in order, fills the numeric defaults, and refuses
    /// what a conversation cannot use. Every missing string and list is named
    /// together, so one run lists everything a pack still owes.
    pub fn resolve(dictionaries: &[VoiceDictionary]) -> Result<VoiceScript> {
        let mut say = VoiceSayings::default();
        let mut lists: [Option<Vec<String>>; 4] = [None, None, None, None];
        let mut corrections = Vec::new();
        let mut rewrites = Vec::new();
        let mut numbers = VoiceNumbers::default();
        for dictionary in dictionaries {
            for key in SAY_KEYS {
                if let Some(value) = dictionary.say.get(key) {
                    say.set(key, value.to_owned());
                }
            }
            for (index, list) in [
                &dictionary.yes,
                &dictionary.no,
                &dictionary.fillers,
                &dictionary.rest,
            ]
            .into_iter()
            .enumerate()
            {
                if list.iter().any(|word| !word.trim().is_empty()) {
                    lists[index] = Some(
                        list.iter()
                            .map(|word| word.trim().to_owned())
                            .filter(|word| !word.is_empty())
                            .collect(),
                    );
                }
            }
            corrections.extend(dictionary.corrections.iter().cloned());
            rewrites.extend(dictionary.rewrites.iter().cloned());
            numbers = numbers.overlay(&dictionary.numbers);
        }
        let mut violations = Vec::new();
        for key in SAY_KEYS {
            if say
                .get(key)
                .map(|value| value.trim().is_empty())
                .unwrap_or(true)
            {
                violations.push(format!("voice script is missing say {key}"));
            }
        }
        // `fillers` may stay empty: a language need not have any.
        for (name, list) in [("yes", &lists[0]), ("no", &lists[1]), ("rest", &lists[3])] {
            if list.is_none() {
                violations.push(format!("voice script is missing the {name} phrases"));
            }
        }
        if !violations.is_empty() {
            anyhow::bail!(violations.join("; "));
        }
        let take = |key: &str| say.get(key).unwrap_or_default().to_owned();
        let script = VoiceScript {
            say: VoiceSay {
                approval: take("approval"),
                approval_again: take("approval_again"),
                approved: take("approved"),
                denied: take("denied"),
                no_answer: take("no_answer"),
                more: take("more"),
                note_cut_off: take("note_cut_off"),
                note_cut_off_early: take("note_cut_off_early"),
            },
            yes: lists[0].take().unwrap_or_default(),
            no: lists[1].take().unwrap_or_default(),
            fillers: lists[2].take().unwrap_or_default(),
            rest: lists[3].take().unwrap_or_default(),
            corrections,
            rewrites,
            numbers: numbers.concrete(),
        };
        let violations = script.validation_violations();
        if !violations.is_empty() {
            anyhow::bail!(violations.join("; "));
        }
        Ok(script)
    }

    /// Rules a resolved script must still satisfy: the lists may not overlap,
    /// because any `no` word reads as a no and a `rest` word must not answer a
    /// tool approval.
    pub fn validation_violations(&self) -> Vec<String> {
        let mut violations = Vec::new();
        let lists = [("yes", &self.yes), ("no", &self.no), ("rest", &self.rest)];
        // Every pair is judged both ways: a no inside a yes, and a yes inside
        // a no, each answers the wrong question. The rest offer is read by the
        // yes and no grammar, so a no must never cover it either.
        for (index, (left, left_words)) in lists.iter().enumerate() {
            for (right, right_words) in &lists[index + 1..] {
                if !overlaps(left_words, right_words, &[]) {
                    continue;
                }
                let mut read: Vec<(bool, String)> = Vec::new();
                for (direction, from, into) in [
                    (true, left_words, right_words),
                    (false, right_words, left_words),
                ] {
                    for phrase in into.iter() {
                        let key = phrase_key(phrase);
                        if !key.is_empty() && shares(from, std::slice::from_ref(phrase)) {
                            read.push((direction, key));
                        }
                    }
                }
                read.sort();
                read.dedup();
                for (left_reads, key) in read {
                    let (first, second) = if left_reads {
                        (left, right)
                    } else {
                        (right, left)
                    };
                    violations.push(format!(
                        "voice script phrases {first} and {second} both read {key:?}"
                    ));
                }
            }
        }
        for rewrite in &self.rewrites {
            if let Err(error) = compile(&rewrite.pattern, false) {
                violations.push(format!(
                    "voice script rewrite {:?} must be a valid regex: {error}",
                    rewrite.pattern
                ));
            }
            for unless in &rewrite.unless {
                if let Err(error) = compile(unless, false) {
                    violations.push(format!(
                        "voice script rewrite unless {unless:?} must be a valid regex: {error}"
                    ));
                }
            }
        }
        for correction in &self.corrections {
            if let Err(error) = compile(&correction.pattern, true) {
                violations.push(format!(
                    "voice script correction {:?} must be a valid regex: {error}",
                    correction.pattern
                ));
            }
        }
        // A dictionary's own numbers are judged with the defaults it inherits,
        // so an install refuses a typo instead of a start failing later.
        violations.extend(
            VoiceNumbers::default()
                .overlay(&self.numbers)
                .violations()
                .into_iter()
                .map(|violation| format!("voice script {violation}")),
        );
        violations
    }

    /// Compiles every pattern once, so a bad one fails here and not mid-turn.
    pub fn compile(&self) -> Result<CompiledScript> {
        let violations = self.validation_violations();
        if !violations.is_empty() {
            anyhow::bail!(violations.join("; "));
        }
        let rewrites = self
            .rewrites
            .iter()
            .map(|rewrite| {
                let unless = rewrite
                    .unless
                    .iter()
                    .map(|pattern| compile(pattern, false))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(CompiledRewrite {
                    pattern: compile(&rewrite.pattern, false)?,
                    replacement: rewrite.replacement.clone(),
                    unless,
                })
            })
            .collect::<Result<Vec<_>, regex::Error>>()?;
        let corrections = self
            .corrections
            .iter()
            .map(|correction| {
                Ok((
                    compile(&correction.pattern, true)?,
                    correction.replacement.clone(),
                ))
            })
            .collect::<Result<Vec<_>, regex::Error>>()?;
        Ok(CompiledScript {
            script: self.clone(),
            rewrites,
            corrections,
        })
    }
}

#[cfg(test)]
mod tests {
    use gents_lean_vocab::families;
    use serde_json::json;

    use super::*;

    fn dictionary(value: serde_json::Value) -> VoiceDictionary {
        serde_json::from_value(value).expect("a valid dictionary")
    }

    fn base() -> serde_json::Value {
        json!({
            "dictionary_id": "base",
            "node_did": "did:key:n",
            "say": {
                "approval": "{question} Say yes or no.",
                "approval_again": "Yes or no?",
                "approved": "Okay.",
                "denied": "Okay, I won't.",
                "no_answer": "No answer.",
                "more": "Want the rest?",
                "note_cut_off": "[voice-note] cut off at {heard}",
                "note_cut_off_early": "[voice-note] cut off early"
            },
            "yes": ["yes", "go ahead"],
            "no": ["no", "stop"],
            "fillers": ["okay"],
            "rest": ["the rest"],
            "rewrites": [{"pattern": "foo", "replacement": "bar"}],
            "corrections": [{"pattern": "clode", "replacement": "Claude"}],
            "numbers": {"chunk_chars": 200}
        })
    }

    #[test]
    fn a_later_dictionary_wins_per_key_replaces_a_list_and_appends() {
        let first = dictionary(base());
        let second = dictionary(json!({
            "dictionary_id": "overlay",
            "node_did": "did:key:n",
            "say": {"approved": "Right."},
            "yes": ["yep"],
            "rewrites": [{"pattern": "baz", "replacement": "qux"}],
            "corrections": [{"pattern": "herder", "replacement": "herdr"}],
            "numbers": {"min_sentence_chars": 12}
        }));
        let script = VoiceScript::resolve(&[first, second]).unwrap();
        assert_eq!(script.say.approved, "Right.", "a later string wins its key");
        assert_eq!(
            script.say.denied, "Okay, I won't.",
            "an untouched key stays"
        );
        assert_eq!(script.yes, ["yep"], "a set list is replaced whole");
        assert_eq!(script.no, ["no", "stop"], "an unset list stays whole");
        assert_eq!(script.rewrites.len(), 2, "rewrites append");
        assert_eq!(script.corrections.len(), 2, "corrections append");
        assert_eq!(script.numbers.chunk_chars(), 200, "an earlier number stays");
        assert_eq!(
            script.numbers.min_sentence_chars(),
            12,
            "a later number wins"
        );
    }

    #[test]
    fn a_missing_string_or_list_is_named_after_layering() {
        let sparse = dictionary(json!({
            "dictionary_id": "sparse",
            "node_did": "did:key:n",
            "say": {"approved": "Okay."},
            "yes": ["yes"]
        }));
        let error = VoiceScript::resolve(&[sparse]).unwrap_err();
        let message = format!("{error:#}");
        for missing in [
            "say approval",
            "say approval_again",
            "say denied",
            "say no_answer",
            "say more",
            "say note_cut_off",
            "say note_cut_off_early",
            "the no phrases",
            "the rest phrases",
        ] {
            assert!(
                message.contains(missing),
                "{missing} missing from {message}"
            );
        }
        assert!(!message.contains("missing say approved"), "{message}");
        assert!(!message.contains("missing the yes phrases"), "{message}");
    }

    #[test]
    fn a_phrase_inside_another_in_the_wrong_list_is_refused() {
        let mut value = base();
        value["yes"] = json!(["go ahead"]);
        value["rest"] = json!(["go ahead", "go"]);
        let error = VoiceScript::resolve(&[dictionary(value)]).unwrap_err();
        assert!(
            format!("{error:#}").contains("phrases yes and rest"),
            "{error:#}"
        );
        let mut value = base();
        value["yes"] = json!(["no problem"]);
        value["no"] = json!(["no"]);
        let error = VoiceScript::resolve(&[dictionary(value)]).unwrap_err();
        assert!(
            format!("{error:#}").contains("phrases yes and no"),
            "{error:#}"
        );
        let mut value = base();
        value["yes"] = json!(["why not"]);
        value["no"] = json!(["not"]);
        let error = VoiceScript::resolve(&[dictionary(value)]).unwrap_err();
        assert!(
            format!("{error:#}").contains("phrases yes and no both read \"not\""),
            "{error:#}"
        );
    }

    #[test]
    fn phrases_that_only_share_a_filler_are_read_apart() {
        let mut value = base();
        value["yes"] = json!(["go on"]);
        value["no"] = json!(["no go ahead"]);
        value["rest"] = json!(["the rest"]);
        VoiceScript::resolve(&[dictionary(value)]).expect("no phrase reads inside another");
    }

    #[test]
    fn a_phrase_in_two_lists_is_refused() {
        let phrase_keys = json!({"yes": ["yes"], "no": ["yes"], "rest": ["the rest"]});
        let mut value = base();
        value["yes"] = phrase_keys["yes"].clone();
        value["no"] = phrase_keys["no"].clone();
        let error = VoiceScript::resolve(&[dictionary(value)]).unwrap_err();
        assert!(
            format!("{error:#}").contains("phrases yes and no both read \"yes\""),
            "{error:#}"
        );
    }

    #[test]
    fn the_overlap_decision_matches_the_lean_model() {
        families::voice_contracts_phrase_overlaps::replay(|input| {
            overlaps(&input.yes, &input.no, &input.rest)
        });
    }

    #[test]
    fn a_bad_pattern_fails_when_the_script_is_compiled() {
        let mut value = base();
        value["rewrites"] = json!([{"pattern": "(", "replacement": "x"}]);
        let error = dictionary(value).validate().unwrap_err();
        assert!(
            format!("{error:#}").contains("must be a valid regex"),
            "{error:#}"
        );
    }
}
