use rapidhash::{HashMapExt, HashSetExt, RapidHashMap, RapidHashSet};

use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::row::{
    AgentRequest, AgentRequestRow, AgentRequestRowError, AGENT_REQUEST_FIELDS,
};

use super::DefraWatcher;

const ACTIVE_SCHEDULING_FIELDS: &str = r#"
                    _docID
                    request_id
                    purpose
                    node_did
                    agent_did
                    session_id
                    filed_under_ref: _filed_underID
                    lifecycle_state
                    relationships_pending
                    execution_origin
                    execution_generation
                    execution_lease_expires_at
                    deadline
                    valid_until
                    interrupt_generation
                    backend_id
                    created_at
"#;

mod rows;
use crate::request::scoped_scan::{
    merge_scoped_scans, ActorScan, ScopedScanCause, ScopedScanFailure,
};
use rows::{
    is_aged_background_completion_wakeup, is_pending, offers_pending, preclaim_signal,
    PreclaimSignal,
};

#[derive(Debug, thiserror::Error)]
pub enum WatcherScanError {
    #[error("request scan for {actor} failed: {source}")]
    Query {
        actor: String,
        #[source]
        source: gents_store::config_client::ConfigClientError,
    },
    #[error("request scan for {actor} returned invalid rows: {reason}")]
    Rows { actor: String, reason: String },
    #[error("request arrival scan for {actor} failed: {reason}")]
    Arrival { actor: String, reason: String },
    #[error("request scan for {actor} was not observed")]
    Unobserved { actor: String },
}

impl WatcherScanError {
    pub fn actor(&self) -> &str {
        match self {
            Self::Query { actor, .. }
            | Self::Rows { actor, .. }
            | Self::Arrival { actor, .. }
            | Self::Unobserved { actor } => actor,
        }
    }
}

fn scan_failure(failure: ScopedScanFailure<WatcherScanError>) -> WatcherScanError {
    match failure.cause {
        ScopedScanCause::MissingScan => WatcherScanError::Unobserved {
            actor: failure.actor,
        },
        ScopedScanCause::Failed(error) => error,
    }
}

#[derive(Debug)]
pub struct PendingRequestScan {
    pub requests: Vec<AgentRequest>,
    pub failures: Vec<WatcherScanError>,
    pub terminalized_incoherent: Vec<String>,
}

/// One actor's read phase: its `AgentRequest` view plus everything the merge
/// takes from it. Nothing here writes and no other Agent's rows are touched, so
/// every actor's read phase may run at once.
struct AgentRead {
    actor: String,
    outcome: Result<(Vec<AgentRequestRow>, Vec<MalformedPendingRow>), WatcherScanError>,
    backend_waits: Vec<(String, BackendWait)>,
}

struct BackendWait {
    retry_at: Option<String>,
    wait_started_at: Option<String>,
    wait_kind: crate::request::lifecycle::WaitKind,
}

impl PendingRequestScan {
    pub fn needs_rescan(&self) -> bool {
        crate::request::scoped_scan::needs_rescan(&self.failures)
    }
}

impl DefraWatcher {
    pub async fn try_fetch_request(&self, doc_id: &str) -> anyhow::Result<Option<AgentRequest>> {
        Ok(self
            .pending_requests()
            .await?
            .into_iter()
            .find(|request| request.doc_id == doc_id))
    }

    pub async fn pending_requests(&self) -> anyhow::Result<Vec<AgentRequest>> {
        let PendingRequestScan {
            requests, failures, ..
        } = self.scan_pending_requests().await?;
        match failures.into_iter().next() {
            Some(failure) if requests.is_empty() => Err(failure.into()),
            _ => Ok(requests),
        }
    }

    async fn recover_delegated_relationships_if_due(&self) {
        let now = nuclei::time::Instant::now();
        {
            let mut last = self
                .last_delegated_recovery
                .lock()
                .expect("delegated recovery lock poisoned");
            if last.is_some_and(|prev| {
                now.saturating_duration_since(prev) < super::GOSSIP_FALLBACK_POLL
            }) {
                return;
            }
            *last = Some(now);
        }
        for identity in &self.agents {
            let actor = match identity::Did::new(identity.did()) {
                Ok(actor) => actor,
                Err(error) => {
                    tracing::warn!(
                        agent_did = identity.did(),
                        %error,
                        "delegated request recovery skipped invalid agent DID"
                    );
                    continue;
                }
            };
            let access = match gents_store::config_client::ConfigAccess::local_managed_agent(
                self.node.clone(),
                actor.clone(),
                identity.as_ref(),
            ) {
                Ok(access) => access,
                Err(error) => {
                    tracing::warn!(
                        agent_did = %actor,
                        %error,
                        "delegated request recovery could not construct agent access"
                    );
                    continue;
                }
            };
            if let Err(error) =
                crate::request::lifecycle::recover_delegated_client_request_relationships_with_access(
                    &access,
                    &self.node_did,
                    &actor,
                )
                .await
            {
                tracing::warn!(agent_did = %actor, %error, "delegated request relationship recovery failed");
            }
        }
    }

    /// Every held Agent is read as itself, and the reads overlap: an actor's
    /// `AgentRequest` query and its parked wait metadata depend on no other
    /// actor, so they run together. Every later step — settlements the views
    /// license, the due-row selection (one shared backend-health cache), the
    /// arrival positions and the merge — runs in the actor order a scan has
    /// always run them.
    ///
    /// No identity can read another Agent's private requests
    /// (`delivered_requests.read` is the row's `working_agent`, `reader`,
    /// session read and Agent `session_read`; the hosting node key is refused
    /// `RequestWatch`), so every read keeps its Agent's identity
    /// (`Identity.RuntimeActorAuthority.requestWatch`) and only the awaiting is
    /// shared. The actor set is the watcher's for the whole scan and the merge
    /// stays the Lean owner of ordering and coverage
    /// (`EventDelivery.Watcher.scopedCandidates`), so concurrency changes when
    /// each Agent's view is taken, never which actors are read, the order the
    /// scan writes, nor the order rows are handed out.
    pub async fn scan_pending_requests(&self) -> anyhow::Result<PendingRequestScan> {
        self.recover_delegated_relationships_if_due().await;
        let active_runtime_states = RequestLifecycleState::active_runtime_graphql_list();
        let node_did = gents_store::graphql::escape_graphql_string(&self.node_did);
        let now = chrono::Utc::now();
        let mut accesses = Vec::with_capacity(self.agents.len());
        for identity in &self.agents {
            let actor = identity::Did::new(identity.did())?;
            accesses.push(
                gents_store::config_client::ConfigAccess::local_managed_agent(
                    self.node.clone(),
                    actor,
                    identity.as_ref(),
                )?,
            );
        }
        let reads = futures::future::join_all(self.agents.iter().zip(&accesses).map(
            |(identity, access)| {
                self.read_agent(identity, access, &node_did, &active_runtime_states)
            },
        ))
        .await;
        #[cfg(any(test, feature = "test-fixtures"))]
        if let Some(mut gate) = self
            .scan_gate
            .as_ref()
            .and_then(|gate| gate.try_lock().ok())
        {
            if let Some(gate) = gate.take() {
                gate.reached.notify_one();
                gate.release.notified().await;
            }
        }

        let mut scans = Vec::with_capacity(reads.len());
        let mut positions = RapidHashMap::default();
        let mut has_parked = false;
        let mut wait_metadata = RapidHashMap::default();
        let mut health_cache = RapidHashMap::default();
        for (read, access) in reads.into_iter().zip(&accesses) {
            let (observed, malformed) = match read.outcome {
                Ok(rows) => rows,
                Err(error) => {
                    tracing::warn!(%error, "agent request scan failed");
                    scans.push(ActorScan {
                        actor: read.actor,
                        outcome: Err(error),
                    });
                    continue;
                }
            };
            let actor = identity::Did::new(&read.actor)?;
            let actor_has_waiting = observed
                .iter()
                .any(|row| row.lifecycle_state == Some(RequestLifecycleState::WaitingForBackend));
            let actor_has_parked = actor_has_waiting
                || observed
                    .iter()
                    .any(|row| row.lifecycle_state == Some(RequestLifecycleState::ResumingBackend));
            has_parked |= actor_has_waiting;
            for row in &malformed {
                self.terminalize_malformed_pending_request(row).await;
            }
            if actor_has_parked {
                self.maintain_parked_requests(access, &observed).await;
            }
            wait_metadata.extend(read.backend_waits);
            let doc_ids = self
                .pending_and_due_doc_ids(&observed, &wait_metadata, now, &mut health_cache)
                .await;
            if !doc_ids.is_empty() {
                let order = gents_store::config_client::ConfigAccess::transact_local_readonly(
                    &self.node,
                    Some(actor.clone()),
                    "watcher.request_arrival_positions",
                    |txn| {
                        let doc_ids = &doc_ids;
                        Box::pin(async move {
                            crate::request::lifecycle::arrival_order::request_arrival_positions(
                                txn, doc_ids,
                            )
                            .await
                        })
                    },
                )
                .await;
                let order = match order {
                    Ok(order) => order,
                    Err(error) => {
                        let error = WatcherScanError::Arrival {
                            actor: actor.as_str().to_owned(),
                            reason: format!("{error:#}"),
                        };
                        tracing::warn!(%error, "agent request scan failed");
                        scans.push(ActorScan {
                            actor: read.actor,
                            outcome: Err(error),
                        });
                        continue;
                    }
                };
                positions.extend(order);
            }
            scans.push(ActorScan {
                actor: read.actor,
                outcome: Ok(observed),
            });
        }
        let merged = merge_scoped_scans(
            self.agents.iter().map(|identity| identity.did()),
            scans,
            &positions,
        );
        let rows = merged.rows;
        let failures = merged.failures.into_iter().map(scan_failure).collect();
        self.has_parked
            .store(has_parked, std::sync::atomic::Ordering::Relaxed);
        let due_parked = self
            .due_parked_rows(&rows, &wait_metadata, now, &mut health_cache)
            .await;
        let mut terminalized_incoherent = Vec::new();
        let requests = self
            .hydrate_and_validate_candidates(&rows, &due_parked, now, &mut terminalized_incoherent)
            .await?;
        Ok(PendingRequestScan {
            requests,
            failures,
            terminalized_incoherent,
        })
    }

    /// One actor's read phase, as that Agent: its `AgentRequest` view and the
    /// parked wait metadata for the rows it returned. Nothing here writes and
    /// no other Agent's rows are touched, so every actor's read phase can run
    /// at once.
    async fn read_agent(
        &self,
        identity: &std::sync::Arc<dyn gents_store::identity::NodeIdentity>,
        access: &gents_store::config_client::ConfigAccess,
        node_did: &str,
        active_runtime_states: &str,
    ) -> AgentRead {
        let actor_name = identity.did().to_owned();
        let mut read = AgentRead {
            actor: actor_name.clone(),
            outcome: Ok((Vec::new(), Vec::new())),
            backend_waits: Vec::new(),
        };
        let actor = match identity::Did::new(identity.did()) {
            Ok(actor) => actor,
            Err(error) => {
                read.outcome = Err(WatcherScanError::Query {
                    actor: actor_name,
                    source:
                        gents_store::config_client::ConfigClientError::RelationshipTargetIdentity(
                            error,
                        ),
                });
                return read;
            }
        };
        let query = format!(
            r#"{{
                AgentRequest(
                    filter: {{
                        node_did: {{ _eq: "{node_did}" }},
                        agent_did: {{ _eq: "{agent_did}" }},
                        lifecycle_state: {{ _in: {active_runtime_states} }}
                    }},
                    order: [{{ created_at: ASC }}, {{ request_id: ASC }}]
                ) {{{fields}
                }}
            }}"#,
            node_did = node_did,
            agent_did = gents_store::graphql::escape_graphql_string(actor.as_str()),
            active_runtime_states = active_runtime_states,
            fields = ACTIVE_SCHEDULING_FIELDS,
        );
        let response = match access.execute(&query).await {
            Ok(response) => response,
            Err(source) => {
                read.outcome = Err(WatcherScanError::Query {
                    actor: actor_name,
                    source,
                });
                return read;
            }
        };
        let (observed, malformed) = match parse_active_runtime_rows(response.get("data")) {
            Ok(rows) => rows,
            Err(error) => {
                read.outcome = Err(WatcherScanError::Rows {
                    actor: actor_name,
                    reason: format!("{error:#}"),
                });
                return read;
            }
        };
        match load_backend_waits(access, &observed).await {
            Ok(waits) => read.backend_waits = waits,
            Err(error) => {
                tracing::warn!(agent_did = %actor, %error, "could not load backend wait metadata");
            }
        }
        read.outcome = Ok((observed, malformed));
        read
    }

    /// Recovery of a parked request acts as the Agent that owns it: an expired
    /// resume returns to the wait, and an interrupted or expired wait settles.
    async fn maintain_parked_requests(
        &self,
        access: &gents_store::config_client::ConfigAccess,
        rows: &[AgentRequestRow],
    ) {
        let now = chrono::Utc::now();
        for row in rows {
            let (Some(doc), Some(generation)) =
                (row.doc_id.as_deref(), row.execution_generation.as_deref())
            else {
                continue;
            };
            match row.lifecycle_state {
                Some(RequestLifecycleState::ResumingBackend) => {
                    let Some(expiry) = row.execution_lease_expires_at.as_deref() else {
                        continue;
                    };
                    if chrono::DateTime::parse_from_rfc3339(expiry)
                        .ok()
                        .is_none_or(|time| time.with_timezone(&chrono::Utc) > now)
                    {
                        continue;
                    }
                    if let Err(error) = crate::request::lifecycle::repark_expired_resume(
                        access, doc, generation, expiry,
                    )
                    .await
                    {
                        tracing::warn!(request_doc_id = %doc, %error, "could not recover expired backend resume");
                    }
                }
                Some(RequestLifecycleState::WaitingForBackend) => {
                    let interrupted = match crate::request::interrupt::row_interrupted_with_access(
                        access, row,
                    )
                    .await
                    {
                        Ok(interrupted) => interrupted,
                        Err(error) => {
                            tracing::warn!(request_doc_id = %doc, %error, "could not read the session's interrupt marker");
                            continue;
                        }
                    };
                    let expired = row
                        .deadline
                        .as_deref()
                        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
                        .is_some_and(|deadline| now >= deadline.with_timezone(&chrono::Utc));
                    if !interrupted && !expired {
                        continue;
                    }
                    if let Err(error) = crate::request::lifecycle::terminalize_parked_request(
                        access,
                        doc,
                        generation,
                        interrupted,
                    )
                    .await
                    {
                        tracing::warn!(request_doc_id = %doc, %error, "could not settle parked request");
                    }
                }
                _ => {}
            }
        }
    }

    async fn cached_healthy_observed_at(
        &self,
        backend_id: &str,
        health_cache: &mut RapidHashMap<String, Option<chrono::DateTime<chrono::Utc>>>,
    ) -> Option<chrono::DateTime<chrono::Utc>> {
        if let Some(&cached) = health_cache.get(backend_id) {
            return cached;
        }
        let observed = match &self.backend_health {
            Some(health) => match health
                .healthy_observed_at(&self.node, &self.node_did, backend_id)
                .await
            {
                Ok(observed) => observed,
                Err(error) => {
                    tracing::warn!(%backend_id, %error, "could not inspect provider health for parked request");
                    None
                }
            },
            None => None,
        };
        health_cache.insert(backend_id.to_owned(), observed);
        observed
    }

    async fn is_parked_row_due(
        &self,
        row: &AgentRequestRow,
        all_rows: &[AgentRequestRow],
        wait_metadata: &RapidHashMap<String, BackendWait>,
        now: chrono::DateTime<chrono::Utc>,
        health_cache: &mut RapidHashMap<String, Option<chrono::DateTime<chrono::Utc>>>,
        next_wait_ms: &mut u64,
    ) -> bool {
        let parse_time = |value: Option<&str>| {
            value
                .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
                .map(|time| time.with_timezone(&chrono::Utc))
        };
        let Some(doc) = row.doc_id.as_deref() else {
            return false;
        };
        let Some(wait) = wait_metadata.get(doc) else {
            return false;
        };
        let (Some(deadline), Some(retry), Some(started), Some(backend_id)) = (
            parse_time(row.deadline.as_deref()),
            parse_time(wait.retry_at.as_deref()),
            parse_time(wait.wait_started_at.as_deref()),
            row.backend_id.as_deref().filter(|id| !id.is_empty()),
        ) else {
            return false;
        };
        for time in [deadline, retry] {
            if time > now {
                let millis = (time - now).num_milliseconds().max(1) as u64;
                *next_wait_ms = (*next_wait_ms).min(millis);
            }
        }
        if deadline <= now {
            return false;
        }
        let other_active_in_session = !row
            .purpose
            .is_some_and(gents_protocol::request_admission::RequestPurpose::is_auxiliary)
            && all_rows.iter().any(|other| {
                other.doc_id.as_deref() != Some(doc)
                    && other.session_id == row.session_id
                    && !other.names_another_session()
                    && !is_pending(other)
                    && !other.purpose.is_some_and(
                        gents_protocol::request_admission::RequestPurpose::is_auxiliary,
                    )
            });
        if other_active_in_session {
            return false;
        }
        let due = retry <= now;
        if crate::request::lifecycle::wake_ready(wait.wait_kind, false, due, false, false) {
            return true;
        }
        if !crate::request::lifecycle::wake_ready(wait.wait_kind, false, due, true, true) {
            return false;
        }
        let observed = self
            .cached_healthy_observed_at(backend_id, health_cache)
            .await;
        let fresh_healthy = crate::request::lifecycle::fresh_healthy(started, now, observed);
        crate::request::lifecycle::wake_ready(
            wait.wait_kind,
            false,
            due,
            fresh_healthy,
            observed.is_some(),
        )
    }

    async fn pending_and_due_doc_ids(
        &self,
        observed: &[AgentRequestRow],
        wait_metadata: &RapidHashMap<String, BackendWait>,
        now: chrono::DateTime<chrono::Utc>,
        health_cache: &mut RapidHashMap<String, Option<chrono::DateTime<chrono::Utc>>>,
    ) -> Vec<String> {
        let mut doc_ids = Vec::new();
        let mut scratch_wait_ms = super::GOSSIP_FALLBACK_POLL.as_millis() as u64;
        for row in observed {
            let Some(doc_id) = row.doc_id.as_deref() else {
                continue;
            };
            let include = is_pending(row)
                || (row.lifecycle_state == Some(RequestLifecycleState::WaitingForBackend)
                    && self
                        .is_parked_row_due(
                            row,
                            observed,
                            wait_metadata,
                            now,
                            health_cache,
                            &mut scratch_wait_ms,
                        )
                        .await);
            if include {
                doc_ids.push(doc_id.to_owned());
            }
        }
        doc_ids
    }

    /// Parked requests whose fallback is due or whose backend has a healthy
    /// observation newer than the wait; also schedules the next timed rescan.
    async fn due_parked_rows(
        &self,
        rows: &[AgentRequestRow],
        wait_metadata: &RapidHashMap<String, BackendWait>,
        now: chrono::DateTime<chrono::Utc>,
        health_cache: &mut RapidHashMap<String, Option<chrono::DateTime<chrono::Utc>>>,
    ) -> Vec<AgentRequestRow> {
        let mut parked = Vec::new();
        let mut next_wait_ms = super::GOSSIP_FALLBACK_POLL.as_millis() as u64;
        for row in rows
            .iter()
            .filter(|row| row.lifecycle_state == Some(RequestLifecycleState::WaitingForBackend))
        {
            if self
                .is_parked_row_due(
                    row,
                    rows,
                    wait_metadata,
                    now,
                    health_cache,
                    &mut next_wait_ms,
                )
                .await
            {
                parked.push(row.clone());
            }
        }
        self.parked_wait_ms
            .store(next_wait_ms, std::sync::atomic::Ordering::Relaxed);
        parked
    }

    async fn owed_marker_visibility(
        &self,
        access: &gents_store::config_client::ConfigAccess,
        row: &AgentRequestRow,
        session_doc: Option<&str>,
    ) -> anyhow::Result<Option<bool>> {
        use crate::session::interrupt_marker::{parent_owed, read_in_txn};
        let Some(session) = session_doc else {
            return Ok(None);
        };
        if !is_pending(row)
            || preclaim_signal(row) != PreclaimSignal::None
            || gents_store::local::document_acp::node_delegation_audience(&self.node).is_none()
        {
            return Ok(None);
        }
        let node = self.node.clone();
        access
            .transact_readonly("watcher.interrupt_grant", |txn| {
                let node = &node;
                Box::pin(async move {
                    if !parent_owed(txn, node, session).await? {
                        return Ok(None);
                    }
                    Ok(Some(read_in_txn(txn, session).await?.is_some()))
                })
            })
            .await
    }

    async fn hydrate_rows_by_agent(
        &self,
        missing: &[(&str, &str)],
        hydrated_cache: &mut RapidHashMap<String, HydratedCandidate>,
    ) {
        let mut by_agent: RapidHashMap<&str, Vec<&str>> = RapidHashMap::new();
        for &(doc_id, agent_did) in missing {
            by_agent.entry(agent_did).or_default().push(doc_id);
        }
        let escaped_node_did = gents_store::graphql::escape_graphql_string(&self.node_did);
        for (agent_did, doc_ids) in by_agent {
            for doc_id in &doc_ids {
                hydrated_cache
                    .entry((*doc_id).to_owned())
                    .or_insert(HydratedCandidate::FetchFailed);
            }
            let Some(identity) = self.managed_agent_for_rejection(agent_did) else {
                tracing::warn!(
                    agent_did,
                    "candidate hydration skipped unavailable agent signing capability"
                );
                continue;
            };
            let actor = match identity::Did::new(identity.did()) {
                Ok(actor) => actor,
                Err(error) => {
                    tracing::warn!(agent_did, %error, "candidate hydration skipped invalid agent DID");
                    continue;
                }
            };
            let access = match gents_store::config_client::ConfigAccess::local_managed_agent(
                self.node.clone(),
                actor,
                identity,
            ) {
                Ok(access) => access,
                Err(error) => {
                    tracing::warn!(agent_did, %error, "candidate hydration could not construct agent access");
                    continue;
                }
            };
            let ids = doc_ids
                .iter()
                .map(|id| format!("\"{}\"", gents_store::graphql::escape_graphql_string(id)))
                .collect::<Vec<_>>()
                .join(", ");
            let query = format!(
                r#"{{
                AgentRequest(
                    filter: {{
                        node_did: {{ _eq: "{escaped_node_did}" }},
                        agent_did: {{ _eq: "{escaped_agent}" }},
                        _docID: {{ _in: [{ids}] }}
                    }}
                ) {{{fields}
                    lifecycle_state
                    interrupt_generation
                    valid_until
                }}
            }}"#,
                escaped_agent = gents_store::graphql::escape_graphql_string(agent_did),
                fields = AGENT_REQUEST_FIELDS,
            );
            let response = match access.execute(&query).await {
                Ok(response) => response,
                Err(error) => {
                    tracing::warn!(agent_did, %error, "candidate hydration query failed");
                    continue;
                }
            };
            let sessions = response
                .pointer("/data/AgentRequest")
                .and_then(|rows| rows.as_array())
                .into_iter()
                .flatten()
                .filter_map(|value| {
                    Some((
                        value["_docID"].as_str()?,
                        value["filed_under"]["_docID"].as_str()?,
                    ))
                })
                .collect::<RapidHashMap<_, _>>();
            match parse_active_runtime_rows(response.get("data")) {
                Ok((rows, malformed)) => {
                    for doc_id in &doc_ids {
                        hydrated_cache.insert((*doc_id).to_owned(), HydratedCandidate::Quarantined);
                    }
                    for row in malformed {
                        self.terminalize_malformed_pending_request(&row).await;
                    }
                    for row in rows {
                        if let Some(doc_id) = row.doc_id.clone() {
                            let candidate = match self
                                .owed_marker_visibility(
                                    &access,
                                    &row,
                                    sessions.get(doc_id.as_str()).copied(),
                                )
                                .await
                            {
                                Ok(visible) => HydratedCandidate::observed(row, visible),
                                Err(error) => {
                                    tracing::warn!(%doc_id, %error, "could not observe interrupt grant");
                                    HydratedCandidate::FetchFailed
                                }
                            };
                            hydrated_cache.insert(doc_id, candidate);
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(agent_did, %error, "candidate hydration returned invalid rows");
                }
            }
        }
    }

    async fn hydrate_and_validate_candidates(
        &self,
        rows: &[AgentRequestRow],
        due_parked: &[AgentRequestRow],
        now: chrono::DateTime<chrono::Utc>,
        terminalized_incoherent: &mut Vec<String>,
    ) -> Result<Vec<AgentRequest>, AgentRequestRowError> {
        let mut quarantined_doc_ids = RapidHashSet::new();
        let mut hydrated_cache = RapidHashMap::new();
        loop {
            let (pending_candidates, malformed) =
                select_claimable_pending_candidates(rows, &quarantined_doc_ids, &hydrated_cache);
            let mut reselect = false;
            for row in malformed {
                let Some(doc_id) = &row.doc_id else { continue };
                if self
                    .terminalize_incoherent_pending_request(
                        row,
                        if row.names_another_session() {
                            "filed under another session"
                        } else {
                            "malformed valid_until"
                        },
                        terminalized_incoherent,
                    )
                    .await
                {
                    quarantined_doc_ids.insert(doc_id.clone());
                    reselect = true;
                }
            }
            let mut missing = Vec::new();
            let mut seen_missing = RapidHashSet::new();
            for row in due_parked.iter().chain(pending_candidates.iter().copied()) {
                let (Some(doc_id), Some(agent_did)) =
                    (row.doc_id.as_deref(), row.agent_did.as_deref())
                else {
                    continue;
                };
                if !hydrated_cache.contains_key(doc_id) && seen_missing.insert(doc_id) {
                    missing.push((doc_id, agent_did));
                }
            }
            if !missing.is_empty() {
                self.hydrate_rows_by_agent(&missing, &mut hydrated_cache)
                    .await;
            }
            let mut valid_rows = Vec::with_capacity(due_parked.len() + pending_candidates.len());
            for row in due_parked {
                let Some(HydratedCandidate::Row(hydrated)) =
                    row.doc_id.as_deref().and_then(|id| hydrated_cache.get(id))
                else {
                    continue;
                };
                if hydrated.lifecycle_state == Some(RequestLifecycleState::WaitingForBackend)
                    && AgentRequest::try_from((**hydrated).clone()).is_ok()
                {
                    valid_rows.push((**hydrated).clone());
                }
            }
            for row in pending_candidates {
                let Some(doc_id) = row.doc_id.as_deref() else {
                    continue;
                };
                let hydrated = match hydrated_cache.get(doc_id) {
                    Some(HydratedCandidate::Row(hydrated)) => hydrated.as_ref(),
                    Some(HydratedCandidate::Quarantined) => {
                        quarantined_doc_ids.insert(doc_id.to_owned());
                        reselect = true;
                        continue;
                    }
                    Some(HydratedCandidate::WaitingForGrant | HydratedCandidate::FetchFailed)
                    | None => continue,
                };
                if !is_pending(hydrated) {
                    continue;
                }
                match AgentRequest::try_from(hydrated.clone()) {
                    Ok(_) => valid_rows.push(hydrated.clone()),
                    Err(error) => {
                        self.terminalize_incoherent_pending_request(
                            hydrated,
                            &format!("incoherent durable lineage ({error})"),
                            terminalized_incoherent,
                        )
                        .await;
                        quarantined_doc_ids.insert(doc_id.to_owned());
                        reselect = true;
                    }
                }
            }
            if !reselect {
                return prioritize_aged_background_wakes(valid_rows, now)
                    .into_iter()
                    .map(AgentRequest::try_from)
                    .collect();
            }
        }
    }

    fn managed_agent_for_rejection(
        &self,
        did: &str,
    ) -> Option<&dyn gents_store::identity::NodeIdentity> {
        self.agents
            .iter()
            .find(|identity| identity.did() == did)
            .map(|identity| identity.as_ref())
    }

    async fn terminalize_incoherent_pending_request(
        &self,
        row: &AgentRequestRow,
        error: &str,
        terminalized_incoherent: &mut Vec<String>,
    ) -> bool {
        let Some(agent_did) = row.agent_did.as_deref().filter(|did| !did.is_empty()) else {
            tracing::warn!(
                doc_id = row.doc_id.as_deref().unwrap_or_default(),
                "incoherent AgentRequest has no selected agent; leaving it pending"
            );
            return false;
        };
        let Some(identity) = self.managed_agent_for_rejection(agent_did) else {
            tracing::warn!(
                agent_did,
                "incoherent request Agent signing capability unavailable; leaving it pending"
            );
            return false;
        };
        let failure_reason = format!("request rejected at ingest: {error}");
        match crate::request::admission::terminalize_pending_request_rejection(
            &self.node,
            row.doc_id.as_deref().unwrap_or_default(),
            &self.node_did,
            agent_did,
            identity,
            &failure_reason,
            "terminalize_incoherent_pending_request",
        )
        .await
        {
            Err(persist_error) => tracing::error!(
                doc_id = row.doc_id.as_deref().unwrap_or_default(),
                request_id = %row.request_id,
                error = %gents_protocol::error_chain::ErrorChain(&persist_error),
                "failed to terminalize incoherent AgentRequest",
            ),
            Ok(outcome) if outcome.report() => {
                terminalized_incoherent.push(row.request_id.clone());
                tracing::warn!(
                    doc_id = row.doc_id.as_deref().unwrap_or_default(),
                    request_id = %row.request_id,
                    %error,
                    "terminalized incoherent AgentRequest at watcher ingest",
                );
                return true;
            }
            Ok(_) => {}
        }
        false
    }

    async fn terminalize_malformed_pending_request(&self, row: &MalformedPendingRow) {
        if row.node_did != self.node_did
            || RequestLifecycleState::parse_opt(row.lifecycle_state.as_deref())
                != Some(RequestLifecycleState::Pending)
        {
            return;
        }
        let Some(agent_did) = row.agent_did.as_deref().filter(|did| !did.is_empty()) else {
            tracing::warn!(doc_id = %row.doc_id,
                "malformed AgentRequest has no selected agent; leaving it pending");
            return;
        };
        let Some(identity) = self.managed_agent_for_rejection(agent_did) else {
            tracing::warn!(
                agent_did,
                "malformed request Agent signing capability unavailable; leaving it pending"
            );
            return;
        };
        let reason = "request rejected at ingest: malformed durable AgentRequest row";
        if let Err(error) = crate::request::admission::terminalize_pending_request_rejection(
            &self.node,
            &row.doc_id,
            &self.node_did,
            agent_did,
            identity,
            reason,
            "terminalize_malformed_pending_request",
        )
        .await
        {
            tracing::error!(doc_id = %row.doc_id, error = %gents_protocol::error_chain::ErrorChain(&error),
                "failed to terminalize malformed AgentRequest");
        }
    }
}

/// Wait metadata is owned by the Agent that parked the request, so it is read
/// through that Agent's access.
async fn load_backend_waits(
    access: &gents_store::config_client::ConfigAccess,
    rows: &[AgentRequestRow],
) -> anyhow::Result<Vec<(String, BackendWait)>> {
    let parked_ids: Vec<_> = rows
        .iter()
        .filter(|row| row.lifecycle_state == Some(RequestLifecycleState::WaitingForBackend))
        .filter_map(|row| row.doc_id.as_deref())
        .map(|doc| format!("\"{}\"", gents_store::graphql::escape_graphql_string(doc)))
        .collect();
    if parked_ids.is_empty() {
        return Ok(Vec::new());
    }
    let ids = parked_ids.join(", ");
    let response = access
        .execute(&format!(
            r#"{{ AgentRequestBackendWait(filter: {{ request_doc_id: {{ _in: [{ids}] }} }}) {{ request_doc_id filed_under_ref: _filed_underID retry_at wait_started_at wait_kind }} }}"#
        ))
        .await?;
    let string = |row: &serde_json::Value, name: &str| {
        row.get(name)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    Ok(response
        .pointer("/data/AgentRequestBackendWait")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("backend wait metadata query omitted rows"))?
        .iter()
        .filter(|row| {
            rows.iter().any(|request| {
                request.doc_id.as_deref() == row["request_doc_id"].as_str()
                    && request.node_did.as_deref() == row["filed_under"]["node_did"].as_str()
                    && request.session_id.as_deref() == row["filed_under"]["session_id"].as_str()
            })
        })
        .filter_map(|row| {
            let wait_kind = crate::request::lifecycle::WaitKind::from_persisted(
                row.get("wait_kind").and_then(serde_json::Value::as_str),
            );
            Some((
                string(row, "request_doc_id")?,
                BackendWait {
                    retry_at: string(row, "retry_at"),
                    wait_started_at: string(row, "wait_started_at"),
                    wait_kind,
                },
            ))
        })
        .collect())
}

#[derive(Debug)]
enum HydratedCandidate {
    WaitingForGrant,
    Row(Box<AgentRequestRow>),
    Quarantined,
    FetchFailed,
}

impl HydratedCandidate {
    fn observed(row: AgentRequestRow, owed_marker_visible: Option<bool>) -> Self {
        let expired = preclaim_signal(&row) == PreclaimSignal::Terminal;
        if offers_pending(expired, Some(owed_marker_visible == Some(false))) {
            Self::Row(Box::new(row))
        } else {
            Self::WaitingForGrant
        }
    }
}

#[derive(Debug)]
struct MalformedPendingRow {
    doc_id: String,
    node_did: String,
    lifecycle_state: Option<String>,
    agent_did: Option<String>,
}

fn parse_active_runtime_rows(
    data: Option<&serde_json::Value>,
) -> anyhow::Result<(Vec<AgentRequestRow>, Vec<MalformedPendingRow>)> {
    let value = data
        .and_then(|data| data.get("AgentRequest"))
        .ok_or_else(|| anyhow::anyhow!("request watcher query omitted AgentRequest rows"))?;
    let values = value
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("AgentRequest query result is not an array"))?;
    let mut rows = Vec::with_capacity(values.len());
    let mut malformed = Vec::new();
    for value in values {
        match serde_json::from_value::<AgentRequestRow>(value.clone()) {
            Ok(row) => rows.push(row),
            Err(error) => {
                let string = |name: &str| value.get(name).and_then(serde_json::Value::as_str);
                if let (Some(doc_id), Some(node_did)) = (string("_docID"), string("node_did")) {
                    malformed.push(MalformedPendingRow {
                        doc_id: doc_id.to_string(),
                        node_did: node_did.to_string(),
                        lifecycle_state: string("lifecycle_state").map(str::to_string),
                        agent_did: string("agent_did").map(str::to_string),
                    });
                } else {
                    tracing::warn!(%error, "unattributable malformed AgentRequest row quarantined");
                }
            }
        }
    }
    Ok((rows, malformed))
}

pub fn agent_request_from_mutation_response(
    response: &defra_node::QueryResponse,
    field: &str,
) -> anyhow::Result<Option<AgentRequest>> {
    Ok(
        gents_store::graphql::single_mutation_document(response, field)?
            .cloned()
            .map(serde_json::from_value::<AgentRequestRow>)
            .transpose()?
            .map(AgentRequest::try_from)
            .transpose()?,
    )
}

fn prioritize_aged_background_wakes(
    mut rows: Vec<AgentRequestRow>,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<AgentRequestRow> {
    rows.sort_by_key(|row| !is_aged_background_completion_wakeup(row, now));
    rows
}

/// Reviews borrow the live caller's token ledger. Replaying a pending review
/// would lose that ownership; expired and interrupted reviews still settle
/// through the ordinary preclaim owner.
fn replays_pending_request(purpose: gents_protocol::request_admission::RequestPurpose) -> bool {
    purpose != gents_protocol::request_admission::RequestPurpose::AccessReview
}

fn select_claimable_pending_candidates<'a>(
    rows: &'a [AgentRequestRow],
    quarantined_doc_ids: &RapidHashSet<String>,
    hydrated: &RapidHashMap<String, HydratedCandidate>,
) -> (Vec<&'a AgentRequestRow>, Vec<&'a AgentRequestRow>) {
    let blocked_sessions = rows
        .iter()
        .filter(|row| {
            !row.purpose
                .is_some_and(gents_protocol::request_admission::RequestPurpose::is_auxiliary)
        })
        .filter(|row| !is_pending(row) && !row.names_another_session())
        .filter_map(|row| row.session_id.as_deref())
        .collect::<RapidHashSet<_>>();
    let mut seen_pending_sessions = RapidHashSet::new();
    let mut claimable = Vec::new();
    let mut malformed = Vec::new();

    for row in rows {
        if row
            .doc_id
            .as_deref()
            .is_some_and(|id| quarantined_doc_ids.contains(id))
        {
            continue;
        }
        if !is_pending(row) {
            continue;
        }
        if row.names_another_session() {
            malformed.push(row);
            continue;
        }
        let session_id = row.session_id.as_deref().unwrap_or_default();
        let pending_session_seen = seen_pending_sessions.contains(session_id);
        let session_blocked = blocked_sessions.contains(session_id);
        let auxiliary = row
            .purpose
            .is_some_and(gents_protocol::request_admission::RequestPurpose::is_auxiliary);
        match preclaim_signal(row) {
            PreclaimSignal::Malformed => malformed.push(row),
            signal => {
                let expired = signal == PreclaimSignal::Terminal;
                let replays = expired
                    || (row.purpose.is_some_and(replays_pending_request)
                        && (auxiliary || (!session_blocked && !pending_session_seen)));
                let pending_grant = row.doc_id.as_ref().is_some_and(|id| {
                    matches!(hydrated.get(id), Some(HydratedCandidate::WaitingForGrant))
                });
                if replays
                    && offers_pending(expired, row.relationships_pending)
                    && (expired || !pending_grant)
                {
                    claimable.push(row);
                }
            }
        }
        if !auxiliary {
            seen_pending_sessions.insert(session_id);
        }
    }

    (claimable, malformed)
}

#[cfg(test)]
mod tests {
    use super::{
        parse_active_runtime_rows, prioritize_aged_background_wakes,
        select_claimable_pending_candidates, AgentRequestRow, RapidHashSet,
    };

    fn claimable_pending_rows(data: &serde_json::Value) -> Vec<AgentRequestRow> {
        let (rows, _) = parse_active_runtime_rows(Some(data)).unwrap();
        let (claimable, _) = select_claimable_pending_candidates(
            &rows,
            &RapidHashSet::default(),
            &Default::default(),
        );
        claimable.into_iter().cloned().collect()
    }

    fn versioned_wake_input(session_id: &str) -> serde_json::Value {
        serde_json::json!({
            "queue": {
                "source": "background_completion",
                "policy": "coalesce",
                "key": format!("background_completion:{session_id}"),
                "queued_after_request_id": "parent",
                "background_completion_wake_version": 1
            }
        })
    }

    fn pending_row(
        request_id: &str,
        session_id: &str,
        created_at: &str,
        input: Option<serde_json::Value>,
        execution_origin: &str,
    ) -> serde_json::Value {
        serde_json::json!({
            "_docID": format!("doc-{request_id}"),
            "request_id": request_id,
            "purpose": "normal",
            "node_did": "did:agent:1",
            "agent_did": "default",
            "session_id": session_id,
            "content": "work",
            "input": input,
            "execution_origin": execution_origin,
            "created_at": created_at,
            "lifecycle_state": "pending"
        })
    }

    /// The other request is ahead of the wake in queue order; each row is
    /// created its modeled age before the watcher ranks them.
    #[test]
    fn generated_wake_admission_ranks_through_the_watcher_owner() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-08-12T22:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let created = |age: u64| {
            (now - chrono::Duration::seconds(age as i64))
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        };
        let row = |request_id: &str, session_id: &str, source: &str, age: u64| {
            let wake = source == "background_completion";
            pending_row(
                request_id,
                session_id,
                &created(age),
                (source != "user").then(|| {
                    let mut input = versioned_wake_input(session_id);
                    input["queue"]["source"] = serde_json::json!(source);
                    input
                }),
                if wake { "scheduled" } else { "interactive" },
            )
        };
        gents_lean_vocab::families::contracts_r6_wake_admission::replay(|i| {
            let data = serde_json::json!({
                "AgentRequest": [
                    row("other", "descendant-session", &i.other_source, i.other_age_seconds),
                    row("wake", "parent-session", &i.queue_source, i.wake_age_seconds),
                ]
            });
            let rows = claimable_pending_rows(&data);
            let ranked = prioritize_aged_background_wakes(rows, now);
            assert_eq!(ranked.len(), 2, "{}", i.name);
            gents_lean_vocab::families::contracts_r6_wake_admission::WakeAdmissionOutput {
                legal: ranked[0].request_id == "wake",
            }
        });
    }

    #[test]
    fn generated_interrupt_grants_gate_the_watcher_offer() {
        for case in
            gents_lean_vocab::families::event_delivery_watcher_waits_for_interrupt_grant::cases()
        {
            let input = &case.input;
            let mut row = pending_row(
                "request",
                "session",
                "2026-08-12T21:00:00Z",
                None,
                "interactive",
            );
            if input.expired {
                row["valid_until"] = serde_json::json!("2000-01-01T00:00:00Z");
            }
            let rows = claimable_pending_rows(&serde_json::json!({"AgentRequest":[row]}));
            let mut hydrated = super::RapidHashMap::default();
            hydrated.insert(
                rows[0].doc_id.clone().unwrap(),
                super::HydratedCandidate::observed(
                    rows[0].clone(),
                    input.parent_owed.then_some(input.marker_visible),
                ),
            );
            let (offered, _) =
                select_claimable_pending_candidates(&rows, &RapidHashSet::default(), &hydrated);
            case.check(offered.is_empty());
        }
    }

    #[test]
    fn generated_publication_markers_gate_the_watcher_offer() {
        #[derive(Debug, Clone, Copy, serde::Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum Marker {
            Absent,
            Published,
            Awaited,
        }
        gents_lean_vocab::families::event_delivery_watcher_offers_pending::replay::<Marker>(|i| {
            let mut row = pending_row(
                "request",
                "session",
                "2026-08-12T21:00:00Z",
                None,
                "interactive",
            );
            if i.expired {
                row["valid_until"] = serde_json::json!("2000-01-01T00:00:00Z");
            }
            match i.marker {
                Marker::Absent => {}
                Marker::Published => row["relationships_pending"] = serde_json::json!(false),
                Marker::Awaited => row["relationships_pending"] = serde_json::json!(true),
            }
            let data = serde_json::json!({ "AgentRequest": [row] });
            !claimable_pending_rows(&data).is_empty()
        });
    }

    #[test]
    fn malformed_valid_until_is_never_claimable() {
        let mut row = pending_row(
            "malformed-ttl",
            "solo-session",
            "2026-08-12T21:00:00Z",
            None,
            "interactive",
        );
        row["valid_until"] = serde_json::json!("not-a-timestamp");
        let data = serde_json::json!({ "AgentRequest": [row] });
        let rows = claimable_pending_rows(&data);
        assert!(
            rows.is_empty(),
            "malformed valid_until must never be claimable, got {} row(s)",
            rows.len()
        );
    }

    #[test]
    fn a_pending_review_keeps_its_live_caller_and_does_not_block_chat() {
        let mut review = pending_row(
            "review",
            "session",
            "2026-08-12T21:00:00Z",
            None,
            "interactive",
        );
        review["purpose"] = serde_json::json!("access-review");
        review["caused_by_parent_request_id"] = serde_json::json!("parent");
        review["caused_by_parent_request_doc_id"] = serde_json::json!("doc-parent");
        review["valid_until"] = serde_json::json!("2999-01-01T00:00:00Z");
        let normal = pending_row(
            "normal",
            "session",
            "2026-08-12T21:00:01Z",
            None,
            "interactive",
        );
        let data = serde_json::json!({ "AgentRequest": [review.clone(), normal] });
        let rows = claimable_pending_rows(&data);
        assert_eq!(
            rows.iter()
                .map(|row| row.request_id.as_str())
                .collect::<Vec<_>>(),
            ["normal"]
        );
        review["valid_until"] = serde_json::json!("2000-01-01T00:00:00Z");
        let data = serde_json::json!({ "AgentRequest": [review] });
        let rows = claimable_pending_rows(&data);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].request_id, "review");
    }
}
