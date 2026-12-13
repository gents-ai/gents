//! The conversation's decisions, owned by the Lean model `Voice`
//! (`crates/gents/proofs/Proofs/Clients/Voice.lean`).

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Playback {
    Silent,
    Playing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Run {
    Brief,
    Confirmed,
}

pub fn user_speaks(playback: Playback, run: Run) -> bool {
    match (playback, run) {
        (Playback::Silent, _) => true,
        (Playback::Playing, Run::Brief) => false,
        (Playback::Playing, Run::Confirmed) => true,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pause {
    Short,
    Quick,
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ending {
    Unknown,
    Open,
    Closed,
}

/// A transcript ending in one of these trails off, however it is punctuated:
/// transcription closes nearly every pause with a period.
/// Lean: `Voice.trailingWords`.
const TRAILING: &[&str] = &[
    "and", "or", "but", "because", "um", "uh", "like", "the", "a", "an", "to", "of", "with", "if",
    "then", "maybe", "that", "which", "i", "i'm", "we", "my", "your", "is", "are", "was", "for",
    "just",
];

/// Whether `text` stops mid-thought: on a trailing word, an ellipsis, a comma
/// or a dash. Lean: `Voice.trailsOff`.
fn trails_off(text: &str) -> bool {
    let text = text.trim_end();
    if text.ends_with("...") || text.ends_with(['\u{2026}', ',', '-', '\u{2014}']) {
        return true;
    }
    words(text)
        .last()
        .is_some_and(|word| TRAILING.contains(&word.as_str()))
}

/// How a returned transcript ends for `turn_ends`. Lean: `Voice.endingOf`.
pub fn ending_of(text: &str) -> Ending {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        Ending::Closed
    } else if trails_off(trimmed) {
        Ending::Open
    } else {
        match trimmed.chars().last() {
            Some('.' | '?' | '!') => Ending::Closed,
            _ => Ending::Open,
        }
    }
}

pub fn turn_ends(pause: Pause, ending: Ending) -> bool {
    match (pause, ending) {
        (Pause::Short, _) => false,
        (Pause::Quick, Ending::Closed) => true,
        (Pause::Quick, _) => false,
        (Pause::Full, _) => true,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Listening,
    Hearing,
    Thinking,
    Speaking,
    Asking,
    Answering,
    Interjecting,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    Speech,
    Words,
    Noise,
    Sentence,
    Done,
    Approval,
    Question,
    Understood,
    Misheard,
    Settled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Pause,
    Hush,
    Interrupt,
    Send,
    Answer,
    Say,
    Ask,
    Hold,
    Release,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transition {
    pub phase: Phase,
    pub actions: &'static [Action],
}

pub fn step(phase: Phase, event: Event) -> Transition {
    use Action::*;
    use Event as E;
    use Phase as P;
    let (phase, actions): (Phase, &'static [Action]) = match (phase, event) {
        (P::Listening, E::Speech) => (P::Hearing, &[]),
        (P::Hearing, E::Words) => (P::Thinking, &[Send]),
        (P::Hearing, E::Noise) => (P::Listening, &[]),
        (P::Thinking, E::Speech) => (P::Interjecting, &[]),
        (P::Thinking, E::Sentence) => (P::Speaking, &[Say]),
        (P::Thinking, E::Done) => (P::Listening, &[]),
        (P::Thinking, E::Approval) => (P::Thinking, &[Ask]),
        (P::Thinking, E::Question) => (P::Asking, &[]),
        (P::Speaking, E::Speech) => (P::Interjecting, &[Pause]),
        (P::Speaking, E::Sentence) => (P::Speaking, &[Say]),
        (P::Speaking, E::Done) => (P::Listening, &[]),
        (P::Speaking, E::Approval) => (P::Speaking, &[Ask]),
        (P::Speaking, E::Question) => (P::Asking, &[]),
        (P::Asking, E::Speech) => (P::Answering, &[Hush]),
        (P::Asking, E::Settled) => (P::Thinking, &[Hush]),
        (P::Answering, E::Words) => (P::Answering, &[Answer]),
        (P::Answering, E::Noise) => (P::Asking, &[Ask]),
        (P::Answering, E::Understood) => (P::Thinking, &[]),
        (P::Answering, E::Misheard) => (P::Asking, &[Ask]),
        (P::Answering, E::Settled) => (P::Thinking, &[]),
        (P::Interjecting, E::Words) => (P::Thinking, &[Hush, Interrupt, Send]),
        (P::Interjecting, E::Noise) => (P::Thinking, &[Release]),
        (P::Interjecting, E::Sentence) => (P::Interjecting, &[Hold]),
        (phase, _) => (phase, &[]),
    };
    Transition { phase, actions }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Yes,
    No,
    Other,
}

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

/// ASCII letters lowered, `’` read as `'`, and anything but letters, digits,
/// `'` and non-ASCII word characters splitting words.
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

fn mentions(words: &[String], phrase: &[String]) -> bool {
    !phrase.is_empty() && words.windows(phrase.len()).any(|window| window == phrase)
}

fn longest<'a>(
    phrases: &'a [(Vec<String>, bool)],
    words: &[String],
) -> Option<&'a (Vec<String>, bool)> {
    phrases.iter().fold(None, |best, candidate| {
        let (phrase, _) = candidate;
        if phrase.is_empty() || !words.starts_with(phrase) {
            return best;
        }
        match best {
            Some((chosen, _)) if phrase.len() <= chosen.len() => best,
            _ => Some(candidate),
        }
    })
}

/// Any `no` phrase makes the reply a no; it is a yes only when `yes` and
/// `filler` phrases, longest first, cover every word and a `yes` phrase is
/// among them.
pub fn understand(text: &str, yes: &[String], no: &[String], fillers: &[String]) -> Answer {
    let heard = words(text);
    if heard.is_empty() {
        return Answer::Other;
    }
    if no.iter().any(|phrase| mentions(&heard, &words(phrase))) {
        return Answer::No;
    }
    let phrases: Vec<(Vec<String>, bool)> = yes
        .iter()
        .map(|phrase| (words(phrase), true))
        .chain(fillers.iter().map(|phrase| (words(phrase), false)))
        .collect();
    let mut rest = heard.as_slice();
    let mut consent = false;
    while !rest.is_empty() {
        let Some((phrase, strong)) = longest(&phrases, rest) else {
            return Answer::Other;
        };
        consent |= strong;
        rest = &rest[phrase.len()..];
    }
    if consent {
        Answer::Yes
    } else {
        Answer::Other
    }
}

#[cfg(test)]
mod tests {
    use gents_lean_vocab::families;

    use super::*;

    #[test]
    fn the_echo_gate_matches_the_lean_model() {
        families::voice_user_speaks::replay::<Playback, Run>(|input| {
            user_speaks(input.playback, input.run)
        });
    }

    #[test]
    fn turn_ends_match_the_lean_model() {
        families::voice_turn_ends::replay::<Ending, Pause>(|input| {
            turn_ends(input.pause, input.ending)
        });
    }

    #[test]
    fn transitions_match_the_lean_model() {
        families::voice_step::replay::<Action, Event, Phase>(|input| {
            let transition = step(input.phase, input.event);
            families::voice_step::Transition {
                phase: transition.phase,
                actions: transition.actions.to_vec(),
            }
        });
    }

    #[test]
    fn approval_answers_match_the_lean_model() {
        families::voice_contracts_answers::replay::<Answer>(|reply| {
            understand(&reply.text, &reply.yes, &reply.no, &reply.fillers)
        });
    }

    #[test]
    fn transcript_endings_match_the_lean_model() {
        families::voice_contracts_endings::replay::<Ending>(|text| ending_of(text));
    }
}
