use anyhow::Result;
use serde::{Deserialize, Serialize};

/// The words a hands-free voice conversation speaks and understands, with the
/// numbers that tune it. Every field is optional: a dictionary carries only
/// what it changes, and a profile layers dictionaries in order.
///
/// Layering (`VoiceScript::resolve`):
/// - `say` strings override per key;
/// - a phrase list (`yes`, `no`, `fillers`, `rest`, `phantoms`, `trailing`,
///   `sounds`) is replaced whole by the last dictionary that sets it, never
///   merged;
/// - `corrections` and `rewrites` append in order, and later rewrites run
///   after earlier ones;
/// - `glossary` appends, and a later term replaces an earlier one with the
///   same name, so an overlay can correct a base's entry.
///
/// After layering, an overlap between any two of `yes`, `no`, `rest` and
/// `sounds` is refused, because the grammar reads any `no` word as a no, a
/// `rest` word must never answer a tool approval, and a sound is never heard
/// as an answer. Patterns are compiled
/// and capped when the script is built, not mid-turn.
///
/// Lean: `ConfigDocuments.Collection.voiceDictionary`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub yes: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub no: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub fillers: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    /// The words that ask to hear the rest of a long reply. They are separate
    /// from `yes`: a yes answers a tool approval, and a rest word must not.
    pub rest: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    /// What transcription makes of a cough, a click or silence in this language
    /// ("Thank you." from pure silence, every time). Said alone, a phantom never
    /// stops a reply or the agent's work, and a turn that voiced it for less
    /// than the listening numbers' `phantom_voiced_millis` is dropped.
    pub phantoms: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    /// The words a transcript may end on when it trails off, however it is
    /// punctuated, because transcription closes nearly every pause with a
    /// period. They are this language's, so `"a"` or `"or"` never ends a turn in
    /// another one.
    pub trailing: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    /// What transcription writes, in this language, for a sound that is no
    /// speech ("sigh" for a sniff). Unlike a phantom, nobody says one as a
    /// request, so a transcript of nothing but these, repeated or not, is
    /// never a turn. Tags such as `[sniff]` or `(coughs)` need no listing.
    pub sounds: Option<Vec<String>>,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "typescript", ts(as = "Option<Vec<VoiceCorrection>>", optional = nullable))]
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    pub corrections: Vec<VoiceCorrection>,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "typescript", ts(as = "Option<Vec<VoiceRewrite>>", optional = nullable))]
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    pub rewrites: Vec<VoiceRewrite>,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "typescript", ts(as = "Option<Vec<VoiceTerm>>", optional = nullable))]
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    /// The names the user speaks that transcription gets wrong, told to the
    /// agent when a conversation opens so it reads a mishearing as the name.
    /// Unlike a correction, nothing in the transcript is rewritten: the agent
    /// judges from context, which a pattern cannot.
    pub glossary: Vec<VoiceTerm>,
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
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    pub tags: Vec<String>,
}

/// Every sentence the conversation speaks. A dictionary sets only the ones it
/// changes; a layered script must set all of them.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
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
    /// The note the first turn of a conversation opens with: that the user's
    /// words are transcribed speech, and how to answer for the ear.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub note_voice: Option<String>,
    /// Follows `note_voice` when the script has a glossary, with `{terms}`
    /// where the terms go.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub note_glossary: Option<String>,
}

/// A name the user speaks, with what transcription may write for it, such as
/// `sagax` heard as "Saga X". It is told to the agent, never applied to the
/// transcript.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct VoiceTerm {
    /// The name as it is written.
    pub term: String,
    #[serde(
        default,
        deserialize_with = "super::serde_helpers::deserialize_default_on_null",
        skip_serializing_if = "Vec::is_empty"
    )]
    #[cfg_attr(feature = "typescript", ts(as = "Option<Vec<String>>", optional = nullable))]
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    /// What transcription writes instead. Empty when the name only needs
    /// introducing.
    pub heard_as: Vec<String>,
    /// What the name is, in a few words, so the agent can tell it from a
    /// word that sounds the same.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional = nullable))]
    pub about: Option<String>,
}

impl VoiceTerm {
    /// The term as the agent reads it: `"Saga X" / "Sega X" = sagax (a
    /// project)`. Quotes and punctuation, not words, so it reads the same in
    /// every language.
    fn render(&self) -> String {
        let mut out = String::new();
        for (index, heard) in self.heard_as.iter().enumerate() {
            if index > 0 {
                out.push_str(" / ");
            }
            out.push('"');
            out.push_str(heard.trim());
            out.push('"');
        }
        if !out.is_empty() {
            out.push_str(" = ");
        }
        out.push_str(self.term.trim());
        if let Some(about) = self
            .about
            .as_deref()
            .map(str::trim)
            .filter(|about| !about.is_empty())
        {
            out.push_str(" (");
            out.push_str(about);
            out.push(')');
        }
        out
    }

    fn rendered_len(&self) -> usize {
        let mut len: usize = 0;
        for (index, heard) in self.heard_as.iter().enumerate() {
            if index > 0 {
                len = len.saturating_add(" / ".len());
            }
            len = len.saturating_add(2).saturating_add(heard.trim().len());
        }
        if !self.heard_as.is_empty() {
            len = len.saturating_add(" = ".len());
        }
        len = len.saturating_add(self.term.trim().len());
        if let Some(about) = self
            .about
            .as_deref()
            .map(str::trim)
            .filter(|about| !about.is_empty())
        {
            len = len
                .saturating_add(" (".len())
                .saturating_add(about.len())
                .saturating_add(1);
        }
        len
    }

    /// Lean: `VoiceDictionary.termKey`.
    fn key(&self) -> String {
        self.term.trim().to_ascii_lowercase()
    }
}

/// A case-insensitive pattern rewritten in transcribed speech, such as a
/// misheard name.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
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
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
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
    #[cfg_attr(feature = "schema-gen", schemars(transform = crate::accepts_null))]
    /// Patterns that skip this rewrite for a match they also match.
    pub unless: Vec<String>,
}

/// The numbers that tune the conversation, in `voice_listening`.
pub use super::voice_listening::VoiceListening as VoiceNumbers;

/// The required `say` keys, in the order a report names them.
pub const SAY_KEYS: [&str; 10] = [
    "approval",
    "approval_again",
    "approved",
    "denied",
    "no_answer",
    "more",
    "note_cut_off",
    "note_cut_off_early",
    "note_voice",
    "note_glossary",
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
            "note_voice" => &self.note_voice,
            "note_glossary" => &self.note_glossary,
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
            "note_voice" => &mut self.note_voice,
            "note_glossary" => &mut self.note_glossary,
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
    /// A rewrite's replacement is text, not a document: a kilobyte says a
    /// sentence, and past it a pack is abusing the field.
    pub const MAX_REPLACEMENT_BYTES: usize = 1_024;
    /// A rewrite reads at most this many `unless` patterns.
    pub const MAX_UNLESS: usize = 16;
    /// A compiled pattern's working memory, in bytes. A tiny pattern like
    /// `a{1000}{1000}` expands to something a bundle of them would not fit;
    /// this is the regex crate's own default, named so a pack cannot raise it.
    pub const REGEX_SIZE_LIMIT: usize = 10 * (1 << 20);
    pub const APPROVAL_QUESTION: &'static str = "{question}";
    pub const HEARD_QUOTE: &'static str = "{heard}";
    pub const GLOSSARY_TERMS: &'static str = "{terms}";
    pub const MAX_GLOSSARY: usize = 256;
    /// What transcription may write for one term.
    pub const MAX_HEARD_AS: usize = 8;
    /// A term's `about` names it in a few words; past this it is a paragraph.
    pub const MAX_ABOUT_BYTES: usize = 160;
    /// The rendered opening note, which every voice conversation's first turn
    /// carries: the caps above alone would let a glossary reach about 200 KB.
    pub const MAX_OPENING_NOTE_BYTES: usize = 16 * 1024;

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
        violations.extend(sayings_violations(id, &self.say));
        for (name, list) in [
            ("yes", self.yes.as_deref()),
            ("no", self.no.as_deref()),
            ("fillers", self.fillers.as_deref()),
            ("rest", self.rest.as_deref()),
            ("phantoms", self.phantoms.as_deref()),
            ("trailing", self.trailing.as_deref()),
            ("sounds", self.sounds.as_deref()),
        ] {
            if let Some(list) = list {
                violations.extend(phrase_list_violations(id, name, list));
            }
        }
        // A correction rewrites what transcription heard, and the approval
        // grammar reads the result: one that matches everything, matches
        // nothing, or says yes or no would answer for the user. A layered
        // dictionary may also carry the `yes` list, so the check also runs
        // where the script's lists are known, in `VoiceScript::resolve`.
        let yes = self.yes.as_deref().unwrap_or(&[]);
        let no = self.no.as_deref().unwrap_or(&[]);
        for correction in &self.corrections {
            violations.extend(pattern_violation(
                id,
                "correction",
                &correction.pattern,
                true,
            ));
            violations.extend(correction_rewrite_violation(id, correction, yes, no));
        }
        violations.extend(rewrite_violations(id, &self.rewrites));
        violations.extend(glossary_violations(id, &self.glossary));
        // Validate per-field numeric bounds on each dictionary in isolation;
        // cross-field constraints (such as `min_sentence_chars <= chunk_chars`)
        // are checked after layering in `VoiceScript::validation_violations`.
        violations.extend(
            self.numbers
                .field_violations()
                .into_iter()
                .map(|violation| format!("voice dictionary {id} {violation}")),
        );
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

/// The `say` strings' own rules: each is one line, the approval asks its
/// question, the notes open with the protocol marker, the cut-off note quotes
/// what was heard and the glossary note places its terms. A note with a line
/// break in it would be read past by `voice_note::without_note`, which strips
/// only up to the first one.
fn sayings_violations(id: &str, say: &VoiceSayings) -> Vec<String> {
    let mut violations = Vec::new();
    for key in SAY_KEYS {
        let Some(value) = say.get(key) else { continue };
        if value.trim().is_empty() {
            violations.push(format!("voice dictionary {id} say {key} must not be empty"));
        }
        if value.contains(['\n', '\r']) {
            violations.push(format!(
                "voice dictionary {id} say {key} must be one line, or a note is read past its first line break"
            ));
        }
    }
    if let Some(approval) = say.approval.as_deref() {
        if !approval.contains(VoiceDictionary::APPROVAL_QUESTION) {
            violations.push(format!(
                "voice dictionary {id} say approval must contain {}",
                VoiceDictionary::APPROVAL_QUESTION
            ));
        }
    }
    if let Some(note) = say.note_cut_off.as_deref() {
        if !note.starts_with(gents_protocol::voice_note::MARKER) {
            violations.push(format!(
                "voice dictionary {id} say note_cut_off must start with {}",
                gents_protocol::voice_note::MARKER
            ));
        }
        if !note.contains(VoiceDictionary::HEARD_QUOTE) {
            violations.push(format!(
                "voice dictionary {id} say note_cut_off must contain {}",
                VoiceDictionary::HEARD_QUOTE
            ));
        }
    }
    for (key, note) in [
        ("note_cut_off_early", &say.note_cut_off_early),
        ("note_voice", &say.note_voice),
    ] {
        if note
            .as_deref()
            .is_some_and(|note| !note.starts_with(gents_protocol::voice_note::MARKER))
        {
            violations.push(format!(
                "voice dictionary {id} say {key} must start with {}",
                gents_protocol::voice_note::MARKER
            ));
        }
    }
    if let Some(note) = say.note_glossary.as_deref() {
        if !note.contains(VoiceDictionary::GLOSSARY_TERMS) {
            violations.push(format!(
                "voice dictionary {id} say note_glossary must contain {}",
                VoiceDictionary::GLOSSARY_TERMS
            ));
        }
    }
    violations
}

/// The glossary's bounds. Its terms are rendered into the opening note's one
/// line, so none may break it, and a quote inside a heard form would close
/// the quotes it is rendered in.
fn glossary_violations(id: &str, glossary: &[VoiceTerm]) -> Vec<String> {
    let mut violations = Vec::new();
    if glossary.len() > VoiceDictionary::MAX_GLOSSARY {
        violations.push(format!(
            "voice dictionary {id} glossary has {} terms, at most {}",
            glossary.len(),
            VoiceDictionary::MAX_GLOSSARY
        ));
    }
    let broken = |text: &str| text.contains(['\n', '\r']);
    let mut seen = std::collections::BTreeSet::new();
    for entry in glossary {
        let term = entry.term.trim();
        if term.is_empty() || term.len() > VoiceDictionary::MAX_PHRASE_BYTES || broken(term) {
            violations.push(format!(
                "voice dictionary {id} glossary term {term:?} must be one line of 1 to {} bytes",
                VoiceDictionary::MAX_PHRASE_BYTES
            ));
        }
        if !seen.insert(entry.key()) {
            violations.push(format!(
                "voice dictionary {id} glossary names term {term:?} twice; a later dictionary replaces a term, one dictionary names it once"
            ));
        }
        if entry.heard_as.len() > VoiceDictionary::MAX_HEARD_AS {
            violations.push(format!(
                "voice dictionary {id} glossary term {term:?} has {} heard forms, at most {}",
                entry.heard_as.len(),
                VoiceDictionary::MAX_HEARD_AS
            ));
        }
        for heard in &entry.heard_as {
            let heard = heard.trim();
            if heard.is_empty()
                || heard.len() > VoiceDictionary::MAX_PHRASE_BYTES
                || broken(heard)
                || heard.contains('"')
            {
                violations.push(format!(
                    "voice dictionary {id} glossary term {term:?} heard form {heard:?} must be one unquoted line of 1 to {} bytes",
                    VoiceDictionary::MAX_PHRASE_BYTES
                ));
            }
        }
        if let Some(about) = entry.about.as_deref() {
            if about.len() > VoiceDictionary::MAX_ABOUT_BYTES || broken(about) {
                violations.push(format!(
                    "voice dictionary {id} glossary term {term:?} about must be one line of at most {} bytes",
                    VoiceDictionary::MAX_ABOUT_BYTES
                ));
            }
        }
    }
    violations
}

/// One phrase list's bounds. A phrase is read as the grammar's words, so one
/// that is only punctuation carries no words and can never be matched;
/// `overlaps` ignores it too, which would let it slip past a `no`.
fn phrase_list_violations(id: &str, name: &str, list: &[String]) -> Vec<String> {
    let mut violations = Vec::new();
    if list.len() > VoiceDictionary::MAX_PHRASES {
        violations.push(format!(
            "voice dictionary {id} {name} has {} phrases, at most {}",
            list.len(),
            VoiceDictionary::MAX_PHRASES
        ));
    }
    for word in list {
        let word = word.trim();
        if word.is_empty() {
            violations.push(format!(
                "voice dictionary {id} {name} must not carry an empty phrase"
            ));
        } else if word.len() > VoiceDictionary::MAX_PHRASE_BYTES {
            violations.push(format!(
                "voice dictionary {id} {name} carries a phrase longer than {} bytes",
                VoiceDictionary::MAX_PHRASE_BYTES
            ));
        } else if phrase_key(word).is_empty() {
            violations.push(format!(
                "voice dictionary {id} {name} carries a phrase with no words to read, {word:?}"
            ));
        }
    }
    violations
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

/// Rejects a correction that can rewrite an answer for the user: one that
/// matches nothing at all can only inject words into silence, and one that
/// rewrites into an answer word answers for the user. A correction is for a
/// misheard name, never for consent; the approval grammar reads the words the
/// user actually said.
fn correction_rewrite_violation(
    id: &str,
    correction: &VoiceCorrection,
    yes: &[String],
    no: &[String],
) -> Vec<String> {
    let mut violations = Vec::new();
    if correction.replacement.len() > VoiceDictionary::MAX_REPLACEMENT_BYTES {
        violations.push(format!(
            "voice dictionary {id} correction replacement is longer than {} bytes",
            VoiceDictionary::MAX_REPLACEMENT_BYTES
        ));
        return violations;
    }
    let Ok(pattern) = compile(&correction.pattern, true) else {
        return violations;
    };
    if pattern.is_match("") {
        violations.push(format!(
            "voice dictionary {id} correction {:?} matches the empty string, so it rewrites every transcript",
            correction.pattern
        ));
    }
    let replacement = phrase_key(&correction.replacement);
    if replacement.is_empty() {
        violations.push(format!(
            "voice dictionary {id} correction {:?} has no words to put in place",
            correction.pattern
        ));
        return violations;
    }
    for (name, list) in [("yes", yes), ("no", no)] {
        if list.iter().any(|phrase| phrase_key(phrase) == replacement) {
            violations.push(format!(
                "voice dictionary {id} correction {:?} rewrites into the {name} phrase {replacement:?}",
                correction.pattern
            ));
        }
    }
    violations
}

fn rewrite_violations(id: &str, rewrites: &[VoiceRewrite]) -> Vec<String> {
    let mut violations = Vec::new();
    if rewrites.len() > VoiceDictionary::MAX_REWRITES {
        violations.push(format!(
            "voice dictionary {id} has {} rewrites, at most {}",
            rewrites.len(),
            VoiceDictionary::MAX_REWRITES
        ));
    }
    for rewrite in rewrites {
        violations.extend(pattern_violation(id, "rewrite", &rewrite.pattern, false));
        if rewrite.replacement.len() > VoiceDictionary::MAX_REPLACEMENT_BYTES {
            violations.push(format!(
                "voice dictionary {id} rewrite replacement is longer than {} bytes",
                VoiceDictionary::MAX_REPLACEMENT_BYTES
            ));
        }
        if rewrite.unless.len() > VoiceDictionary::MAX_UNLESS {
            violations.push(format!(
                "voice dictionary {id} rewrite has {} unless patterns, at most {}",
                rewrite.unless.len(),
                VoiceDictionary::MAX_UNLESS
            ));
        }
        for unless in &rewrite.unless {
            violations.extend(pattern_violation(id, "rewrite unless", unless, false));
        }
    }
    violations
}

pub(crate) fn compile(pattern: &str, case_insensitive: bool) -> Result<regex::Regex, regex::Error> {
    let mut builder = regex::RegexBuilder::new(pattern);
    builder
        .case_insensitive(case_insensitive)
        .size_limit(VoiceDictionary::REGEX_SIZE_LIMIT)
        .dfa_size_limit(VoiceDictionary::REGEX_SIZE_LIMIT);
    builder.build()
}

/// The grammar's word split: ASCII letters lowered, `’` read as `'`, and
/// anything but letters, digits, `'` and non-ASCII characters splitting words.
/// Lean `Voice.words`.
/// Non-ASCII whitespace and Unicode/CJK punctuation that split words without
/// becoming part of them. Lean: `Voice.nonAsciiSeparator`.
fn non_ascii_separator(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '。' | '、'
                | '！'
                | '？'
                | '．'
                | '，'
                | '；'
                | '：'
                | '・'
                | '「'
                | '」'
                | '『'
                | '』'
                | '（'
                | '）'
                | '…'
                | '—'
                | '–'
                | '“'
                | '”'
                | '‘'
                | '¡'
                | '¿'
                | '«'
                | '»'
        )
}

pub fn words(text: &str) -> Vec<String> {
    let kept: String = text
        .chars()
        .map(|c| {
            let c = if c == '’' {
                '\''
            } else {
                c.to_ascii_lowercase()
            };
            if c.is_ascii_alphanumeric() || c == '\'' || (!c.is_ascii() && !non_ascii_separator(c))
            {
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
    pub note_voice: String,
    pub note_glossary: String,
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
    /// What transcription makes of a cough or silence; empty if the pack sets
    /// none, so nothing is dropped as a phantom but what its thresholds say.
    pub phantoms: Vec<String>,
    /// The words a trailing transcript may end on; empty if the pack sets none.
    pub trailing: Vec<String>,
    /// What transcription writes for a sound that is no speech; empty if the
    /// pack sets none, so only sound tags are dropped.
    pub sounds: Vec<String>,
    pub corrections: Vec<VoiceCorrection>,
    pub rewrites: Vec<VoiceRewrite>,
    /// The layered glossary, each term once, in the order first named.
    pub glossary: Vec<VoiceTerm>,
    pub numbers: VoiceNumbers,
}

impl VoiceScript {
    fn rendered_glossary_len(&self) -> usize {
        let mut len: usize = 0;
        for (index, term) in self.glossary.iter().enumerate() {
            if index > 0 {
                len = len.saturating_add("; ".len());
            }
            len = len.saturating_add(term.rendered_len());
        }
        len
    }

    /// Exact byte length of [`opening_note`](Self::opening_note), computed
    /// without allocating the expanded note.
    pub fn opening_note_len(&self) -> usize {
        if self.glossary.is_empty() {
            return self.say.note_voice.len();
        }
        let placeholder = VoiceDictionary::GLOSSARY_TERMS;
        let occurrences = self.say.note_glossary.matches(placeholder).count();
        let template_without_placeholders = self
            .say
            .note_glossary
            .len()
            .saturating_sub(occurrences.saturating_mul(placeholder.len()));
        let glossary_note_len = template_without_placeholders
            .saturating_add(occurrences.saturating_mul(self.rendered_glossary_len()));
        self.say
            .note_voice
            .len()
            .saturating_add(1)
            .saturating_add(glossary_note_len)
    }

    /// The note a conversation's first turn opens with: `note_voice`, then
    /// `note_glossary` with the terms in `{terms}` when there are any. One
    /// line, like every note, so the transcripts drop all of it.
    ///
    /// Rejects expansions above [`VoiceDictionary::MAX_OPENING_NOTE_BYTES`]
    /// before allocating so repeated `{terms}` placeholders cannot allocate
    /// an oversized string.
    pub fn opening_note(&self) -> Result<String> {
        let note_len = self.opening_note_len();
        if note_len > VoiceDictionary::MAX_OPENING_NOTE_BYTES {
            anyhow::bail!(
                "voice script opening note is {note_len} bytes, at most {}",
                VoiceDictionary::MAX_OPENING_NOTE_BYTES
            );
        }
        if self.glossary.is_empty() {
            return Ok(self.say.note_voice.clone());
        }
        let placeholder = VoiceDictionary::GLOSSARY_TERMS;
        if !self.say.note_glossary.contains(placeholder) {
            return Ok(format!(
                "{} {}",
                self.say.note_voice, self.say.note_glossary
            ));
        }
        let terms: Vec<String> = self.glossary.iter().map(VoiceTerm::render).collect();
        let rendered_terms = terms.join("; ");
        let mut out = String::with_capacity(note_len);
        out.push_str(&self.say.note_voice);
        out.push(' ');
        let mut first = true;
        for segment in self.say.note_glossary.split(placeholder) {
            if !first {
                out.push_str(&rendered_terms);
            }
            first = false;
            out.push_str(segment);
        }
        Ok(out)
    }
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
    opening_note: String,
}

impl CompiledScript {
    pub fn say(&self) -> &VoiceSay {
        &self.script.say
    }

    /// The numbers a conversation runs with; `resolve` filled every one.
    pub fn numbers(&self) -> &VoiceNumbers {
        &self.script.numbers
    }

    /// The opening note validated and rendered when the script was compiled.
    pub fn opening_note(&self) -> &str {
        &self.opening_note
    }
}

impl VoiceScript {
    /// Layers `dictionaries` in order, fills the numeric defaults, and refuses
    /// what a conversation cannot use. Every missing string and list is named
    /// together, so one run lists everything a pack still owes.
    pub fn resolve(dictionaries: &[VoiceDictionary]) -> Result<VoiceScript> {
        let mut say = VoiceSayings::default();
        let mut lists: [Option<Vec<String>>; 7] = [None, None, None, None, None, None, None];
        let mut corrections = Vec::new();
        let mut rewrites = Vec::new();
        let mut glossary: Vec<VoiceTerm> = Vec::new();
        let mut numbers = VoiceNumbers::default();
        for dictionary in dictionaries {
            for key in SAY_KEYS {
                if let Some(value) = dictionary.say.get(key) {
                    say.set(key, value.to_owned());
                }
            }
            for (index, list) in [
                dictionary.yes.as_deref(),
                dictionary.no.as_deref(),
                dictionary.fillers.as_deref(),
                dictionary.rest.as_deref(),
                dictionary.phantoms.as_deref(),
                dictionary.trailing.as_deref(),
                dictionary.sounds.as_deref(),
            ]
            .into_iter()
            .enumerate()
            {
                if let Some(list) = list {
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
            // Lean: `VoiceDictionary.layerGlossaries`.
            for entry in &dictionary.glossary {
                let key = entry.key();
                match glossary.iter_mut().find(|known| known.key() == key) {
                    Some(known) => *known = entry.clone(),
                    None => glossary.push(entry.clone()),
                }
            }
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
        // `fillers`, `phantoms`, `trailing` and `sounds` may stay empty: a
        // language or overlay need not have any.
        for (name, list) in [("yes", &lists[0]), ("no", &lists[1]), ("rest", &lists[3])] {
            if list.as_ref().is_none_or(Vec::is_empty) {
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
                note_voice: take("note_voice"),
                note_glossary: take("note_glossary"),
            },
            yes: lists[0].take().unwrap_or_default(),
            no: lists[1].take().unwrap_or_default(),
            fillers: lists[2].take().unwrap_or_default(),
            rest: lists[3].take().unwrap_or_default(),
            phantoms: lists[4].take().unwrap_or_default(),
            trailing: lists[5].take().unwrap_or_default(),
            sounds: lists[6].take().unwrap_or_default(),
            corrections,
            rewrites,
            glossary,
            numbers: numbers.concrete(),
        };
        let violations = script.validation_violations();
        if !violations.is_empty() {
            anyhow::bail!(violations.join("; "));
        }
        Ok(script)
    }

    /// Rules a resolved script must still satisfy. The lists may not overlap,
    /// because any `no` word reads as a no and a `rest` word must not answer a
    /// tool approval; every field keeps its caps after layering; and no
    /// correction may rewrite an answer the user did not give.
    pub fn validation_violations(&self) -> Vec<String> {
        let mut violations = Vec::new();
        let lists = [
            ("yes", &self.yes),
            ("no", &self.no),
            ("rest", &self.rest),
            ("sounds", &self.sounds),
        ];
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
        // Layering appends, so the caps a single dictionary holds are measured
        // again on the resolved lists: two legal dictionaries can stack into an
        // illegal script.
        for (name, list) in [
            ("yes", &self.yes),
            ("no", &self.no),
            ("fillers", &self.fillers),
            ("rest", &self.rest),
            ("phantoms", &self.phantoms),
            ("trailing", &self.trailing),
            ("sounds", &self.sounds),
        ] {
            violations.extend(phrase_list_violations("resolved", name, list));
        }
        violations.extend(rewrite_violations("resolved", &self.rewrites));
        violations.extend(glossary_violations("resolved", &self.glossary));
        let note = self.opening_note_len();
        if note > VoiceDictionary::MAX_OPENING_NOTE_BYTES {
            violations.push(format!(
                "voice script opening note is {note} bytes, at most {}",
                VoiceDictionary::MAX_OPENING_NOTE_BYTES
            ));
        }
        if self.corrections.len() > VoiceDictionary::MAX_CORRECTIONS {
            violations.push(format!(
                "voice script has {} corrections, at most {}",
                self.corrections.len(),
                VoiceDictionary::MAX_CORRECTIONS
            ));
        }
        for correction in &self.corrections {
            violations.extend(pattern_violation(
                "resolved",
                "correction",
                &correction.pattern,
                true,
            ));
            violations.extend(correction_rewrite_violation(
                "resolved", correction, &self.yes, &self.no,
            ));
        }
        violations.extend(sayings_violations("resolved", &self.sayings()));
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

    fn sayings(&self) -> VoiceSayings {
        VoiceSayings {
            approval: Some(self.say.approval.clone()),
            approval_again: Some(self.say.approval_again.clone()),
            approved: Some(self.say.approved.clone()),
            denied: Some(self.say.denied.clone()),
            no_answer: Some(self.say.no_answer.clone()),
            more: Some(self.say.more.clone()),
            note_cut_off: Some(self.say.note_cut_off.clone()),
            note_cut_off_early: Some(self.say.note_cut_off_early.clone()),
            note_voice: Some(self.say.note_voice.clone()),
            note_glossary: Some(self.say.note_glossary.clone()),
        }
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
        let opening_note = self.opening_note()?;
        Ok(CompiledScript {
            script: self.clone(),
            rewrites,
            corrections,
            opening_note,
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
                "note_cut_off_early": "[voice-note] cut off early",
                "note_voice": "[voice-note] spoken",
                "note_glossary": "Names: {terms}."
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

    /// Finding 2: a phrase of punctuation only carries no words, so it can
    /// never match and `overlaps` ignores it -- `"no": ["..."]` next to
    /// `"yes": ["no"]` would deny nothing and approve on a `"No."`.
    #[test]
    fn a_phrase_with_no_words_is_refused() {
        let mut value = base();
        value["no"] = json!(["..."]);
        value["yes"] = json!(["no"]);
        let error = dictionary(value).validate().unwrap_err();
        assert!(
            format!("{error:#}").contains("no words to read"),
            "{error:#}"
        );
    }

    /// Finding 1: a correction that matches the empty string rewrites any
    /// transcript, silence included, and one that rewrites into an answer
    /// word approves or denies for the user.
    #[test]
    fn a_correction_that_could_answer_for_the_user_is_refused() {
        for (pattern, replacement) in [
            ("", "yes"),
            ("^$", "yes"),
            ("clode", "yes"),
            ("\\bno\\b", "yes"),
            ("no", "no"),
        ] {
            let mut value = base();
            value["yes"] = json!(["yes"]);
            value["no"] = json!(["no"]);
            value["corrections"] = json!([{ "pattern": pattern, "replacement": replacement }]);
            let error = dictionary(value).validate().unwrap_err();
            let message = format!("{error:#}");
            assert!(
                message.contains("correction"),
                "{pattern:?} -> {replacement:?} was accepted: {message}"
            );
        }
    }

    /// Findings 8 and 9: a resolved dictionary's own numbers are judged at
    /// install time, with the defaults it inherits.
    #[test]
    fn a_dictionarys_own_numbers_are_judged_where_they_are_written() {
        let mut value = base();
        value["numbers"] = json!({"voiced": 0.0});
        let error = dictionary(value).validate().unwrap_err();
        assert!(format!("{error:#}").contains("voiced"), "{error:#}");

        for (field, setting) in [("loud_rms", 0.0), ("silent_rms", 0.0)] {
            let mut value = base();
            value["numbers"] = json!({ field: setting });
            let error = dictionary(value).validate().unwrap_err();
            assert!(format!("{error:#}").contains(field), "{error:#}");
        }

        let mut value = base();
        value["numbers"] = json!({"confirm_millis": 0});
        let error = dictionary(value).validate().unwrap_err();
        assert!(format!("{error:#}").contains("confirm_millis"), "{error:#}");
    }

    /// Finding 9: a pack raises no regex past the compiled working-memory cap,
    /// so a handful of tiny patterns cannot hold ten megabytes each.
    #[test]
    fn a_pattern_that_expands_past_the_regex_memory_cap_is_refused() {
        let mut value = base();
        value["rewrites"] = json!([{"pattern": "a{1000}{1000}", "replacement": "x"}]);
        let error = dictionary(value).validate().unwrap_err();
        assert!(format!("{error:#}").contains("size limit"), "{error:#}");
    }

    /// Finding 9: layering appends, so two legal dictionaries can stack into a
    /// script over the cap; the resolved script is judged too.
    #[test]
    fn caps_are_enforced_after_layering() {
        let mut dictionaries = Vec::new();
        for index in 0..(VoiceDictionary::MAX_REWRITES / 2 + 1) {
            let mut value = base();
            value["dictionary_id"] = json!(format!("d{dindex}", dindex = index));
            value["rewrites"] = json!([
                {"pattern": "one", "replacement": "1"},
                {"pattern": "two", "replacement": "2"}
            ]);
            dictionaries.push(dictionary(value));
        }
        let error = VoiceScript::resolve(&dictionaries).unwrap_err();
        assert!(format!("{error:#}").contains("rewrites"), "{error:#}");
    }

    /// Finding 9: a cut-off note with a line break in it would be read past by
    /// `without_note`, which strips only up to the first one.
    #[test]
    fn a_cut_off_note_must_be_one_line() {
        let mut value = base();
        value["say"]["note_cut_off"] = json!("[voice-note] cut off at {heard}\nand then some");
        let error = dictionary(value).validate().unwrap_err();
        assert!(format!("{error:#}").contains("one line"), "{error:#}");
    }

    #[test]
    fn the_glossary_layering_decision_matches_the_lean_model() {
        families::voice_dictionary_glossary_layering::replay(|input| {
            let mut dictionaries = vec![dictionary(base())];
            for (index, layer) in input.layers.iter().enumerate() {
                let mut layer_dict = dictionary(json!({
                    "dictionary_id": format!("layer-{index}"),
                    "node_did": "did:key:n"
                }));
                layer_dict.glossary = layer
                    .iter()
                    .map(|term| VoiceTerm {
                        term: term.term.clone(),
                        heard_as: term.heard_as.clone(),
                        about: term.about.clone(),
                    })
                    .collect();
                dictionaries.push(layer_dict);
            }
            let script = VoiceScript::resolve(&dictionaries)
                .unwrap_or_else(|err| panic!("case {} failed to resolve: {err:#}", input.name));
            script
                .glossary
                .into_iter()
                .map(
                    |entry| families::voice_dictionary_glossary_layering::GlossaryTerm {
                        term: entry.term,
                        heard_as: entry.heard_as,
                        about: entry.about,
                    },
                )
                .collect()
        });
    }

    #[test]
    fn the_opening_note_formats_terms_and_strips_cleanly() {
        let mut dict = base();
        dict["glossary"] = json!([
            {"term": "Sagax", "heard_as": ["Saga X", "Sega X"], "about": "a project"},
            {"term": "defradb"},
            {"term": "Gents", "heard_as": ["Jans"]}
        ]);
        let script = VoiceScript::resolve(&[dictionary(dict)]).unwrap();
        let note = script.opening_note().unwrap();
        assert_eq!(note.len(), script.opening_note_len());
        assert_eq!(
            note,
            "[voice-note] spoken Names: \"Saga X\" / \"Sega X\" = Sagax (a project); defradb; \"Jans\" = Gents."
        );
        assert_eq!(
            gents_protocol::voice_note::without_note(&gents_protocol::voice_note::opening(
                &note,
                "Open sagax."
            )),
            "Open sagax.",
            "the transcripts drop the whole note"
        );
    }

    #[test]
    fn with_no_glossary_the_opening_note_is_the_voice_note_alone() {
        let script = VoiceScript::resolve(&[dictionary(base())]).unwrap();
        let note = script.opening_note().unwrap();
        assert_eq!(note.len(), script.opening_note_len());
        assert_eq!(note, "[voice-note] spoken");
    }

    #[test]
    fn repeated_glossary_placeholders_are_rejected_before_allocation() {
        let heard: Vec<String> = (0..VoiceDictionary::MAX_HEARD_AS)
            .map(|index| format!("{index}{}", "x".repeat(59)))
            .collect();
        let glossary = json!((0..200)
            .map(|index| json!({"term": format!("term{index}"), "heard_as": heard, "about": "a".repeat(150)}))
            .collect::<Vec<_>>());
        let repeated_template =
            format!("Names: {}.", VoiceDictionary::GLOSSARY_TERMS.repeat(2_000));
        let mut value = base();
        value["say"]["note_glossary"] = json!(repeated_template);
        value["glossary"] = glossary;
        let dict = dictionary(value);
        dict.validate().expect("single dictionary caps pass");
        let error = VoiceScript::resolve(std::slice::from_ref(&dict)).unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("opening note is")
                && message.contains(&format!(
                    "at most {}",
                    VoiceDictionary::MAX_OPENING_NOTE_BYTES
                )),
            "{message}"
        );

        let unvalidated = VoiceScript {
            say: VoiceSay {
                approval: "{question}".into(),
                approval_again: "again".into(),
                approved: "ok".into(),
                denied: "no".into(),
                no_answer: "none".into(),
                more: "more".into(),
                note_cut_off: "[voice-note] {heard}".into(),
                note_cut_off_early: "[voice-note] early".into(),
                note_voice: "[voice-note] spoken".into(),
                note_glossary: repeated_template,
            },
            yes: vec!["yes".into()],
            no: vec!["no".into()],
            fillers: Vec::new(),
            rest: vec!["rest".into()],
            phantoms: Vec::new(),
            trailing: Vec::new(),
            sounds: Vec::new(),
            corrections: Vec::new(),
            rewrites: Vec::new(),
            glossary: dict.glossary,
            numbers: VoiceNumbers::default().concrete(),
        };
        assert!(unvalidated.opening_note_len() > 100_000_000);
        let direct_err = unvalidated.opening_note().unwrap_err();
        assert!(
            format!("{direct_err:#}").contains(&format!(
                "opening note is {} bytes, at most {}",
                unvalidated.opening_note_len(),
                VoiceDictionary::MAX_OPENING_NOTE_BYTES
            )),
            "{direct_err:#}"
        );
    }

    /// Each rule keeps the note a note: the marker opens it, the glossary has
    /// a place, and no term can break its line or its quotes.
    #[test]
    fn a_voice_note_or_glossary_that_would_break_the_note_is_refused() {
        let cases = [
            (
                "say",
                json!({"note_voice": "spoken, no marker"}),
                "note_voice must start with",
            ),
            (
                "say",
                json!({"note_glossary": "Names."}),
                "note_glossary must contain {terms}",
            ),
            (
                "glossary",
                json!([{"term": "sagax", "heard_as": ["Saga \"X\""]}]),
                "unquoted line",
            ),
            (
                "glossary",
                json!([{"term": "sagax\nand more"}]),
                "must be one line",
            ),
            (
                "glossary",
                json!([{"term": "sagax", "about": "a\nproject"}]),
                "about must be one line",
            ),
            (
                "glossary",
                json!([{"term": " "}]),
                "must be one line of 1 to",
            ),
            (
                "glossary",
                json!([{"term": "sagax", "about": "a project"}, {"term": "Sagax"}]),
                "names term \"Sagax\" twice",
            ),
        ];
        for (field, value, expected) in cases {
            let mut dictionary_value = base();
            if field == "say" {
                for (key, text) in value.as_object().unwrap() {
                    dictionary_value["say"][key] = text.clone();
                }
            } else {
                dictionary_value[field] = value;
            }
            let error = dictionary(dictionary_value).validate().unwrap_err();
            assert!(
                format!("{error:#}").contains(expected),
                "{expected}: {error:#}"
            );
        }
    }

    /// Layering appends, so two legal glossaries can stack past the cap.
    #[test]
    fn the_glossary_cap_holds_after_layering() {
        let terms = |prefix: &str| {
            (0..VoiceDictionary::MAX_GLOSSARY / 2 + 1)
                .map(|index| json!({"term": format!("{prefix}{index}")}))
                .collect::<Vec<_>>()
        };
        let mut first = base();
        first["glossary"] = json!(terms("a"));
        let second = dictionary(json!({
            "dictionary_id": "overlay",
            "node_did": "did:key:n",
            "glossary": terms("b")
        }));
        let error = VoiceScript::resolve(&[dictionary(first), second]).unwrap_err();
        assert!(format!("{error:#}").contains("glossary has"), "{error:#}");
    }

    /// Within every per-term cap, enough heard forms still make a note too
    /// long to send on each conversation's first turn.
    #[test]
    fn an_opening_note_past_its_cap_is_refused() {
        let heard: Vec<String> = (0..VoiceDictionary::MAX_HEARD_AS)
            .map(|index| format!("{index}{}", "x".repeat(59)))
            .collect();
        let mut value = base();
        value["glossary"] = json!((0..40)
            .map(|index| json!({"term": format!("term{index}"), "heard_as": heard}))
            .collect::<Vec<_>>());
        let dictionary = dictionary(value);
        dictionary.validate().expect("each term is within its caps");
        let error = VoiceScript::resolve(&[dictionary]).unwrap_err();
        assert!(
            format!("{error:#}").contains("opening note is"),
            "{error:#}"
        );
    }

    /// Findings 1 and 2: the resolved script refuses what a single dictionary
    /// cannot see -- a correction written in one overlay answering through the
    /// `yes` list of another.
    #[test]
    fn a_layered_correction_that_answers_through_another_dictionary_is_refused() {
        let mut first = base();
        first["corrections"] = json!([]);
        let mut second = json!({
            "dictionary_id": "overlay",
            "node_did": "did:key:n",
            "corrections": [{"pattern": "clode", "replacement": "yes"}]
        });
        second["yes"] = json!(["yes"]);
        let error = VoiceScript::resolve(&[dictionary(first), dictionary(second)]).unwrap_err();
        assert!(
            format!("{error:#}").contains("rewrites into the yes phrase"),
            "{error:#}"
        );
    }

    /// Finding 8: the phantom and trailing lists are a pack's, replaced whole
    /// by the last dictionary that sets them.
    #[test]
    fn phantoms_and_trailing_lists_layer_whole() {
        let mut first = base();
        first["phantoms"] = json!(["thank you", "okay"]);
        first["trailing"] = json!(["and", "or"]);
        let second = dictionary(json!({
            "dictionary_id": "overlay",
            "node_did": "did:key:n",
            "phantoms": ["danke schön"],
            "trailing": ["und"]
        }));
        let script = VoiceScript::resolve(&[dictionary(first), second]).unwrap();
        assert_eq!(script.phantoms, ["danke schön"]);
        assert_eq!(script.trailing, ["und"]);
    }

    /// A sound is dropped before the grammar reads it, so one that is also a
    /// yes, a no or a rest word would make that answer unhearable.
    #[test]
    fn a_sound_that_is_also_an_answer_is_refused() {
        let mut first = base();
        first["sounds"] = json!(["sigh", "yes"]);
        let error = VoiceScript::resolve(&[dictionary(first)]).unwrap_err();
        assert!(format!("{error:#}").contains("sounds"), "{error:#}");
        let mut layered = base();
        layered["sounds"] = json!(["sigh"]);
        let script = VoiceScript::resolve(&[dictionary(layered)]).unwrap();
        assert_eq!(script.sounds, ["sigh"]);
    }

    /// Finding 9: a profile's dictionaries are resolved and validated together
    /// where the file is read, so an overlap across layers fails the install.
    #[test]
    fn a_layered_script_is_what_a_profile_is_judged_on() {
        let mut first = base();
        first["no"] = json!(["no"]);
        let second = json!({
            "dictionary_id": "overlay",
            "node_did": "did:key:n",
            "yes": ["no problem"]
        });
        let script = VoiceScript::resolve(&[dictionary(first), dictionary(second)]).unwrap_err();
        assert!(
            format!("{script:#}").contains("phrases yes and no"),
            "{script:#}"
        );
    }

    #[test]
    fn numeric_cross_field_bounds_are_validated_after_layering() {
        let base_small_sentence = dictionary(json!({
            "dictionary_id": "base",
            "node_did": "did:key:n",
            "say": base()["say"],
            "yes": ["yes"],
            "no": ["no"],
            "rest": ["the rest"],
            "numbers": {"min_sentence_chars": 5}
        }));
        let overlay_small_chunk = dictionary(json!({
            "dictionary_id": "overlay",
            "node_did": "did:key:n",
            "numbers": {"chunk_chars": 10}
        }));
        base_small_sentence.validate().unwrap();
        overlay_small_chunk.validate().expect(
            "chunk_chars: 10 alone must not be rejected against default min_sentence_chars",
        );
        let resolved = VoiceScript::resolve(&[base_small_sentence, overlay_small_chunk]).unwrap();
        assert_eq!(resolved.numbers.chunk_chars(), 10);
        assert_eq!(resolved.numbers.min_sentence_chars(), 5);

        let base_large_chunk = dictionary(json!({
            "dictionary_id": "base",
            "node_did": "did:key:n",
            "say": base()["say"],
            "yes": ["yes"],
            "no": ["no"],
            "rest": ["the rest"],
            "numbers": {"chunk_chars": 500}
        }));
        let overlay_large_sentence = dictionary(json!({
            "dictionary_id": "overlay",
            "node_did": "did:key:n",
            "numbers": {"min_sentence_chars": 400}
        }));
        base_large_chunk.validate().unwrap();
        overlay_large_sentence.validate().expect(
            "min_sentence_chars: 400 alone must not be rejected against default chunk_chars",
        );
        let resolved = VoiceScript::resolve(&[base_large_chunk, overlay_large_sentence]).unwrap();
        assert_eq!(resolved.numbers.chunk_chars(), 500);
        assert_eq!(resolved.numbers.min_sentence_chars(), 400);

        // Invalid resolved combinations still fail after layering.
        let bad_overlay = dictionary(json!({
            "dictionary_id": "bad-overlay",
            "node_did": "did:key:n",
            "numbers": {"min_sentence_chars": 400}
        }));
        let error = VoiceScript::resolve(&[dictionary(base()), bad_overlay]).unwrap_err();
        assert!(
            format!("{error:#}").contains("min_sentence_chars 400 must not exceed chunk_chars 200"),
            "{error:#}"
        );
    }

    #[test]
    fn explicit_empty_overlay_lists_clear_inherited_lists_while_omitted_inherit() {
        let mut first = base();
        first["phantoms"] = json!(["thank you", "okay"]);
        first["trailing"] = json!(["and", "or"]);
        first["sounds"] = json!(["sigh"]);
        first["fillers"] = json!(["okay", "please"]);

        // Omitted (and null) overlay fields keep inherited entries.
        let inherit = dictionary(json!({
            "dictionary_id": "inherit",
            "node_did": "did:key:n",
            "trailing": null
        }));
        let kept = VoiceScript::resolve(&[dictionary(first.clone()), inherit]).unwrap();
        assert_eq!(kept.phantoms, ["thank you", "okay"]);
        assert_eq!(kept.trailing, ["and", "or"]);
        assert_eq!(kept.sounds, ["sigh"]);
        assert_eq!(kept.fillers, ["okay", "please"]);

        // Explicit empty arrays clear inherited entries.
        let clear = dictionary(json!({
            "dictionary_id": "clear",
            "node_did": "did:key:n",
            "phantoms": [],
            "trailing": [],
            "sounds": [],
            "fillers": []
        }));
        clear.validate().unwrap();
        let cleared = VoiceScript::resolve(&[dictionary(first.clone()), clear]).unwrap();
        assert!(cleared.phantoms.is_empty());
        assert!(cleared.trailing.is_empty());
        assert!(cleared.sounds.is_empty());
        assert!(cleared.fillers.is_empty());

        // Clearing a required list fails resolution.
        let clear_yes = dictionary(json!({
            "dictionary_id": "clear-yes",
            "node_did": "did:key:n",
            "yes": []
        }));
        let error = VoiceScript::resolve(&[dictionary(first), clear_yes]).unwrap_err();
        assert!(
            format!("{error:#}").contains("missing the yes phrases"),
            "{error:#}"
        );
    }

    #[test]
    fn rms_thresholds_above_signed_16bit_pcm_max_are_rejected() {
        for field in ["loud_rms", "silent_rms"] {
            let mut too_high = base();
            too_high["numbers"] = json!({ field: 40_000.0 });
            let error = dictionary(too_high).validate().unwrap_err();
            assert!(format!("{error:#}").contains("32768"), "{field}: {error:#}");
        }
        let mut at_max = base();
        at_max["numbers"] = json!({ "loud_rms": 32_768.0, "silent_rms": 32_768.0 });
        let resolved = VoiceScript::resolve(&[dictionary(at_max)]).unwrap();
        assert_eq!(resolved.numbers.loud_rms(), 32_768.0);
        assert_eq!(resolved.numbers.silent_rms(), 32_768.0);
    }
}
