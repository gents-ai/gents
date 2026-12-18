use std::sync::Arc;

use crate::client_journal::store::ClientJournalStore;
use crate::config_client::host_grant::HostCredential;
use crate::config_client::{
    AgentPublicationObserver, ClientAgentJournal, ConfigClientError, ConfigRelationshipGrant,
    PublicationStage, PublicationStatus,
};
use anyhow::{bail, ensure, Context, Result};

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    attempt: String,
    journal: ClientAgentJournal,
    parent: ConfigRelationshipGrant,
    executor: ConfigRelationshipGrant,
    host: ConfigRelationshipGrant,
    host_credential: Option<HostCredential>,
}

impl Record {
    pub(crate) fn key(&self) -> String {
        key(
            &self.journal.client,
            &self.journal.node_did,
            &self.journal.agent_did,
        )
    }

    fn terminal(&self) -> bool {
        self.journal.commit == PublicationStatus::Failed || self.journal.settled()
    }

    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(!self.attempt.is_empty(), "publication attempt is missing");
        ensure!(
            matches!(&self.parent, ConfigRelationshipGrant::Resource { collection, doc_id, relation, target_resource, target_doc_id }
            if collection == "Agent" && doc_id == &self.journal.agent_doc && relation == "parent" && target_resource == "nodes" && target_doc_id == &self.journal.node_doc),
            "publication parent binding changed"
        );
        ensure!(
            matches!(&self.executor, ConfigRelationshipGrant::Actor { collection, doc_id, relation, target }
            if collection == "Agent" && doc_id == &self.journal.agent_doc && relation == "executor" && target == &self.journal.agent_did),
            "publication executor binding changed"
        );
        ensure!(
            matches!(&self.host, ConfigRelationshipGrant::Actor { collection, doc_id, relation, target }
            if collection == "Agent" && doc_id == &self.journal.agent_doc && relation == "host" && target == &self.journal.node_did),
            "publication host binding changed"
        );
        Ok(())
    }
}

fn key(client: &str, node: &str, agent: &str) -> String {
    let mut hash = blake3::Hasher::new();
    for part in [client, node, agent] {
        hash.update(&(part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    format!("agent-publication-{}", hash.finalize().to_hex())
}

async fn lookup(
    store: &ClientJournalStore,
    client: &str,
    node_did: &str,
    agent_did: &str,
) -> Result<Option<Record>> {
    super::require_client_signer(store, client)?;
    let id = key(client, node_did, agent_did);
    let (record, collides) = store
        .read(|state| {
            (
                state.publications.get(&id).cloned(),
                state.goals.contains_key(&id),
            )
        })
        .await?;
    ensure!(
        !collides,
        "configuration publication identity belongs to another journal"
    );
    Ok(record)
}

async fn reserve(store: &ClientJournalStore, records: &[Record]) -> Result<()> {
    let Some(first) = records.first() else {
        return Ok(());
    };
    super::require_client_signer(store, &first.journal.client)?;
    ensure!(
        records
            .iter()
            .all(|record| record.journal.client == first.journal.client),
        "publication records have different clients"
    );
    store
        .transact(|state| -> Result<(bool, ())> {
            let mut changed = false;
            for record in records {
                let id = record.key();
                ensure!(
                    !state.goals.contains_key(&id),
                    "configuration publication identity belongs to another journal"
                );
                match state.publications.get(&id) {
                    Some(existing) if existing.attempt == record.attempt => {
                        ensure!(
                            serde_json::to_value(existing)? == serde_json::to_value(record)?,
                            "publication attempt binding changed"
                        );
                    }
                    Some(existing) if existing.terminal() => {
                        state.publications.insert(id, record.clone());
                        changed = true;
                    }
                    Some(existing) => bail!(
                        "Agent {} has an interrupted publication for document {}; inspect its retained journal before repair",
                        existing.journal.agent_did,
                        existing.journal.agent_doc
                    ),
                    None => {
                        state.publications.insert(id, record.clone());
                        changed = true;
                    }
                }
            }
            Ok((changed, ()))
        })
        .await
}

async fn replace(store: &ClientJournalStore, before: &[Record], after: &[Record]) -> Result<()> {
    ensure!(
        before.len() == after.len(),
        "publication update changed its extent"
    );
    let Some(first) = before.first() else {
        return Ok(());
    };
    super::require_client_signer(store, &first.journal.client)?;
    ensure!(
        before
            .iter()
            .chain(after)
            .all(|record| record.journal.client == first.journal.client),
        "publication records have different clients"
    );
    store
        .transact(|state| -> Result<(bool, ())> {
            let mut changed = false;
            for (old, next) in before.iter().zip(after) {
                let id = old.key();
                ensure!(
                    id == next.key() && old.attempt == next.attempt,
                    "publication binding changed"
                );
                ensure!(
                    !state.goals.contains_key(&id),
                    "configuration publication identity belongs to another journal"
                );
                let Some(stored) = state.publications.get(&id) else {
                    bail!("retained Agent publication is unavailable");
                };
                let stored = serde_json::to_value(stored)?;
                let expected = serde_json::to_value(old)?;
                let updated = serde_json::to_value(next)?;
                if stored == updated {
                    continue;
                }
                ensure!(
                    stored == expected,
                    "retained Agent publication changed concurrently"
                );
                state.publications.insert(id, next.clone());
                changed = true;
            }
            Ok((changed, ()))
        })
        .await
}

fn grant_stage(grant: &ConfigRelationshipGrant) -> Option<PublicationStage> {
    match grant {
        ConfigRelationshipGrant::Resource {
            collection,
            relation,
            ..
        } if collection == "Agent" && relation == "parent" => Some(PublicationStage::Parent),
        ConfigRelationshipGrant::Actor {
            collection,
            relation,
            ..
        } if collection == "Agent" => match relation.as_str() {
            "executor" => Some(PublicationStage::Executor),
            "host" => Some(PublicationStage::Host),
            _ => None,
        },
        _ => None,
    }
}

fn journal_error(error: anyhow::Error) -> ConfigClientError {
    ConfigClientError::ClientAgentJournal(error.into_boxed_dyn_error())
}

pub struct Observer {
    store: Arc<ClientJournalStore>,
    client: String,
    bindings: Vec<(String, String)>,
    active: nuclei::sync::Mutex<Vec<Record>>,
}

impl Observer {
    pub fn new(
        store: Arc<ClientJournalStore>,
        client: String,
        bindings: Vec<(String, String)>,
    ) -> Arc<Self> {
        Arc::new(Self {
            store,
            client,
            bindings,
            active: nuclei::sync::Mutex::new(Vec::new()),
        })
    }

    async fn transition(
        &self,
        stage: PublicationStage,
        selected: Option<&ConfigRelationshipGrant>,
        begin: bool,
        success: bool,
        confirmed_failure: bool,
    ) -> Result<()> {
        let mut active = self.active.lock().await;
        let before = active.clone();
        let mut after = before.clone();
        let mut matched = false;
        for record in &mut after {
            if selected.is_some_and(|grant| match stage {
                PublicationStage::Parent => &record.parent != grant,
                PublicationStage::Executor => &record.executor != grant,
                PublicationStage::Host => &record.host != grant,
                PublicationStage::Commit => true,
            }) {
                continue;
            }
            matched = true;
            if begin {
                ensure!(
                    record.journal.may_record(stage),
                    "Agent {} has an interrupted {stage:?} publication",
                    record.journal.agent_did
                );
                record.journal.record_attempt(stage, true);
            } else {
                record
                    .journal
                    .finish_attempt(stage, success, confirmed_failure);
            }
        }
        ensure!(
            selected.is_none() || matched,
            "Agent publication grant has no retained binding"
        );
        replace(&self.store, &before, &after).await?;
        if begin {
            for record in &mut after {
                if record.journal.may_dispatch(stage) {
                    record.journal.dispatch(stage);
                }
            }
        }
        *active = after;
        Ok(())
    }
}

#[async_trait::async_trait]
impl AgentPublicationObserver for Observer {
    async fn before_commit(
        &self,
        creator: &str,
        grants: &[ConfigRelationshipGrant],
        host_credentials: &[(ConfigRelationshipGrant, HostCredential)],
    ) -> Result<(), ConfigClientError> {
        super::require_client_signer(&self.store, &self.client).map_err(journal_error)?;
        let build = || -> Result<Vec<Record>> {
            ensure!(
                creator == self.client,
                "Agent publication creator does not match the client"
            );
            let mut records = Vec::new();
            for executor in grants {
                let ConfigRelationshipGrant::Actor {
                    collection,
                    doc_id,
                    relation,
                    target,
                } = executor
                else {
                    continue;
                };
                if collection != "Agent" || relation != "executor" {
                    continue;
                }
                let node_did = self
                    .bindings
                    .iter()
                    .find(|(agent, _)| agent == target)
                    .map(|(_, node)| node)
                    .context("Agent publication has no logical binding")?;
                let parent = grants.iter().find(|grant| matches!(grant, ConfigRelationshipGrant::Resource { collection, doc_id: parent_doc, relation, target_resource, .. } if collection == "Agent" && parent_doc == doc_id && relation == "parent" && target_resource == "nodes"))
                    .context("Agent publication has no Node parent")?;
                let ConfigRelationshipGrant::Resource { target_doc_id, .. } = parent else {
                    unreachable!()
                };
                let host = grants
                    .iter()
                    .find(|grant| matches!(grant, ConfigRelationshipGrant::Actor { collection, doc_id: host_doc, relation, .. } if collection == "Agent" && host_doc == doc_id && relation == "host"))
                    .context("Agent publication has no host grant")?;
                let mut journal = ClientAgentJournal::new(
                    creator.to_owned(),
                    target.clone(),
                    node_did.clone(),
                    doc_id.clone(),
                    target_doc_id.clone(),
                );
                journal.record_attempt(PublicationStage::Commit, true);
                ensure!(
                    journal.may_dispatch(PublicationStage::Commit),
                    "invalid Agent publication binding"
                );
                let record = Record {
                    attempt: uuid::Uuid::new_v4().to_string(),
                    journal,
                    parent: parent.clone(),
                    executor: executor.clone(),
                    host: host.clone(),
                    host_credential: host_credentials
                        .iter()
                        .find(|(grant, _)| grant == host)
                        .map(|(_, credential)| credential.clone()),
                };
                record.validate()?;
                records.push(record);
            }
            Ok(records)
        };
        let mut records = build().map_err(journal_error)?;
        reserve(&self.store, &records)
            .await
            .map_err(journal_error)?;
        for record in &mut records {
            record.journal.dispatch(PublicationStage::Commit);
        }
        *self.active.lock().await = records;
        Ok(())
    }

    async fn host_credential(&self, grant: &ConfigRelationshipGrant) -> Option<HostCredential> {
        self.active
            .lock()
            .await
            .iter()
            .find(|record| &record.host == grant)
            .and_then(|record| record.host_credential.clone())
    }

    async fn committed(&self) -> Result<(), ConfigClientError> {
        self.transition(PublicationStage::Commit, None, false, true, false)
            .await
            .map_err(journal_error)
    }

    async fn commit_failed(&self, definitely_not_committed: bool) -> Result<(), ConfigClientError> {
        self.transition(
            PublicationStage::Commit,
            None,
            false,
            false,
            definitely_not_committed,
        )
        .await
        .map_err(journal_error)
    }

    async fn before_grant(&self, grant: &ConfigRelationshipGrant) -> Result<(), ConfigClientError> {
        let Some(stage) = grant_stage(grant) else {
            return Ok(());
        };
        self.transition(stage, Some(grant), true, false, false)
            .await
            .map_err(journal_error)
    }

    async fn granted(&self, grant: &ConfigRelationshipGrant) -> Result<(), ConfigClientError> {
        let Some(stage) = grant_stage(grant) else {
            return Ok(());
        };
        self.transition(stage, Some(grant), false, true, false)
            .await
            .map_err(journal_error)
    }
}

mod recovery;
pub use recovery::{ensure_recovered, HostRecoveryError};

#[cfg(test)]
mod tests;
