use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use defra_node::Node as EmbeddedNode;
use gents_protocol::document_query::{
    fields::{agent_message, agent_request},
    Filter, Query, Selection,
};
use gents_store::agent_identity_watch::AgentIdentityWatch;
use gents_store::config_client::ConfigAccess;
use gents_tools::session_index::{
    index_sessions_by_ids, reindex_sessions, SessionIndexOptions, TriggerKind,
};
use nuclei::sync::CancellationToken;
use rapidhash::RapidHashSet;
use serde_json::Value;

const AGENT_REQUEST_COLLECTION: &str = "AgentRequest";
const AGENT_MESSAGE_COLLECTION: &str = "AgentMessage";
/// Its `memory_chunking` decides whether chunks already written are stale.
const NODE_COLLECTION: &str = "Node";
const PERIODIC_SWEEP_INTERVAL: Duration = Duration::from_secs(30);

pub(crate) async fn run_session_search_indexer(
    node: Arc<EmbeddedNode>,
    local_did: String,
    agents: Box<dyn AgentIdentityWatch>,
    cancel: CancellationToken,
) -> Result<()> {
    let mut indexer = SessionSearchIndexer::new(node, local_did, agents, cancel)?;
    indexer.run().await
}

struct SessionSearchIndexer {
    node: Arc<EmbeddedNode>,
    local_did: String,
    agents: Box<dyn AgentIdentityWatch>,
    cancel: CancellationToken,
    subscription: gents_store::subscription_source::ChangeSubscription,
    node_collection_ids: Vec<String>,
}

impl SessionSearchIndexer {
    fn new(
        node: Arc<EmbeddedNode>,
        local_did: String,
        agents: Box<dyn AgentIdentityWatch>,
        cancel: CancellationToken,
    ) -> Result<Self> {
        let subscription = gents_store::subscription_source::subscribe_collections(
            &node,
            [
                AGENT_REQUEST_COLLECTION,
                AGENT_MESSAGE_COLLECTION,
                NODE_COLLECTION,
            ],
        )?;
        let node_collection_ids =
            gents_store::subscription_source::collection_ids(&node, [NODE_COLLECTION])?;
        Ok(Self {
            node,
            local_did,
            agents,
            cancel,
            subscription,
            node_collection_ids,
        })
    }

    async fn run(&mut self) -> Result<()> {
        self.sweep_all_agents().await;
        let mut sweep_tick = nuclei::time::interval(PERIODIC_SWEEP_INTERVAL);
        sweep_tick.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Delay);
        sweep_tick.reset();

        loop {
            let batch = nuclei::select! {
                biased;
                _ = self.cancel.cancelled() => return Ok(()),
                _ = sweep_tick.tick() => {
                    self.sweep_all_agents().await;
                    sweep_tick.reset();
                    continue;
                }
                batch = self.subscription.recv() => {
                    match batch {
                        Some(batch) => batch,
                        None => anyhow::bail!("session search indexer subscription channel closed"),
                    }
                }
            };

            if batch.resync_required {
                if gents_store::subscription_source::overflowed(&batch) {
                    tracing::warn!(
                        updates = batch.updates,
                        "session search indexer change capacity exceeded; running recovery sweep"
                    );
                }
                self.sweep_all_agents().await;
                sweep_tick.reset();
                continue;
            }

            if batch
                .changes
                .iter()
                .any(|change| self.node_collection_ids.contains(&change.collection_id))
            {
                self.sweep_all_agents().await;
                sweep_tick.reset();
                continue;
            }

            let mut doc_ids: Vec<String> = batch
                .changes
                .into_iter()
                .map(|change| change.doc_id)
                .filter(|doc_id| !doc_id.is_empty())
                .collect();
            doc_ids.sort();
            doc_ids.dedup();
            if doc_ids.is_empty() {
                continue;
            }

            self.index_changed_docs(&doc_ids).await;
        }
    }

    async fn index_changed_docs(&self, doc_ids: &[String]) {
        for (actor, access) in self.selected_agents() {
            if self.cancel.is_cancelled() {
                return;
            }
            let session_ids = match resolve_session_ids(&access, doc_ids).await {
                Ok(ids) => ids,
                Err(error) => {
                    tracing::warn!(
                        agent_did = %actor,
                        %error,
                        "session search indexer failed to resolve changed doc IDs; periodic sweep retries"
                    );
                    continue;
                }
            };
            if session_ids.is_empty() {
                continue;
            }
            match index_sessions_by_ids(
                &access,
                &self.local_did,
                &session_ids,
                TriggerKind::Background,
            )
            .await
            {
                Ok(summary) => {
                    if summary.chunks_written > 0 || !summary.errors.is_empty() {
                        tracing::debug!(
                            agent_did = %actor,
                            sessions_indexed = summary.sessions_indexed,
                            sessions_deferred = summary.sessions_deferred,
                            chunks_written = summary.chunks_written,
                            errors = summary.errors.len(),
                            "background session search index batch applied"
                        );
                    }
                    for error in summary.errors {
                        tracing::warn!(agent_did = %actor, %error, "background session indexing failed; periodic sweep retries");
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        agent_did = %actor,
                        %error,
                        "background session search index batch failed; periodic sweep retries"
                    );
                }
            }
        }
    }

    async fn sweep_all_agents(&self) {
        let options = SessionIndexOptions {
            session_id: None,
            include_archived: false,
            include_imported: false,
            trigger: TriggerKind::Background,
        };
        for (actor, access) in self.selected_agents() {
            if self.cancel.is_cancelled() {
                return;
            }
            match reindex_sessions(&access, &self.local_did, &options).await {
                Ok(summary) => {
                    if summary.chunks_written > 0 || !summary.errors.is_empty() {
                        tracing::debug!(
                            agent_did = %actor,
                            sessions_scanned = summary.sessions_scanned,
                            sessions_indexed = summary.sessions_indexed,
                            chunks_written = summary.chunks_written,
                            errors = summary.errors.len(),
                            "periodic session search index sweep completed"
                        );
                    }
                    for error in summary.errors {
                        tracing::warn!(agent_did = %actor, %error, "periodic session indexing error; next sweep retries");
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        agent_did = %actor,
                        %error,
                        "periodic session search index sweep failed; next sweep retries"
                    );
                }
            }
        }
    }

    fn selected_agents(&self) -> Vec<(identity::Did, ConfigAccess)> {
        let identities = match self.agents.watcher_identities() {
            Ok(identities) => identities,
            Err(error) => {
                tracing::warn!(%error, "session search indexer agent identities are inconsistent");
                return Vec::new();
            }
        };
        identities
            .into_iter()
            .filter_map(|identity| {
                let did = identity.did();
                if did == self.local_did {
                    return None;
                }
                let result = identity::Did::new(did)
                    .map_err(anyhow::Error::from)
                    .and_then(|actor| {
                        let access = ConfigAccess::local_managed_agent(
                            self.node.clone(),
                            actor.clone(),
                            identity.as_ref(),
                        )?;
                        Ok((actor, access))
                    });
                match result {
                    Ok(selected) => Some(selected),
                    Err(error) => {
                        tracing::warn!(agent_did = %did, %error, "session search indexer signer is invalid");
                        None
                    }
                }
            })
            .collect()
    }
}

async fn resolve_session_ids(access: &ConfigAccess, doc_ids: &[String]) -> Result<Vec<String>> {
    let mut seen = RapidHashSet::default();
    let req_query = Query::select(Selection::owned("session_id"))
        .filter(Filter::any_of(agent_request::DOC_ID, doc_ids))
        .render();
    let msg_query = Query::select(Selection::owned("session_id"))
        .filter(Filter::any_of(agent_message::DOC_ID, doc_ids))
        .render();

    if let Ok(response) = access.read(&req_query).await {
        collect_session_ids(&response, "AgentRequest", &mut seen);
    }
    if let Ok(response) = access.read(&msg_query).await {
        collect_session_ids(&response, "AgentMessage", &mut seen);
    }

    let mut out: Vec<String> = seen.into_iter().collect();
    out.sort();
    Ok(out)
}

fn collect_session_ids(response: &Value, collection: &str, out: &mut RapidHashSet<String>) {
    let Some(rows) = response
        .pointer(&format!("/data/{collection}"))
        .and_then(Value::as_array)
    else {
        return;
    };
    for row in rows {
        if let Some(session_id) = row
            .get("session_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        {
            out.insert(session_id.to_owned());
        }
    }
}
