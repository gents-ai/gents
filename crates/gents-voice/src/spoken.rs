//! Applies the resolved script's ordered rewrites to a sentence before it is
//! spoken. Gents keeps no rewrite of its own: what a URL, a pull request
//! reference or a file path reads as comes from the voice dictionary.

use gents_documents::{CompiledRewrite, CompiledScript};

/// `text` as the script says it. Each rewrite runs in order over the whole
/// sentence; a match that also matches one of the rewrite's `unless` patterns
/// is left alone. Whitespace is collapsed and space before punctuation
/// dropped, so a rewrite that removes text does not leave double spaces.
pub fn sentence(text: &str, script: &CompiledScript) -> String {
    let mut spoken = text.to_owned();
    for rewrite in &script.rewrites {
        spoken = apply(&spoken, rewrite);
    }
    spoken.trim().to_owned()
}

fn apply(text: &str, rewrite: &CompiledRewrite) -> String {
    let unless = &rewrite.unless;
    rewrite
        .pattern
        .replace_all(text, |captures: &regex::Captures<'_>| {
            let matched = captures.get(0).map_or("", |matched| matched.as_str());
            if unless.iter().any(|pattern| pattern.is_match(matched)) {
                return matched.to_owned();
            }
            let mut replaced = String::new();
            captures.expand(&rewrite.replacement, &mut replaced);
            replaced
        })
        .into_owned()
}

/// The pack's dictionary as a test fixture: the generic English base.
#[cfg(test)]
pub(crate) fn generic_dictionary() -> gents_documents::VoiceDictionary {
    serde_json::from_value(serde_json::json!({
        "dictionary_id": "gents-voice",
        "node_did": "did:key:n",
        "say": {
            "approval": "{question} Say yes or no.",
            "approval_again": "Sorry, was that a yes or a no?",
            "approved": "Okay.",
            "denied": "Okay, I won't.",
            "no_answer": "Sorry, I didn't get an answer to that.",
            "more": "That was a lot. Want the rest?",
            "note_cut_off": "[voice-note] you were cut off; the user heard up to \"{heard}\"",
            "note_cut_off_early": "[voice-note] you were cut off before the user heard any of your reply",
            "note_voice": "[voice-note] this conversation is spoken: the user's words are transcribed speech",
            "note_glossary": "Names they may say: {terms}."
        },
        "yes": ["yes", "yeah", "yep", "yup", "sure", "go ahead", "do it", "run it", "allow", "approve"],
        "no": ["no", "nope", "don't", "not", "wait", "stop", "cancel"],
        "fillers": ["okay", "ok", "please", "um", "go", "it", "now"],
        "rest": ["the rest", "read the rest", "go on", "continue", "keep going"],
        "phantoms": [
            "thank you", "thank you very much", "thank you for watching", "thanks",
            "thanks for watching", "you", "bye", "okay", "ok", "oh", "uh", "um", "hmm",
            "mm", "mhm"
        ],
        "trailing": [
            "and", "or", "but", "because", "um", "uh", "like", "the", "a", "an", "to",
            "of", "with", "if", "then", "maybe", "that", "which", "i", "i'm", "we", "my",
            "your", "is", "are", "was", "for", "just"
        ],
        "sounds": [
            "sigh", "sighs", "sniff", "sniffs", "sniffle", "cough", "coughs", "breath",
            "breathing", "laugh", "laughs", "laughter", "heh", "ha", "haha", "ahem",
            "clears throat"
        ],
        "rewrites": [
            {"pattern": "\\[([^\\]]*)\\]\\((?:[^()\\s]*)\\)", "replacement": "$1"},
            {"pattern": "(?:https?://|www\\.)[^\\s<>()\\[\\]]+", "replacement": "a link"},
            {"pattern": "(^|[\\s(])#(\\d{1,7})\\b", "replacement": "${1}pull request ${2}"},
            {"pattern": "\\b([0-9a-f]{4})[0-9a-f]{3,36}\\b", "replacement": "commit $1",
             "unless": ["^[0-9]+$", "^[a-f]+$"]},
            {"pattern": "(?:[\\w.\\-]+/)+([\\w\\-]+)(?:\\.[\\w\\-]+)*", "replacement": "$1"},
            {"pattern": "\\bv(\\d+(?:\\.\\d+)+)\\b", "replacement": "version ${1}"},
            {"pattern": "\\s*(?:->|→|=>)\\s*", "replacement": " to "},
            {"pattern": "[ \\t]{2,}", "replacement": " "},
            {"pattern": "\\s+([,.;:!?])", "replacement": "$1"}
        ]
    }))
    .expect("the generic dictionary is valid")
}

#[cfg(test)]
pub(crate) fn generic_script() -> gents_documents::CompiledScript {
    gents_documents::VoiceScript::resolve(&[generic_dictionary()])
        .unwrap()
        .compile()
        .unwrap()
}

#[cfg(test)]
mod tests {
    use gents_documents::{VoiceDictionary, VoiceNumbers, VoiceScript};

    use super::*;

    #[test]
    fn the_scripts_rewrites_read_a_sentence_as_words() {
        let script = generic_script();
        assert_eq!(
            sentence(
                "Read [the guide](https://example.com/x?y=1) first.",
                &script
            ),
            "Read the guide first."
        );
        assert_eq!(
            sentence("See https://example.com for more.", &script),
            "See a link for more."
        );
        assert_eq!(
            sentence("Fixed in #123.", &script),
            "Fixed in pull request 123."
        );
        assert_eq!(
            sentence("Ship v1.2.3 today.", &script),
            "Ship version 1.2.3 today."
        );
        assert_eq!(sentence("Input -> output.", &script), "Input to output.");
    }

    #[test]
    fn a_rewrite_that_does_not_match_leaves_the_sentence_alone() {
        let script = generic_script();
        assert_eq!(
            sentence("It used 1,200 tokens.", &script),
            "It used 1,200 tokens."
        );
    }

    #[test]
    fn issues_read_as_pull_requests_and_paths_keep_their_name() {
        let script = generic_script();
        assert_eq!(
            sentence("Fixed in #123.", &script),
            "Fixed in pull request 123."
        );
        assert_eq!(
            sentence("See (#42) and #7.", &script),
            "See (pull request 42) and pull request 7."
        );
        assert_eq!(
            sentence("#10000000 stays as it is.", &script),
            "#10000000 stays as it is."
        );
        assert_eq!(
            sentence("Edit crates/gents-voice/src/sentences.rs now.", &script),
            "Edit sentences now."
        );
        assert_eq!(sentence("See docs/design.md.", &script), "See design.");
    }

    #[test]
    fn a_hash_needs_a_digit_and_a_letter_and_reads_as_four() {
        let script = generic_script();
        assert_eq!(
            sentence("Merge 4f2a9c1 into main.", &script),
            "Merge commit 4f2a into main."
        );
        assert_eq!(
            sentence("It took 1234567 seconds.", &script),
            "It took 1234567 seconds."
        );
        assert_eq!(sentence("the deadbeef cafe", &script), "the deadbeef cafe");
        assert_eq!(
            sentence("at b3e5d0c9f1a24e6b7c8d9e0f1a2b3c4d5e6f7a8b now", &script),
            "at commit b3e5 now"
        );
    }

    #[test]
    fn every_rule_is_one_rewrite_of_the_pack() {
        let script = generic_script();
        assert_eq!(
            script.rewrites.len(),
            generic_dictionary().rewrites.len(),
            "the script applies exactly the dictionary's rewrites"
        );
        assert_eq!(
            sentence("No rewrites apply to this.", &script),
            "No rewrites apply to this."
        );
    }

    #[test]
    fn the_numbers_come_from_the_script() {
        let dictionary: VoiceDictionary = serde_json::from_value(serde_json::json!({
            "dictionary_id": "d",
            "node_did": "n",
            "say": {
                "approval": "{question}", "approval_again": "{question}",
                "approved": "ok", "denied": "no", "no_answer": "hmm",
                "more": "more?", "note_cut_off": "[voice-note] {heard}",
                "note_cut_off_early": "[voice-note] cut",
                "note_voice": "[voice-note] spoken", "note_glossary": "{terms}"
            },
            "yes": ["yes"], "no": ["no"], "fillers": [], "rest": ["rest"],
            "numbers": {"chunk_chars": 0, "min_sentence_chars": 8, "live_every_millis": 250}
        }))
        .unwrap();
        let script = VoiceScript::resolve(&[dictionary]).unwrap();
        assert_eq!(script.numbers.chunk_chars(), 0);
        assert_eq!(script.numbers.min_sentence_chars(), 8);
        assert_eq!(script.numbers.live_every_millis(), 250);
        assert_eq!(
            script.numbers.max_turn_millis(),
            VoiceNumbers::MAX_TURN_MILLIS
        );
    }

    #[test]
    fn an_unless_pattern_keeps_a_word_that_only_looks_like_a_hash() {
        let dictionary: VoiceDictionary = serde_json::from_value(serde_json::json!({
            "dictionary_id": "d", "node_did": "n",
            "say": {
                "approval": "{question}", "approval_again": "{question}",
                "approved": "ok", "denied": "no", "no_answer": "hmm",
                "more": "more?", "note_cut_off": "[voice-note] {heard}", "note_cut_off_early": "[voice-note] cut",
                "note_voice": "[voice-note] spoken", "note_glossary": "{terms}"
            },
            "yes": ["yes"], "no": ["no"], "fillers": [], "rest": ["rest"],
            "rewrites": [{"pattern": "\\b[0-9a-f]{7,40}\\b", "replacement": "hash $0",
                          "unless": ["^[0-9]+$"]}]
        }))
        .unwrap();
        let script = VoiceScript::resolve(&[dictionary])
            .unwrap()
            .compile()
            .unwrap();
        assert_eq!(sentence("ab12cd34", &script), "hash ab12cd34");
        assert_eq!(sentence("12345678", &script), "12345678");
    }

    #[test]
    fn a_dictionary_with_no_rewrites_says_the_sentence_as_written() {
        let mut value = serde_json::to_value(generic_dictionary()).unwrap();
        value["rewrites"] = serde_json::json!([]);
        let dictionary: VoiceDictionary = serde_json::from_value(value).unwrap();
        let script = gents_documents::VoiceScript::resolve(&[dictionary])
            .unwrap()
            .compile()
            .unwrap();
        assert_eq!(
            sentence("See https://example.com and #123.", &script),
            "See https://example.com and #123."
        );
    }

    #[test]
    fn a_later_rewrite_runs_after_an_earlier_one() {
        let dictionary: VoiceDictionary = serde_json::from_value(serde_json::json!({
            "dictionary_id": "d", "node_did": "n",
            "say": {
                "approval": "{question}", "approval_again": "{question}",
                "approved": "ok", "denied": "no", "no_answer": "hmm",
                "more": "more?", "note_cut_off": "[voice-note] {heard}", "note_cut_off_early": "[voice-note] cut",
                "note_voice": "[voice-note] spoken", "note_glossary": "{terms}"
            },
            "yes": ["yes"], "no": ["no"], "fillers": [], "rest": ["rest"],
            "rewrites": [
                {"pattern": "foo", "replacement": "bar"},
                {"pattern": "bar", "replacement": "baz"}
            ]
        }))
        .unwrap();
        let script = VoiceScript::resolve(&[dictionary])
            .unwrap()
            .compile()
            .unwrap();
        assert_eq!(sentence("foo", &script), "baz");
    }
}
