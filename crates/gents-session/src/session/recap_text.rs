use gents_protocol::message::{AssistantContent, Message, UserContent};

use super::SequencedMessage;

pub const GENERATION_PREAMBLE: &str = "You write the short status line shown under a coding-agent session. Reply with 1 to 3 plain sentences, at most 400 characters, saying where the session stands: what is done, and what happens next or what the user needs to decide or provide. Speak plainly: no commit hashes, file paths, code, markdown, lists or greeting. Use the previous status only for continuity and correct it where the conversation has moved on. Never call tools. Never explain.";

/// Canonical messages read behind the newest one; tool traffic dominates a turn.
pub const HISTORY_WINDOW: u32 = 60;
pub const MAX_CHARACTERS: usize = 600;
const MAX_TURNS: usize = 8;
const TURN_HEAD_CHARACTERS: usize = 700;
const TURN_TAIL_CHARACTERS: usize = 800;
const EXCERPT_CHARACTERS: usize = 6_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Speaker {
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecapTurn {
    pub speaker: Speaker,
    pub text: String,
}

fn clip(text: &str) -> String {
    let characters = text.chars().count();
    if characters <= TURN_HEAD_CHARACTERS + TURN_TAIL_CHARACTERS {
        return text.to_owned();
    }
    let head: String = text.chars().take(TURN_HEAD_CHARACTERS).collect();
    let tail: String = text
        .chars()
        .skip(characters - TURN_TAIL_CHARACTERS)
        .collect();
    format!("{head} … {tail}")
}

fn visible_text(message: &Message) -> Option<(Speaker, String)> {
    let (speaker, parts): (_, Vec<&str>) = match message {
        Message::User { content } => (
            Speaker::User,
            content
                .iter()
                .filter_map(|part| match part {
                    UserContent::Text(text) => Some(text.text.as_str()),
                    _ => None,
                })
                .collect(),
        ),
        Message::Assistant { content, .. } => (
            Speaker::Assistant,
            content
                .iter()
                .filter_map(|part| match part {
                    AssistantContent::Text(text) => Some(text.text.as_str()),
                    _ => None,
                })
                .collect(),
        ),
        Message::System { .. } => return None,
    };
    let text = parts.join("\n");
    let text = match speaker {
        Speaker::User => gents_protocol::voice_note::without_note(&text),
        Speaker::Assistant => text.as_str(),
    }
    .trim();
    (!text.is_empty()).then(|| (speaker, text.to_owned()))
}

/// The newest conversation turns a person would read, oldest first: user and
/// assistant prose only, never runtime context, background notices or tool traffic.
pub fn recap_turns(messages: &[SequencedMessage]) -> Vec<RecapTurn> {
    let mut budget = EXCERPT_CHARACTERS;
    let mut turns = Vec::new();
    for message in messages.iter().rev() {
        if message.is_runtime_context || message.completion_notice.is_some() {
            continue;
        }
        let Some((speaker, text)) = visible_text(&message.message) else {
            continue;
        };
        let text = clip(&text);
        let cost = text.chars().count();
        if !turns.is_empty() && (turns.len() == MAX_TURNS || cost > budget) {
            break;
        }
        budget = budget.saturating_sub(cost);
        turns.push(RecapTurn { speaker, text });
    }
    turns.reverse();
    turns
}

pub fn generation_prompt(previous: Option<&str>, turns: &[RecapTurn]) -> String {
    let conversation = turns
        .iter()
        .map(|turn| {
            let speaker = match turn.speaker {
                Speaker::User => "User",
                Speaker::Assistant => "Assistant",
            };
            format!("{speaker}: {}", turn.text)
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    format!(
        "Previous status:\n{}\n\nRecent conversation, oldest first:\n{conversation}\n\nWrite the new status.",
        previous.unwrap_or("none")
    )
}

/// One bounded plain paragraph, or nothing when the model returned no usable text.
pub fn generated_recap(raw: &str) -> Option<String> {
    if gents_loop::openai_chat_wire::is_control_markup(raw) {
        return None;
    }
    let text = raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(['\'', '"', '`'])
        .trim()
        .to_owned();
    if text.is_empty() {
        return None;
    }
    if text.chars().count() <= MAX_CHARACTERS {
        return Some(text);
    }
    let bounded: String = text.chars().take(MAX_CHARACTERS).collect();
    Some(match bounded.rfind(['.', '!', '?']) {
        Some(end) if bounded[..end].chars().count() > MAX_CHARACTERS / 3 => {
            bounded[..=end].to_owned()
        }
        _ => bounded.trim_end().to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sequenced(message: Message) -> SequencedMessage {
        SequencedMessage {
            completion_notice: None,
            held: None,
            document_id: "doc".into(),
            provider_source: None,
            canonical_header_doc_id: None,
            request_doc_id: None,
            is_runtime_context: false,
            block_indices: Vec::new(),
            sequence: 1,
            message,
            user_request_doc_id: None,
        }
    }

    #[test]
    fn turns_keep_only_conversation_prose_oldest_first() {
        let mut context = sequenced(Message::user("<context>workspace</context>"));
        context.is_runtime_context = true;
        let tool_only = Message::User {
            content: vec![UserContent::tool_result("call", Vec::new())],
        };
        let calling = Message::Assistant {
            id: None,
            request_id: None,
            content: vec![
                AssistantContent::Reasoning(gents_protocol::message::Reasoning::new("private")),
                AssistantContent::text("Reading the file."),
            ],
        };
        let turns = recap_turns(&[
            context,
            sequenced(Message::user("Fix the parser.")),
            sequenced(calling),
            sequenced(tool_only),
            sequenced(Message::assistant("The parser is fixed.")),
        ]);
        assert_eq!(
            turns,
            vec![
                RecapTurn {
                    speaker: Speaker::User,
                    text: "Fix the parser.".into()
                },
                RecapTurn {
                    speaker: Speaker::Assistant,
                    text: "Reading the file.".into()
                },
                RecapTurn {
                    speaker: Speaker::Assistant,
                    text: "The parser is fixed.".into()
                },
            ]
        );
    }

    #[test]
    fn long_excerpts_keep_the_newest_turns_within_the_budget() {
        let messages: Vec<_> = (0..20)
            .map(|index| sequenced(Message::assistant(format!("{index}{}", "x".repeat(2_000)))))
            .collect();
        let turns = recap_turns(&messages);
        assert!(turns.len() <= MAX_TURNS);
        assert!(turns.last().unwrap().text.starts_with("19"));
        assert!(turns.iter().all(|turn| turn.text.chars().count() < 1_600));
    }

    #[test]
    fn generated_recaps_are_one_bounded_paragraph() {
        assert_eq!(
            generated_recap("\"The fix landed.\n\n  Next, review it.\"").as_deref(),
            Some("The fix landed. Next, review it.")
        );
        assert_eq!(generated_recap(" \n "), None);
        let long = format!("{} Tail without end", "Done and dusted. ".repeat(60));
        let bounded = generated_recap(&long).unwrap();
        assert!(bounded.chars().count() <= MAX_CHARACTERS);
        assert!(bounded.ends_with('.'));
    }

    #[test]
    fn prompt_carries_the_previous_status_and_the_conversation() {
        let prompt = generation_prompt(
            Some("Old status."),
            &[RecapTurn {
                speaker: Speaker::User,
                text: "Ship it".into(),
            }],
        );
        assert!(prompt.contains("Previous status:\nOld status."));
        assert!(prompt.contains("User: Ship it"));
        assert!(generation_prompt(None, &[]).contains("Previous status:\nnone"));
    }
}
