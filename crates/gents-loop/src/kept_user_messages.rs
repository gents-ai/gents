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
