use gents_protocol::message::{Message, UserContent};

use crate::loop_stream::TaggedMessage;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserMessage<Id> {
    pub id: Id,
    pub tokens: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptMessage<Id> {
    pub id: Id,
    pub tokens: usize,
    pub cut: bool,
}

/// Modelled by `Compaction.KeptUserMessages.keptUserMessages`.
pub fn kept_user_messages<Id>(cap: usize, messages: &[UserMessage<Id>]) -> Vec<KeptMessage<Id>>
where
    Id: Clone,
{
    let mut kept = Vec::new();
    let mut remaining = cap;
    // The walk reads newest first so the budget runs out at the oldest message.
    for message in messages.iter().rev() {
        if message.tokens == 0 {
            kept.push(KeptMessage {
                id: message.id.clone(),
                tokens: 0,
                cut: false,
            });
        } else if message.tokens <= remaining {
            kept.push(KeptMessage {
                id: message.id.clone(),
                tokens: message.tokens,
                cut: false,
            });
            remaining -= message.tokens;
        } else if remaining > 0 {
            kept.push(KeptMessage {
                id: message.id.clone(),
                tokens: remaining,
                cut: true,
            });
            break;
        } else {
            break;
        }
    }
    kept.reverse();
    kept
}

#[derive(Debug, Clone, Default)]
pub struct KeptRows {
    pub rows: Vec<TaggedMessage>,
    pub tokens: usize,
}

pub fn kept_user_rows<F, E>(cap: usize, rows: &[TaggedMessage], tokens_of: F) -> Result<KeptRows, E>
where
    F: Fn(&Message) -> Result<usize, E>,
{
    let mut candidates = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        if row.user_request_doc_id.is_none() || !matches!(row.message, Message::User { .. }) {
            continue;
        }
        candidates.push(UserMessage {
            id: index,
            tokens: tokens_of(&row.message)?,
        });
    }
    let mut kept = KeptRows::default();
    for entry in kept_user_messages(cap, &candidates) {
        let row = &rows[entry.id];
        let message = if entry.cut {
            match shortened_message(row, entry.tokens, &tokens_of)? {
                Some(message) => message,
                None => continue,
            }
        } else {
            row.message.clone()
        };
        kept.tokens += tokens_of(&message)?;
        kept.rows.push(TaggedMessage {
            message,
            ..row.clone()
        });
    }
    Ok(kept)
}

fn shortened_message<F, E>(
    row: &TaggedMessage,
    allowed: usize,
    tokens_of: &F,
) -> Result<Option<Message>, E>
where
    F: Fn(&Message) -> Result<usize, E>,
{
    let joined = user_text(&row.message);
    let fitted = |boundary: usize| Message::User {
        content: vec![UserContent::text(format!(
            "{}\n[message shortened]",
            &joined[..boundary]
        ))],
    };
    if tokens_of(&fitted(0))? > allowed {
        return Ok(None);
    }
    let mut boundaries: Vec<usize> = joined.char_indices().map(|(index, _)| index).collect();
    boundaries.push(joined.len());
    let mut low = 0usize;
    let mut high = boundaries.len() - 1;
    let mut best = 0usize;
    while low <= high {
        let mid = low + (high - low) / 2;
        if tokens_of(&fitted(boundaries[mid]))? <= allowed {
            best = mid;
            low = mid + 1;
        } else if mid == 0 {
            break;
        } else {
            high = mid - 1;
        }
    }
    Ok(Some(fitted(boundaries[best])))
}

fn user_text(message: &Message) -> String {
    let Message::User { content } = message else {
        return String::new();
    };
    content
        .iter()
        .filter_map(|item| match item {
            UserContent::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}
