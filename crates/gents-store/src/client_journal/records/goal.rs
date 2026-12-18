use anyhow::{Context, Result};
use gents_protocol::goal_control::{GoalSubmissionReference, SessionGoalControlReceipt};

use super::super::goal_delivery::{self, Decision, Intent, Record};
use super::super::store::ClientJournalStore;

pub async fn lookup(
    store: &ClientJournalStore,
    client_did: &str,
    node_did: &str,
    command_id: &str,
) -> Result<Option<Record>> {
    super::require_client_signer(store, client_did)?;
    let (record, collides) = store
        .read(|state| {
            (
                state.goals.get(command_id).cloned(),
                state.publications.contains_key(command_id),
            )
        })
        .await?;
    anyhow::ensure!(!collides, "command identity belongs to another submission");
    match record {
        None => Ok(None),
        Some(record) => {
            anyhow::ensure!(
                record.intent.client_did == client_did && record.intent.node_did == node_did,
                "Goal command belongs to another client or runtime"
            );
            Ok(Some(record))
        }
    }
}

pub async fn list(store: &ClientJournalStore, client_did: &str) -> Result<Vec<Record>> {
    super::require_client_signer(store, client_did)?;
    Ok(store
        .read(|state| state.goals.values().cloned().collect())
        .await?)
}

pub async fn recover(store: &ClientJournalStore, intent: &Intent) -> Result<Option<Record>> {
    let record = lookup(
        store,
        &intent.client_did,
        &intent.node_did,
        &intent.command_id,
    )
    .await?;
    if let Some(record) = &record {
        anyhow::ensure!(
            goal_delivery::query(std::slice::from_ref(record), intent) != Decision::Refused,
            "Goal caller identity is bound to different authored input"
        );
    }
    Ok(record)
}

pub async fn reserve(store: &ClientJournalStore, proposal: &Record) -> Result<Record> {
    super::require_client_signer(store, &proposal.intent.client_did)?;
    store
        .transact(|state| -> Result<(bool, Record)> {
            anyhow::ensure!(
                !state.publications.contains_key(&proposal.intent.command_id),
                "command identity belongs to another submission"
            );
            let records = state
                .goals
                .get(&proposal.intent.command_id)
                .cloned()
                .into_iter()
                .collect::<Vec<_>>();
            let (staged, decision) = goal_delivery::reserve(&records, proposal, true);
            anyhow::ensure!(
                decision != Decision::Refused,
                "Goal caller binding was refused"
            );
            if let Some(record) = staged {
                state
                    .goals
                    .insert(record.intent.command_id.clone(), record.clone());
                Ok((true, record))
            } else {
                Ok((
                    false,
                    records
                        .into_iter()
                        .next()
                        .context("Goal reservation omitted its retained record")?,
                ))
            }
        })
        .await
}

/// The caller supplies only a receipt verified by the native Goal owner. The
/// journal transaction reloads its winner so stale settlement or acknowledgement
/// cannot replace another command, signed preparation or confirmed outcome.
pub async fn update(
    store: &ClientJournalStore,
    intent: &Intent,
    reference: &GoalSubmissionReference,
    receipt: Option<&SessionGoalControlReceipt>,
) -> Result<Record> {
    super::require_client_signer(store, &intent.client_did)?;
    store
        .transact(|state| -> Result<(bool, Record)> {
            anyhow::ensure!(
                !state.publications.contains_key(&intent.command_id),
                "command identity belongs to another submission"
            );
            let Some(record) = state.goals.get(&intent.command_id).cloned() else {
                anyhow::bail!("Goal caller preparation is unavailable");
            };
            anyhow::ensure!(
                goal_delivery::query(std::slice::from_ref(&record), intent) != Decision::Refused
                    && record.reference == *reference,
                "Goal caller binding was refused"
            );
            let before = serde_json::to_vec(&record)?;
            let mut records = [record];
            if let Some(receipt) = receipt {
                goal_delivery::observe(&mut records, intent, receipt, true);
            } else {
                goal_delivery::acknowledge(&mut records, intent, reference);
            }
            let [record] = records;
            let changed = before != serde_json::to_vec(&record)?;
            if changed {
                state
                    .goals
                    .insert(intent.command_id.clone(), record.clone());
            }
            Ok((changed, record))
        })
        .await
}
