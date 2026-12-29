use std::collections::{BTreeMap, BTreeSet};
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
    classify_sweep_age, decide_sweep, index_sessions_by_ids, reindex_sessions, SessionIndexOptions,
    SweepCause, SweepDecision, SweepOwed, TriggerKind,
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
    last_full_sweep: nuclei::time::Instant,
    owed: SweepOwed,
    failed_sessions: BTreeMap<String, BTreeSet<String>>,
    failed_docs: BTreeMap<String, BTreeSet<String>>,
    covered_agents: BTreeSet<String>,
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
            last_full_sweep: nuclei::time::Instant::now(),
            owed: SweepOwed::Settled,
            failed_sessions: BTreeMap::new(),
            failed_docs: BTreeMap::new(),
            covered_agents: BTreeSet::new(),
        })
    }

    async fn run(&mut self) -> Result<()> {
        match self.selected_agents() {
            Ok(agents) => self.run_full_sweep(SweepCause::Startup, agents).await,
            Err(error) => {
                tracing::warn!(
                    %error,
                    "session search indexer cannot read Agent identities; next tick retries"
                );
                self.owed = SweepOwed::RetryOwed;
            }
        }
        let mut sweep_tick = nuclei::time::interval(PERIODIC_SWEEP_INTERVAL);
        sweep_tick.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Delay);
        sweep_tick.reset();

        loop {
            let batch = nuclei::select! {
                biased;
                _ = self.cancel.cancelled() => return Ok(()),
                _ = sweep_tick.tick() => {
                    let agents = match self.selected_agents() {
                        Ok(agents) => agents,
                        Err(error) => {
                            tracing::warn!(
                                %error,
                                "session search indexer cannot read Agent identities; next tick retries"
                            );
                            self.owed = SweepOwed::RetryOwed;
                            sweep_tick.reset();
                            continue;
                        }
                    };
                    let discovered = agents
                        .iter()
                        .any(|(actor, _)| !self.covered_agents.contains(&actor.to_string()));
                    let owed = if discovered {
                        SweepOwed::RetryOwed
                    } else {
                        self.owed
                    };
                    let age = classify_sweep_age(self.last_full_sweep.elapsed());
                    if decide_sweep(SweepCause::Tick, owed, age) == SweepDecision::RunFull {
                        self.run_full_sweep(SweepCause::Tick, agents).await;
                        sweep_tick.reset();
                    } else {
                        self.retry_failed(agents).await;
                    }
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
                let agents = match self.selected_agents() {
                    Ok(agents) => agents,
                    Err(error) => {
                        tracing::warn!(
                            %error,
                            "session search indexer cannot read Agent identities; next tick retries"
                        );
                        self.owed = SweepOwed::RetryOwed;
                        continue;
                    }
                };
                let cause = if gents_store::subscription_source::access_changed(&batch) {
                    SweepCause::AccessChanged
                } else {
                    SweepCause::Overflow
                };
                match decide_sweep(
                    cause,
                    self.owed,
                    classify_sweep_age(self.last_full_sweep.elapsed()),
                ) {
                    SweepDecision::RunFull => {
                        if cause == SweepCause::Overflow {
                            tracing::warn!(
                                updates = batch.updates,
                                "session search indexer change capacity exceeded; running recovery sweep"
                            );
                        }
                        self.run_full_sweep(cause, agents).await;
                        sweep_tick.reset();
                    }
                    SweepDecision::Wait => {
                        if self.owed != SweepOwed::RetryOwed {
                            self.owed = SweepOwed::AccessOwed;
                        }
                    }
                }
                continue;
            }

            if batch
                .changes
                .iter()
                .any(|change| self.node_collection_ids.contains(&change.collection_id))
            {
                match self.selected_agents() {
                    Ok(agents) => {
                        let cause = SweepCause::SettingsChanged;
                        let age = classify_sweep_age(self.last_full_sweep.elapsed());
                        if decide_sweep(cause, self.owed, age) == SweepDecision::RunFull {
                            self.run_full_sweep(cause, agents).await;
                            sweep_tick.reset();
                        }
                    }
                    Err(error) => {
                        tracing::warn!(
                            %error,
                            "session search indexer cannot read Agent identities; next tick retries"
                        );
                        self.owed = SweepOwed::RetryOwed;
                    }
                }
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

    async fn index_changed_docs(&mut self, doc_ids: &[String]) {
        let agents = match self.selected_agents() {
            Ok(agents) => agents,
            Err(error) => {
                tracing::warn!(
                    %error,
                    "session search indexer cannot read Agent identities; next tick retries"
                );
                self.owed = SweepOwed::RetryOwed;
                return;
            }
        };
        for (actor, access) in agents {
            if self.cancel.is_cancelled() {
                return;
            }
            let key = actor.to_string();
            self.index_doc_ids(&key, &access, doc_ids).await;
        }
    }

    async fn index_doc_ids(&mut self, key: &str, access: &ConfigAccess, doc_ids: &[String]) {
        let session_ids = match resolve_session_ids(access, doc_ids).await {
            Ok(ids) => ids,
            Err(error) => {
                tracing::warn!(
                    agent_did = %key,
                    %error,
                    "session search indexer failed to resolve changed doc IDs; next tick retries"
                );
                self.remember_docs(key, doc_ids);
                return;
            }
        };
        if session_ids.is_empty() {
            return;
        }
        let result = index_sessions_by_ids(
            access,
            &self.local_did,
            &session_ids,
            TriggerKind::Background,
        )
        .await;
        match result {
            Ok(summary) => {
                if summary.chunks_written > 0 || !summary.errors.is_empty() {
                    tracing::debug!(
                        agent_did = %key,
                        sessions_indexed = summary.sessions_indexed,
                        sessions_deferred = summary.sessions_deferred,
                        chunks_written = summary.chunks_written,
                        errors = summary.errors.len(),
                        "background session search index batch applied"
                    );
                }
                self.record_failures(key, summary.failed_sessions, summary.errors);
            }
            Err(error) => {
                tracing::warn!(
                    agent_did = %key,
                    %error,
                    "background session search index batch failed; next tick retries"
                );
                self.remember_docs(key, doc_ids);
            }
        }
    }

    fn remember_docs(&mut self, key: &str, doc_ids: &[String]) {
        self.failed_docs
            .entry(key.to_owned())
            .or_default()
            .extend(doc_ids.iter().cloned());
    }

    async fn retry_failed(&mut self, agents: Vec<(identity::Did, ConfigAccess)>) {
        for (actor, access) in agents {
            if self.cancel.is_cancelled() {
                return;
            }
            let key = actor.to_string();
            self.retry_failed_sessions(&key, &access).await;
            let pending: Vec<String> = self
                .failed_docs
                .remove(&key)
                .map(|pending| pending.into_iter().collect())
                .unwrap_or_default();
            if !pending.is_empty() {
                self.index_doc_ids(&key, &access, &pending).await;
            }
        }
    }

    async fn retry_failed_sessions(&mut self, key: &str, access: &ConfigAccess) {
        let Some(pending) = self.failed_sessions.remove(key) else {
            return;
        };
        if pending.is_empty() {
            return;
        }
        let session_ids: Vec<String> = pending.into_iter().collect();
        let result = index_sessions_by_ids(
            access,
            &self.local_did,
            &session_ids,
            TriggerKind::Background,
        )
        .await;
        match result {
            Ok(summary) => {
                if summary.chunks_written > 0 || !summary.errors.is_empty() {
                    tracing::debug!(
                        agent_did = %key,
                        sessions_indexed = summary.sessions_indexed,
                        chunks_written = summary.chunks_written,
                        errors = summary.errors.len(),
                        "session search index retry applied"
                    );
                }
                self.record_failures(key, summary.failed_sessions, summary.errors);
            }
            Err(error) => {
                tracing::warn!(
                    agent_did = %key,
                    %error,
                    "session search index retry failed; next tick retries"
                );
                self.failed_sessions
                    .entry(key.to_owned())
                    .or_default()
                    .extend(session_ids);
            }
        }
    }

    fn record_failures(&mut self, key: &str, failed_sessions: Vec<String>, errors: Vec<String>) {
        for error in errors {
            tracing::warn!(
                agent_did = %key,
                %error,
                "session indexing error; next tick retries"
            );
        }
        if !failed_sessions.is_empty() {
            self.failed_sessions
                .entry(key.to_owned())
                .or_default()
                .extend(failed_sessions);
        }
    }

    async fn run_full_sweep(
        &mut self,
        cause: SweepCause,
        agents: Vec<(identity::Did, ConfigAccess)>,
    ) {
        self.failed_sessions.clear();
        self.failed_docs.clear();
        self.covered_agents = agents.iter().map(|(actor, _)| actor.to_string()).collect();
        let ok = self.sweep_all_agents(agents).await;
        self.last_full_sweep = nuclei::time::Instant::now();
        self.owed = if ok {
            SweepOwed::Settled
        } else {
            SweepOwed::RetryOwed
        };
        tracing::debug!(?cause, "session search index sweep finished");
    }

    async fn sweep_all_agents(&mut self, agents: Vec<(identity::Did, ConfigAccess)>) -> bool {
        let mut ok = true;
        let options = SessionIndexOptions {
            session_id: None,
            include_archived: false,
            include_imported: false,
            trigger: TriggerKind::Background,
        };
        for (actor, access) in agents {
            if self.cancel.is_cancelled() {
                return false;
            }
            let result = reindex_sessions(&access, &self.local_did, &options).await;
            match result {
                Ok(summary) => {
                    if summary.chunks_written > 0 || !summary.errors.is_empty() {
                        tracing::debug!(
                            agent_did = %actor,
                            sessions_scanned = summary.sessions_scanned,
                            sessions_indexed = summary.sessions_indexed,
                            chunks_written = summary.chunks_written,
                            errors = summary.errors.len(),
                            "session search index sweep completed"
                        );
                    }
                    let key = actor.to_string();
                    self.record_failures(&key, summary.failed_sessions, summary.errors);
                }
                Err(error) => {
                    ok = false;
                    tracing::warn!(
                        agent_did = %actor,
                        %error,
                        "session search index sweep failed; next tick retries"
                    );
                }
            }
        }
        ok
    }

    fn selected_agents(&self) -> Result<Vec<(identity::Did, ConfigAccess)>> {
        let identities = self.agents.watcher_identities()?;
        let mut selected = Vec::new();
        for identity in identities {
            let did = identity.did();
            if did == self.local_did {
                continue;
            }
            let selected_agent = identity::Did::new(did)
                .map_err(anyhow::Error::from)
                .and_then(|actor| {
                    let access = ConfigAccess::local_managed_agent(
                        self.node.clone(),
                        actor.clone(),
                        identity.as_ref(),
                    )?;
                    Ok((actor, access))
                });
            match selected_agent {
                Ok(agent) => selected.push(agent),
                Err(error) => {
                    tracing::warn!(
                        agent_did = %did,
                        %error,
                        "session search indexer signer is invalid"
                    );
                }
            }
        }
        Ok(selected)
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

    let response = access.read(&req_query).await?;
    collect_session_ids(&response, "AgentRequest", &mut seen);
    let response = access.read(&msg_query).await?;
    collect_session_ids(&response, "AgentMessage", &mut seen);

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
