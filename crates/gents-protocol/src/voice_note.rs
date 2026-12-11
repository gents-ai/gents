//! The note a voice turn opens with: on a conversation's first turn, that the
//! user's words are transcribed speech and the names they may say; once the
//! user cut the agent off, where its reply stopped, so it does not take the
//! rest as heard. It is for the agent only: every transcript shows the turn
//! without it.

/// Every note opens with this marker, and only a line opening with it is a
/// note. It is protocol, never spoken: what the note says past it comes from
/// the voice dictionary's `note_voice`, `note_cut_off` and
/// `note_cut_off_early`, which must start with it.
pub const MARKER: &str = "[voice-note]";

/// A voice turn opened by a note, sent as `{note}\n{words}`.
pub fn opening(note: &str, words: &str) -> String {
    format!("{note}\n{words}")
}

/// `text` without the note a voice turn opens with, if it opens with one.
pub fn without_note(text: &str) -> &str {
    if !text.trim_start().starts_with(MARKER) {
        return text;
    }
    text.split_once('\n').map_or("", |(_, rest)| rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turn_opens_with_its_note_then_the_words() {
        let note = format!("{MARKER} cut off after two words");
        let sent = opening(&note, "What about the Rust version?");
        assert_eq!(
            sent,
            "[voice-note] cut off after two words\nWhat about the Rust version?"
        );
        assert_eq!(without_note(&sent), "What about the Rust version?");
    }

    #[test]
    fn the_marker_alone_is_a_note() {
        assert_eq!(without_note(&opening(MARKER, "Okay.")), "Okay.");
    }

    #[test]
    fn a_note_with_nothing_after_it_leaves_no_words() {
        assert_eq!(
            without_note("[voice-note] cut off before you heard any reply"),
            ""
        );
        assert_eq!(without_note("no note here at all"), "no note here at all");
    }

    #[test]
    fn only_a_note_is_dropped() {
        for text in ["What about Rust?", "a [voice-note] inside a line", ""] {
            assert_eq!(without_note(text), text, "{text:?}");
        }
    }
}
