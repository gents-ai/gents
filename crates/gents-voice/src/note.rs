//! The note a voice turn opens with once the user cut the agent off. It tells
//! the agent where its reply stopped, so it does not take the rest as heard.
//! It is for the agent only: a transcript shows the turn without it.

/// Every note opens with this, and only a line opening with it is a note.
const OPENING: &str = "[voice: you were cut off";
/// The note quotes this many of the last words the user heard: where the
/// reply stopped is what matters, and the agent has the reply itself.
const QUOTED_WORDS: usize = 8;

/// The note for a reply cut off after the user heard `heard`, the spoken
/// sentences in order, the last perhaps cut short.
pub(crate) fn cut_off(heard: &[String]) -> String {
    let words: Vec<&str> = heard
        .iter()
        .flat_map(|said| said.split_whitespace())
        .collect();
    if words.is_empty() {
        return format!("{OPENING} before the user heard any of your reply]");
    }
    let start = words.len().saturating_sub(QUOTED_WORDS);
    let quoted = words[start..].join(" ").replace('"', "'");
    let lead = if start > 0 { "…" } else { "" };
    format!("{OPENING}; the user heard up to \"{lead}{quoted}\"]")
}

/// A voice turn opened by a note, sent as `{note}\n{words}`.
pub(crate) fn opening(note: &str, words: &str) -> String {
    format!("{note}\n{words}")
}

/// `text` without the note a voice turn opens with, if it opens with one.
pub fn without_note(text: &str) -> &str {
    let (first, rest) = text.split_once('\n').unwrap_or((text, ""));
    if first.starts_with(OPENING) && first.trim_end().ends_with(']') {
        rest
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heard(said: &[&str]) -> Vec<String> {
        said.iter().map(|said| (*said).to_string()).collect()
    }

    #[test]
    fn quotes_only_where_the_reply_stopped() {
        let note = cut_off(&heard(&[
            "DefraDB is an open-source database from Source Network.",
            "It stores JSON-like documents grouped into collections, which you define…",
        ]));
        assert_eq!(
            note,
            "[voice: you were cut off; the user heard up to \"…JSON-like documents grouped into collections, which you define…\"]"
        );
    }

    #[test]
    fn a_short_reply_is_quoted_whole_and_none_heard_says_so() {
        assert_eq!(
            cut_off(&heard(&["Sure."])),
            "[voice: you were cut off; the user heard up to \"Sure.\"]"
        );
        assert_eq!(
            cut_off(&[]),
            "[voice: you were cut off before the user heard any of your reply]"
        );
    }

    #[test]
    fn a_quote_never_closes_the_note_early() {
        assert_eq!(
            cut_off(&heard(&["It said \"hi\"."])),
            "[voice: you were cut off; the user heard up to \"It said 'hi'.\"]"
        );
    }

    #[test]
    fn a_shown_turn_drops_the_note_and_keeps_the_words() {
        let sent = opening(&cut_off(&heard(&["Sure."])), "What about the Rust version?");
        assert_eq!(without_note(&sent), "What about the Rust version?");
        assert_eq!(without_note(&cut_off(&[])), "");
    }

    #[test]
    fn notes_sent_before_this_one_are_dropped_too() {
        let older =
            "[voice: you were cut off; the user heard \"Got it. DefraDB is…\"]\nWhat about Rust?";
        assert_eq!(without_note(older), "What about Rust?");
        let none = "[voice: you were cut off; the user heard none of it]\nOkay.";
        assert_eq!(without_note(none), "Okay.");
    }

    #[test]
    fn only_a_note_is_dropped() {
        for text in [
            "What about Rust?",
            "[voice: on]\nhello",
            "[voice: you were cut off but no bracket\nhi",
            "",
        ] {
            assert_eq!(without_note(text), text);
        }
    }
}
