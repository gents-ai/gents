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

/// Modelled by `Compaction.KeptCheckpoint.checkpointCap`.
pub fn checkpoint_cap(closes_loop: bool, digest: bool, room: usize) -> usize {
    if closes_loop || digest {
        0
    } else {
        room
    }
}

#[derive(Debug, Clone, Default)]
pub struct KeptRows {
    pub rows: Vec<TaggedMessage>,
    pub tokens: usize,
}

pub fn kept_user_rows<F, E>(cap: usize, rows: &[TaggedMessage], tokens_of: F) -> Result<KeptRows, E>
where
    F: Fn(&TaggedMessage) -> Result<usize, E>,
{
    let mut candidates = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        if row.user_request_doc_id.is_none() || !matches!(row.message, Message::User { .. }) {
            continue;
        }
        candidates.push(UserMessage {
            id: index,
            tokens: tokens_of(row)?,
        });
    }
    let mut kept = KeptRows::default();
    for entry in kept_user_messages(cap, &candidates) {
        let row = if entry.cut {
            match shortened(&rows[entry.id], entry.tokens, &tokens_of)? {
                Some(row) => row,
                None => continue,
            }
        } else {
            rows[entry.id].clone()
        };
        kept.tokens += tokens_of(&row)?;
        kept.rows.push(row);
    }
    Ok(kept)
}

/// `None` when none of its text fits: a bare marker tells the model nothing.
fn shortened<F, E>(
    row: &TaggedMessage,
    allowed: usize,
    tokens_of: &F,
) -> Result<Option<TaggedMessage>, E>
where
    F: Fn(&TaggedMessage) -> Result<usize, E>,
{
    let joined = user_text(&row.message);
    let fitted = |boundary: usize| TaggedMessage {
        message: Message::user(format!("{}\n[message shortened]", &joined[..boundary])),
        ..row.clone()
    };
    let boundaries = joined
        .char_indices()
        .map(|(index, character)| index + character.len_utf8())
        .collect::<Vec<_>>();
    let (mut fitting, mut above) = (0, boundaries.len());
    while fitting < above {
        let middle = fitting + (above - fitting) / 2;
        if tokens_of(&fitted(boundaries[middle]))? <= allowed {
            fitting = middle + 1;
        } else {
            above = middle;
        }
    }
    Ok(fitting.checked_sub(1).map(|last| fitted(boundaries[last])))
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

    fn characters(row: &TaggedMessage) -> Result<usize, std::convert::Infallible> {
        Ok(user_text(&row.message).chars().count())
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
    fn the_checkpoint_cap_follows_the_lean_model() {
        gents_lean_vocab::families::compaction_kept_messages_checkpoint_cap::replay(|input| {
            checkpoint_cap(input.closes_loop, input.digest, input.room as usize) as u64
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
    fn a_message_without_text_is_never_reduced_to_a_marker() {
        let rows = [row("", Some("image"))];
        let kept = kept_user_rows(100, &rows, |_| Ok::<_, std::convert::Infallible>(101)).unwrap();
        assert!(kept.rows.is_empty());
        let kept = kept_user_rows(100, &rows, |row| {
            Ok::<_, std::convert::Infallible>(if user_text(&row.message).is_empty() {
                500
            } else {
                20
            })
        })
        .unwrap();
        assert!(kept.rows.is_empty());
    }

    #[test]
    fn only_rows_a_user_wrote_are_kept() {
        let rows = [row("reminder", None), row("written", Some("request"))];
        let kept = kept_user_rows(100, &rows, characters).unwrap();
        assert_eq!(kept.rows, [rows[1].clone()]);
    }
}
