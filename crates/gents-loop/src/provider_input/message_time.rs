use chrono::{DateTime, SecondsFormat};
use gents_protocol::message::{AssistantContent, Message, UserContent};
use gents_protocol::message_time::{MessageTime, MessageTimeKind, MessageTimeMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    pub created: i64,
    pub elapsed: Option<u64>,
}

pub fn stamp(
    mode: MessageTimeMode,
    kind: MessageTimeKind,
    created: Option<i64>,
    predecessor: Option<i64>,
) -> Option<Stamp> {
    let enabled = match mode {
        MessageTimeMode::None => false,
        MessageTimeMode::User => kind == MessageTimeKind::Operator,
        MessageTimeMode::UserAndTools => {
            matches!(
                kind,
                MessageTimeKind::Operator | MessageTimeKind::Completion
            )
        }
        MessageTimeMode::All => kind != MessageTimeKind::Unknown,
    };
    if !enabled {
        return None;
    }
    created.map(|created| Stamp {
        created,
        elapsed: predecessor
            .and_then(|previous| u64::try_from(i128::from(created) - i128::from(previous)).ok()),
    })
}

pub(crate) fn project_message(
    message: &Message,
    mode: MessageTimeMode,
    time: Option<MessageTime>,
) -> Message {
    let mut projected = message.clone();
    let Some(time) = time else { return projected };
    let Some(stamp) = stamp(mode, time.kind, Some(time.created), time.predecessor) else {
        return projected;
    };
    let Some(created) = DateTime::from_timestamp(stamp.created, 0) else {
        return projected;
    };
    let at = created.to_rfc3339_opts(SecondsFormat::Secs, true);
    match (&mut projected, time.kind) {
        (Message::User { content }, MessageTimeKind::Completion) => {
            let [UserContent::Text(text)] = content.as_mut_slice() else {
                return projected;
            };
            if let Some((header, _)) = text.text.split_once('>') {
                if header.starts_with("<tool-completion ") {
                    let attributes = stamp.elapsed.map_or_else(
                        || format!(" completed_at=\"{at}\""),
                        |elapsed| {
                            format!(" completed_at=\"{at}\" elapsed=\"{}\"", duration(elapsed))
                        },
                    );
                    text.text.insert_str(header.len(), &attributes);
                }
            }
        }
        (Message::User { content }, MessageTimeKind::Operator) => {
            let elapsed = stamp.elapsed.map_or_else(String::new, |elapsed| {
                format!(" · +{} since previous turn", duration(elapsed))
            });
            let header = format!("[at: {at}{elapsed}]\n");
            if let Some(UserContent::Text(text)) = content.first_mut() {
                text.text.insert_str(0, &header);
            } else {
                content.insert(0, UserContent::Text(header.into()));
            }
        }
        (Message::Assistant { content, .. }, MessageTimeKind::Assistant) => {
            if let Some(AssistantContent::Text(text)) = content
                .iter_mut()
                .find(|part| matches!(part, AssistantContent::Text(_)))
            {
                text.text.insert_str(0, &format!("[at: {at}]\n"));
            }
        }
        _ => {}
    }
    projected
}

fn duration(elapsed: u64) -> String {
    let seconds = elapsed % 60;
    let minutes = elapsed / 60;
    if minutes == 0 {
        format!("{seconds}s")
    } else if minutes < 60 {
        format!("{minutes}m{seconds:02}s")
    } else {
        format!("{}h{:02}m{seconds:02}s", minutes / 60, minutes % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_lean_vocab::families::message_time_stamps as model;

    #[test]
    fn policy_matches_lean_in_every_mode_and_message_kind() {
        model::replay::<MessageTimeKind, MessageTimeMode>(|input| {
            stamp(
                input.mode,
                input.kind,
                input.time.created,
                input.time.predecessor,
            )
            .map(|stamp| model::Stamp {
                created: stamp.created,
                elapsed: stamp.elapsed,
            })
        });
    }
}
