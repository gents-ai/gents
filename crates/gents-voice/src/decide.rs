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
    /// The reply's chunk reached its bound and more of it is still coming.
    Rest,
    /// The user asked for the kept rest of the reply.
    Resume,
    /// The answer was not about the offer: it is a new user turn.
    #[serde(rename = "new_turn")]
    NewTurn,
    /// A typed turn was already submitted for this conversation.
    #[serde(rename = "typed_turn")]
    TypedTurn,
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
    /// Say the chunk was long and ask whether to hear the rest; the rest is kept.
    Offer,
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
        (P::Thinking, E::Rest) => (P::Thinking, &[Offer]),
        (P::Thinking, E::Question) => (P::Asking, &[]),
        (P::Speaking, E::Speech) => (P::Interjecting, &[Pause]),
        (P::Speaking, E::Sentence) => (P::Speaking, &[Say]),
        (P::Speaking, E::Done) => (P::Listening, &[]),
        (P::Speaking, E::Approval) => (P::Speaking, &[Ask]),
        (P::Speaking, E::Rest) => (P::Speaking, &[Offer]),
        (P::Speaking, E::Question) => (P::Asking, &[]),
        (P::Asking, E::Approval) => (P::Thinking, &[Hush, Ask]),
        (P::Asking, E::Speech) => (P::Answering, &[Hush]),
        (P::Asking, E::Settled) => (P::Thinking, &[Hush]),
        (P::Asking, E::Done) => (P::Thinking, &[]),
        (P::Answering, E::Words) => (P::Answering, &[Answer]),
        (P::Answering, E::Noise) => (P::Asking, &[Ask]),
        (P::Answering, E::Understood) => (P::Thinking, &[]),
        (P::Answering, E::Resume) => (P::Speaking, &[Say]),
        (P::Answering, E::NewTurn) => (P::Thinking, &[Interrupt, Send]),
        (P::Answering, E::Approval) => (P::Thinking, &[Hush, Ask]),
        (P::Answering, E::Rest) => (P::Thinking, &[Offer]),
        (P::Answering, E::Misheard) => (P::Asking, &[Ask]),
        (P::Answering, E::Settled) => (P::Thinking, &[]),
        (P::Interjecting, E::Words) => (P::Thinking, &[Hush, Interrupt, Send]),
        (P::Interjecting, E::Noise) => (P::Thinking, &[Release]),
        (P::Interjecting, E::Sentence) => (P::Interjecting, &[Hold]),
        (P::Listening, E::TypedTurn) => (P::Thinking, &[]),
        (P::Hearing, E::TypedTurn) => (P::Thinking, &[]),
        (P::Thinking, E::TypedTurn) => (P::Thinking, &[Hush, Interrupt]),
        (P::Speaking, E::TypedTurn) => (P::Thinking, &[Hush, Interrupt]),
        (P::Asking, E::TypedTurn) => (P::Thinking, &[Hush, Interrupt]),
        (P::Answering, E::TypedTurn) => (P::Thinking, &[Hush, Interrupt]),
        (P::Interjecting, E::TypedTurn) => (P::Thinking, &[Hush, Interrupt]),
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

/// The words a transcript is matched by, as the dictionary's phrase keys are.
pub use gents_documents::words;

pub use gents_documents::mentions;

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

/// What a spoken reply answers, by what was asked. Only a rest phrase asks for
/// the kept sentences, and only at the rest offer; at an approval the same
/// words are not an answer the grammar knows, so the approval is asked again
/// rather than approved on words the user never meant as consent. Lean
/// `Voice.asked`.
pub fn asked(
    ask: Ask,
    text: &str,
    yes: &[String],
    no: &[String],
    fillers: &[String],
    rest: &[String],
) -> Answer {
    match ask {
        Ask::Approval => understand(text, yes, no, fillers),
        Ask::Rest => {
            let heard = words(text);
            if no.iter().any(|phrase| mentions(&heard, &words(phrase))) {
                Answer::No
            } else if rest.iter().any(|phrase| mentions(&heard, &words(phrase))) {
                Answer::Yes
            } else {
                understand(text, yes, no, fillers)
            }
        }
    }
}

/// What the conversation last asked the user, which their next words answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ask {
    /// A tool approval: yes allows it once, no denies it.
    Approval,
    /// Whether to hear the rest of a chunk that reached its bound.
    Rest,
}

/// What an understood answer does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// The verdict answers the tool approval; the reply carries on.
    Answered,
    /// The answer was neither yes nor no: ask the approval again.
    Reask,
    /// The user asked for the rest: say what was kept.
    Rest,
    /// Anything else is a new user turn; the kept rest is dropped.
    Send,
}

/// What an answer does, by what was asked. Lean `Voice.answered`.
pub fn answered(asked: Ask, verdict: Answer) -> Outcome {
    match (asked, verdict) {
        (Ask::Approval, Answer::Yes | Answer::No) => Outcome::Answered,
        (Ask::Approval, Answer::Other) => Outcome::Reask,
        (Ask::Rest, Answer::Yes) => Outcome::Rest,
        (Ask::Rest, Answer::No | Answer::Other) => Outcome::Send,
    }
}

/// Whether a chunk long enough to offer the rest still has more to say. A
/// bound of zero never offers, so it keeps nothing. Lean `Voice.restPending`.
pub fn rest_pending(spoken: u64, bound: u64, more: bool) -> bool {
    more && bound > 0 && spoken >= bound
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
    fn answers_at_an_ask_follow_the_lean_model() {
        families::voice_answered::replay(|input| answered(input.ask, input.answer));
    }

    #[test]
    fn the_rest_offer_follows_the_lean_model() {
        families::voice_contracts_rest::replay(|input| {
            rest_pending(input.spoken, input.bound, input.more)
        });
    }

    #[test]
    fn a_rest_phrase_asks_for_the_kept_rest_at_the_offer_only() {
        families::voice_contracts_asked_rests::replay::<Answer>(|reply| {
            asked(
                Ask::Rest,
                &reply.text,
                &reply.yes,
                &reply.no,
                &reply.fillers,
                &reply.rest,
            )
        });
    }

    #[test]
    fn a_rest_phrase_is_no_answer_to_a_tool_approval() {
        families::voice_contracts_asked_approvals::replay::<Answer>(|reply| {
            asked(
                Ask::Approval,
                &reply.text,
                &reply.yes,
                &reply.no,
                &reply.fillers,
                &reply.rest,
            )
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
