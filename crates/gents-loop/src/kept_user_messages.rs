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

#[cfg(test)]
mod tests {
    use super::*;

    fn characters(message: &Message) -> Result<usize, std::convert::Infallible> {
        Ok(user_text(message).chars().count())
    }

    fn row(text: &str, request: Option<&str>) -> TaggedMessage {
        let mut row = TaggedMessage::unassociated(Message::user(text));
        row.user_request_doc_id = request.map(str::to_owned);
        row
    }

    #[test]
    fn the_kept_selection_follows_the_lean_model() {
        use gents_lean_vocab::families::compaction_kept_messages_kept_user_messages as family;
        family::replay(|input| {
            let messages = input
                .messages
                .iter()
                .map(|message| UserMessage {
                    id: message.id,
                    tokens: message.tokens as usize,
                })
                .collect::<Vec<_>>();
            kept_user_messages(input.cap as usize, &messages)
                .into_iter()
                .map(|kept| family::KeptOutput {
                    id: kept.id,
                    tokens: kept.tokens as u64,
                    cut: kept.cut,
                })
                .collect::<Vec<_>>()
        });
    }

    #[test]
    fn a_shortened_message_keeps_its_beginning_and_fills_the_room() {
        let long = "ä".repeat(200);
        let rows = [row(&long, Some("old")), row("newest", Some("new"))];
        let kept = kept_user_rows(100, &rows, characters).unwrap();
        assert_eq!(kept.tokens, 100);
        assert_eq!(kept.rows.len(), 2);
        assert_eq!(kept.rows[1], rows[1]);
        let text = user_text(&kept.rows[0].message);
        let beginning = text.strip_suffix("\n[message shortened]").unwrap();
        assert!(!beginning.is_empty() && long.starts_with(beginning));
        assert_eq!(kept.rows[0].user_request_doc_id.as_deref(), Some("old"));
    }

    #[test]
    fn a_message_without_room_for_its_marker_is_left_out() {
        let rows = [
            row(&"a".repeat(50), Some("old")),
            row("newest", Some("new")),
        ];
        let kept = kept_user_rows(10, &rows, characters).unwrap();
        assert_eq!(kept.rows, [rows[1].clone()]);
    }

    #[test]
    fn only_rows_a_user_wrote_are_kept() {
        let rows = [row("reminder", None), row("written", Some("request"))];
        let kept = kept_user_rows(100, &rows, characters).unwrap();
        assert_eq!(kept.rows, [rows[1].clone()]);
    }
}
