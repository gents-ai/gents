use gents_protocol::authored_submission::AuthoredSubmission;
use serde::{Deserialize, Serialize};

use super::store::{ClientJournalError, ClientJournalStore, JournalState};

#[derive(Debug, thiserror::Error)]
pub enum OutboxError {
    #[error(transparent)]
    Store(#[from] ClientJournalError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("the authored submission is bound to different input, client or runtime")]
    Binding,
    #[error("the client outbox contains an invalid record")]
    Record,
    #[error("the client outbox sequence is exhausted")]
    SequenceExhausted,
    #[error("This was taken back before it was sent.")]
    Withdrawn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reservation {
    Insert,
    Retained,
    Refused,
    Withdrawn,
}

pub fn reserve_decision(
    local_signer: bool,
    valid: bool,
    exists: bool,
    same: bool,
    taken_back: bool,
) -> Reservation {
    if !local_signer || !valid {
        Reservation::Refused
    } else if taken_back {
        Reservation::Withdrawn
    } else if !exists {
        Reservation::Insert
    } else if same {
        Reservation::Retained
    } else {
        Reservation::Refused
    }
}

pub fn prepare_decision(binding: bool, pending: bool, exists: bool, same: bool) -> Reservation {
    if !binding {
        Reservation::Refused
    } else if !pending {
        Reservation::Retained
    } else if !exists {
        Reservation::Insert
    } else if same {
        Reservation::Retained
    } else {
        Reservation::Refused
    }
}

pub fn acknowledges(binding: bool, runtime_confirmed: bool) -> bool {
    binding && runtime_confirmed
}

pub fn requires_retained_chat_binding(ordinary: bool, local_binding: bool) -> bool {
    ordinary && local_binding
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Withdrawal {
    Withdrawn,
    InDoubt,
    Delivered,
    Refused,
}

pub fn withdraw_decision(
    binding: bool,
    exists: bool,
    pending: bool,
    taken_back: bool,
    sent: bool,
) -> Withdrawal {
    if !binding {
        Withdrawal::Refused
    } else if taken_back {
        if sent {
            Withdrawal::InDoubt
        } else {
            Withdrawal::Withdrawn
        }
    } else if exists && !pending {
        Withdrawal::Delivered
    } else if sent {
        Withdrawal::InDoubt
    } else {
        Withdrawal::Withdrawn
    }
}

#[derive(Debug, Clone)]
pub struct SavedSend {
    pub id: String,
    pub has_files: bool,
}

pub fn select<'a>(
    pending: &'a [SavedSend],
    takes_files: Option<bool>,
    steer: Option<&str>,
) -> Option<&'a str> {
    let mut ready = pending
        .iter()
        .filter(|send| takes_files == Some(true) || !send.has_files)
        .map(|send| send.id.as_str());
    match steer {
        None => ready.next(),
        Some(id) => ready.find(|ready| *ready == id),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Record {
    pub submission_id: String,
    pub client_did: String,
    pub node_did: String,
    pub ordinal: i64,
    pub digest: String,
    pub pending: bool,
    pub payload: Option<String>,
    pub prepared: Option<String>,
    pub withdrawn: Option<Withdrawal>,
}

impl Record {
    pub fn authored(&self) -> Result<AuthoredSubmission, OutboxError> {
        let payload = self.payload.as_deref().ok_or(OutboxError::Record)?;
        if blake3::hash(payload.as_bytes()).to_hex().as_str() != self.digest {
            return Err(OutboxError::Binding);
        }
        let authored: AuthoredSubmission = serde_json::from_str(payload)?;
        if authored.submission_id() != Some(self.submission_id.as_str())
            || authored.node_did() != self.node_did
        {
            return Err(OutboxError::Binding);
        }
        Ok(authored)
    }

    /// An unreadable record has none: its own delivery reports it.
    pub fn has_files(&self) -> bool {
        self.authored()
            .is_ok_and(|authored| !authored.input().attachments.is_empty())
    }
}

fn find_index(state: &JournalState, client: &str, node: &str, id: &str) -> Option<usize> {
    state.authored.iter().position(|record| {
        record.client_did == client && record.node_did == node && record.submission_id == id
    })
}

fn allocate(state: &mut JournalState, node: &str) -> Result<i64, OutboxError> {
    if let Some(next_ordinal) = state.sequences.get_mut(node) {
        let current = *next_ordinal;
        let next = current
            .checked_add(1)
            .filter(|next| *next > 0)
            .ok_or(OutboxError::SequenceExhausted)?;
        *next_ordinal = next;
        Ok(current)
    } else {
        state.sequences.insert(node.to_owned(), 1);
        Ok(0)
    }
}

/// Canonical JSON encoding and BLAKE3 digest of an authored submission, used
/// both when reserving an outbox record and when validating an ordinary replay
/// against a retained (including already-acknowledged) reservation.
pub fn canonical_payload_and_digest(
    authored: &AuthoredSubmission,
) -> Result<(String, String), OutboxError> {
    let mut value = serde_json::to_value(authored)?;
    value.sort_all_objects();
    let payload = serde_json::to_string(&value)?;
    let digest = blake3::hash(payload.as_bytes()).to_hex().to_string();
    Ok((payload, digest))
}

pub fn canonical_digest(authored: &AuthoredSubmission) -> Result<String, OutboxError> {
    canonical_payload_and_digest(authored).map(|(_, digest)| digest)
}

pub async fn reserve(
    store: &ClientJournalStore,
    client: &str,
    authored: &AuthoredSubmission,
) -> Result<Record, OutboxError> {
    let id = authored
        .submission_id()
        .filter(|id| !id.is_empty())
        .ok_or(OutboxError::Binding)?;
    let runtime = authored.node_did();
    let valid = !runtime.is_empty()
        && authored
            .session_id()
            .is_some_and(|session| !session.is_empty());
    let local_signer = store.client_did() == client && !client.is_empty();
    let (payload, digest) = canonical_payload_and_digest(authored)?;
    store
        .transact(|state| {
            let existing =
                find_index(state, client, runtime, id).map(|index| &state.authored[index]);
            let same = existing.is_some_and(|record| record.digest == digest);
            let taken_back = existing.is_some_and(|record| record.withdrawn.is_some());
            match reserve_decision(local_signer, valid, existing.is_some(), same, taken_back) {
                Reservation::Refused => Err(OutboxError::Binding),
                Reservation::Withdrawn => Err(OutboxError::Withdrawn),
                Reservation::Retained => Ok((false, existing.cloned().ok_or(OutboxError::Record)?)),
                Reservation::Insert => {
                    let ordinal = allocate(state, runtime)?;
                    let record = Record {
                        submission_id: id.to_owned(),
                        client_did: client.to_owned(),
                        node_did: runtime.to_owned(),
                        ordinal,
                        digest,
                        pending: true,
                        payload: Some(payload),
                        prepared: None,
                        withdrawn: None,
                    };
                    state.authored.push(record.clone());
                    Ok((true, record))
                }
            }
        })
        .await
}

pub async fn pending(
    store: &ClientJournalStore,
    client: &str,
    runtime: &str,
) -> Result<Vec<Record>, OutboxError> {
    if store.client_did() != client || client.is_empty() {
        return Err(OutboxError::Binding);
    }
    let mut records = store
        .read(|state| {
            state
                .authored
                .iter()
                .filter(|record| {
                    record.client_did == client && record.node_did == runtime && record.pending
                })
                .cloned()
                .collect::<Vec<_>>()
        })
        .await?;
    records.sort_by_key(|record| record.ordinal);
    Ok(records)
}

pub async fn prepare(
    store: &ClientJournalStore,
    proposal: &Record,
    prepared: &str,
) -> Result<Record, OutboxError> {
    let store_client = store.client_did();
    store
        .transact(|state| {
            let index = find_index(
                state,
                &proposal.client_did,
                &proposal.node_did,
                &proposal.submission_id,
            )
            .ok_or(OutboxError::Record)?;
            let existing = &mut state.authored[index];
            let binding = store_client == proposal.client_did
                && existing.digest == proposal.digest
                && existing.ordinal == proposal.ordinal;
            match prepare_decision(
                binding,
                existing.pending,
                existing.prepared.is_some(),
                existing.prepared.as_deref() == Some(prepared),
            ) {
                Reservation::Refused => Err(OutboxError::Binding),
                Reservation::Withdrawn => Err(OutboxError::Withdrawn),
                Reservation::Retained => Ok((false, existing.clone())),
                Reservation::Insert => {
                    existing.prepared = Some(prepared.to_owned());
                    Ok((true, existing.clone()))
                }
            }
        })
        .await
}

pub async fn acknowledge(
    store: &ClientJournalStore,
    proposal: &Record,
    runtime_confirmed: bool,
) -> Result<bool, OutboxError> {
    let store_client = store.client_did();
    store
        .transact(|state| {
            let index = find_index(
                state,
                &proposal.client_did,
                &proposal.node_did,
                &proposal.submission_id,
            )
            .ok_or(OutboxError::Record)?;
            let existing = &mut state.authored[index];
            let binding = store_client == proposal.client_did
                && existing.digest == proposal.digest
                && existing.ordinal == proposal.ordinal;
            if !acknowledges(binding, runtime_confirmed) {
                return Ok((false, false));
            }
            if existing.pending {
                existing.pending = false;
                existing.payload = None;
                existing.prepared = None;
                Ok((true, true))
            } else {
                Ok((false, true))
            }
        })
        .await
}

/// The record delivery attempts next out of `pending`, in the order they were
/// written.
pub fn next<'a>(
    pending: &'a [Record],
    takes_files: Option<bool>,
    steer: Option<&str>,
) -> Option<&'a Record> {
    let sends = pending
        .iter()
        .map(|record| SavedSend {
            id: record.submission_id.clone(),
            has_files: record.has_files(),
        })
        .collect::<Vec<_>>();
    let id = select(&sends, takes_files, steer)?;
    pending.iter().find(|record| record.submission_id == id)
}

/// Takes a submission back, saved or not yet saved. The caller holds the
/// delivery lock. The record stays, marked with the answer, so no later send of
/// the identity is saved; a saved Goal's signed command goes.
pub async fn withdraw(
    store: &ClientJournalStore,
    client: &str,
    runtime: &str,
    submission: &str,
) -> Result<Withdrawal, OutboxError> {
    if store.client_did() != client || client.is_empty() {
        return Err(OutboxError::Binding);
    }
    let store_client = store.client_did();
    store
        .transact(|state| {
            let existing_index = find_index(state, client, runtime, submission);
            let existing = existing_index.map(|index| &state.authored[index]);
            let signed = state.goals.contains_key(submission);
            let taken_back = existing.and_then(|record| record.withdrawn);
            let sent = match taken_back {
                Some(answer) => answer == Withdrawal::InDoubt,
                None => signed || existing.is_some_and(|record| record.prepared.is_some()),
            };
            let decision = withdraw_decision(
                store_client == client,
                existing.is_some(),
                existing.is_some_and(|record| record.pending),
                taken_back.is_some(),
                sent,
            );
            if taken_back.is_none()
                && matches!(decision, Withdrawal::Withdrawn | Withdrawal::InDoubt)
            {
                if let Some(index) = existing_index {
                    let record = &mut state.authored[index];
                    record.pending = false;
                    record.withdrawn = Some(decision);
                    record.payload = None;
                    record.prepared = None;
                } else {
                    let ordinal = allocate(state, runtime)?;
                    state.authored.push(Record {
                        submission_id: submission.to_owned(),
                        client_did: client.to_owned(),
                        node_did: runtime.to_owned(),
                        ordinal,
                        digest: String::new(),
                        pending: false,
                        payload: None,
                        prepared: None,
                        withdrawn: Some(decision),
                    });
                }
                state.goals.remove(submission);
                Ok((true, decision))
            } else {
                Ok((false, decision))
            }
        })
        .await
}

pub async fn lookup(
    store: &ClientJournalStore,
    client: &str,
    runtime: &str,
    submission: &str,
) -> Result<Option<Record>, OutboxError> {
    if store.client_did() != client || client.is_empty() {
        return Err(OutboxError::Binding);
    }
    Ok(store
        .read(|state| {
            find_index(state, client, runtime, submission)
                .map(|index| state.authored[index].clone())
        })
        .await?)
}

#[cfg(test)]
mod conformance;

#[cfg(test)]
mod native;
