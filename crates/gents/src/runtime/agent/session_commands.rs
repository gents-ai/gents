use rapidhash::{HashMapExt, RapidHashMap};
use std::collections::BTreeSet;
use std::sync::Arc;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use defra_node::Node as EmbeddedNode;
use futures::{Stream, StreamExt};
use gents_protocol::session_input_edit::SessionInputEdit;
use nuclei::sync::CancellationToken;
use serde::Deserialize;

pub use gents_automation::triggers::runtime_snapshot::ActiveRuntimeSnapshot as SessionCommandAgentSnapshot;
use gents_store::graphql::escape_graphql_string;
use gents_store::identity::NodeIdentity;
use gents_tools::session_index::{
    classify_sweep_age, decide_sweep, SweepCause, SweepDecision, SweepOwed,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum CommandKind {
    InputEdit,
    GoalControl,
}

impl CommandKind {
    const ALL: [Self; 2] = [Self::InputEdit, Self::GoalControl];
    fn collection(self) -> &'static str {
        match self {
            Self::InputEdit => "AgentSessionInputEdit",
            Self::GoalControl => "AgentSessionGoalControl",
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Sweep {
    Unanswered,
    /// Replication can overwrite a receipt without the command's notification
    /// arriving, so this mode also runs at startup, on resync, and after the
    /// subscription closes.
    Unverified,
}

pub(super) async fn unanswered_commands(
    kind: CommandKind,
    node: &Arc<EmbeddedNode>,
    identity: &dyn NodeIdentity,
    agent_identity: &dyn NodeIdentity,
    sweep: Sweep,
) -> Result<Vec<String>> {
    let collection = kind.collection();
    let (receipt_filter, fields) = match sweep {
        Sweep::Unanswered => (", receipt_json: { _eq: null }", "_docID"),
        Sweep::Unverified => ("", "_docID intent_json receipt_json"),
    };
    let access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        ::identity::Did::new(agent_identity.did())?,
        agent_identity,
    )?;
    let response = access.execute(
        &format!(
            r#"{{ {collection}(filter: {{ node_did: {{ _eq: "{}" }}{receipt_filter} }}) {{ {fields} }} }}"#,
            escape_graphql_string(identity.did())
        ),
    )
    .await?;
    let response: defra_node::QueryResponse = serde_json::from_value(response)?;
    if matches!(sweep, Sweep::Unanswered) {
        #[derive(Deserialize)]
        struct DocIdRow {
            #[serde(rename = "_docID")]
            doc_id: String,
        }
        return Ok(
            gents_store::graphql::rows::<DocIdRow>(&response, collection)?
                .into_iter()
                .map(|row| row.doc_id)
                .collect(),
        );
    }

    #[derive(Deserialize)]
    struct Row {
        #[serde(rename = "_docID")]
        doc_id: String,
        intent_json: Option<String>,
        receipt_json: Option<String>,
    }
    let mut unanswered = Vec::new();
    for row in gents_store::graphql::rows::<Row>(&response, collection)? {
        let Some(intent) = row.intent_json.as_deref() else {
            if row.receipt_json.is_none() {
                unanswered.push(row.doc_id);
            }
            continue;
        };
        let answered = if kind == CommandKind::GoalControl {
            gents_observe::goal::session_goal_control::has_verified_receipt(
                identity,
                intent,
                row.receipt_json.as_deref(),
            )
            .await?
        } else {
            match serde_json::from_str::<SessionInputEdit>(intent) {
                Ok(command) => super::session_input_edit::verified_receipt(
                    identity,
                    &command,
                    row.receipt_json.as_deref(),
                )
                .await?
                .is_some(),
                Err(_) => row.receipt_json.is_some(),
            }
        };
        if !answered {
            unanswered.push(row.doc_id);
        }
    }
    Ok(unanswered)
}

pub(crate) async fn unanswered_goal_commands(
    node: &Arc<EmbeddedNode>,
    runtime: &dyn NodeIdentity,
    agent_identity: &dyn NodeIdentity,
    _sweep: Sweep,
) -> Result<Vec<String>> {
    use gents_protocol::document_query::{
        fields::{agent_session_goal_control as control, agent_session_goal_receipt as receipt},
        Filter, Query, Selection,
    };
    let access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        ::identity::Did::new(agent_identity.did())?,
        agent_identity,
    )?;
    let control_query = Query::select(Selection::doc_id().field(control::INTENT_JSON))
        .filter(
            Filter::eq(control::NODE_DID, runtime.did())
                .and(Filter::eq(control::AGENT_DID, agent_identity.did())),
        )
        .render();
    let control_response = access.read(&control_query).await?;
    let rows = control_response["data"]["AgentSessionGoalControl"]
        .as_array()
        .context("goal command observation omitted rows")?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let command_doc_ids = rows
        .iter()
        .map(|row| {
            row["_docID"]
                .as_str()
                .context("goal command lacks document identity")
        })
        .collect::<Result<Vec<_>>>()?;
    let receipt_query = Query::select(
        Selection::new()
            .field(receipt::COMMAND_DOC_ID)
            .field(receipt::RECEIPT_JSON)
            .field(receipt::RELATIONSHIPS_PENDING),
    )
    .filter(Filter::any_of(
        receipt::COMMAND_DOC_ID,
        command_doc_ids.iter().copied(),
    ))
    .render();
    let receipt_response = access.read(&receipt_query).await?;
    let receipts = receipt_response["data"]["AgentSessionGoalReceipt"]
        .as_array()
        .context("goal receipt observation omitted rows")?;
    let mut receipts_by_command = RapidHashMap::new();
    for receipt in receipts {
        let id = receipt["command_doc_id"]
            .as_str()
            .context("goal receipt lacks command identity")?;
        anyhow::ensure!(
            receipts_by_command
                .insert(
                    id,
                    (
                        receipt["receipt_json"].as_str(),
                        receipt["relationships_pending"] == true
                    )
                )
                .is_none(),
            "goal receipt identity is ambiguous"
        );
    }
    let mut pending = Vec::new();
    for row in rows {
        let doc_id = row["_docID"]
            .as_str()
            .context("goal command lacks document identity")?;
        let (raw_receipt, relationships_pending) = receipts_by_command
            .get(doc_id)
            .copied()
            .unwrap_or((None, false));
        let answered = match row["intent_json"].as_str() {
            Some(intent) => {
                gents_observe::goal::session_goal_control::has_verified_receipt(
                    runtime,
                    intent,
                    raw_receipt,
                )
                .await?
            }
            None => raw_receipt.is_some(),
        };
        if !answered || relationships_pending {
            pending.push(doc_id.to_owned());
        }
    }
    Ok(pending)
}

/// Agent-scoped commands use the active runtime's held signing identities.
pub async fn run_session_command_reconciler(
    node: Arc<EmbeddedNode>,
    identity: Arc<dyn NodeIdentity>,
    agents: nuclei::sync::watch::Receiver<Arc<SessionCommandAgentSnapshot>>,
    cancel: CancellationToken,
) -> Result<()> {
    run_session_command_reconciler_with_agents(
        node,
        identity,
        Some(agents),
        gents_p2p::p2p_reconcile::intervals::DEFAULT_SWEEP,
        cancel,
    )
    .await
}

pub(crate) async fn run_session_command_reconciler_with_agents(
    node: Arc<EmbeddedNode>,
    identity: Arc<dyn NodeIdentity>,
    agents: Option<
        nuclei::sync::watch::Receiver<
            Arc<gents_automation::triggers::runtime_snapshot::ActiveRuntimeSnapshot>,
        >,
    >,
    sweep_interval: std::time::Duration,
    cancel: CancellationToken,
) -> Result<()> {
    let watched = CommandKind::ALL
        .into_iter()
        .map(CommandKind::collection)
        .chain(
            gents_observe::goal::GOAL_OBSERVATION_SOURCES
                .iter()
                .copied(),
        );
    let changes = gents_store::subscription_source::subscribe_collections(&node, watched)?;
    let changes = futures::stream::unfold(changes, |mut changes| async move {
        changes.recv().await.map(|batch| (batch, changes))
    });
    let mut interval = nuclei::time::interval(sweep_interval);
    interval.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Delay);
    let ticks = futures::stream::unfold(interval, |mut interval| async move {
        interval.tick().await;
        Some(((), interval))
    });
    futures::pin_mut!(changes, ticks);
    run_session_command_reconciler_observing(node, identity, cancel, changes, ticks, agents).await
}

fn has_unswept_agent(
    agents: Option<
        &nuclei::sync::watch::Receiver<
            Arc<gents_automation::triggers::runtime_snapshot::ActiveRuntimeSnapshot>,
        >,
    >,
    swept: &BTreeSet<String>,
) -> bool {
    agents.is_some_and(|snapshot| {
        snapshot
            .borrow()
            .watcher_identities()
            .map(|identities| {
                identities
                    .iter()
                    .any(|identity| !swept.contains(identity.did()))
            })
            .unwrap_or(true)
    })
}

pub(crate) async fn run_session_command_reconciler_observing<S, T>(
    node: Arc<EmbeddedNode>,
    identity: Arc<dyn NodeIdentity>,
    cancel: CancellationToken,
    mut changes: S,
    mut ticks: T,
    mut agents: Option<
        nuclei::sync::watch::Receiver<
            Arc<gents_automation::triggers::runtime_snapshot::ActiveRuntimeSnapshot>,
        >,
    >,
) -> Result<()>
where
    S: Stream<Item = events::DocumentChangeBatch> + Unpin,
    T: Stream<Item = ()> + Unpin,
{
    let mut collections = RapidHashMap::new();
    for kind in CommandKind::ALL {
        let collection = node
            .get_collection(kind.collection())?
            .context("session command schema missing")?;
        collections.insert(collection.collection_id, kind);
    }
    let mut goal_sources = RapidHashMap::new();
    for source in gents_observe::goal::GOAL_OBSERVATION_SOURCES {
        let collection = node
            .get_collection(source)?
            .context("goal observation schema missing")?;
        goal_sources.insert(collection.collection_id, source);
    }
    let mut subscription_open = true;
    let mut agents_open = agents.is_some();
    let mut deferred: RapidHashMap<(CommandKind, String, Option<String>), DateTime<Utc>> =
        RapidHashMap::new();
    let mut ids = Vec::new();
    let mut failed = Vec::new();
    let mut full_sweep_owed = false;
    let mut sweep = Some(Sweep::Unverified);
    let mut changed_goals = Vec::new();
    let mut retry_goals: Vec<String> = Vec::new();
    let mut goal_retry_now = false;
    let mut goal_stalled = false;
    let mut covered_goal_agents: BTreeSet<String> = BTreeSet::new();
    let mut last_goal_sweep = nuclei::time::Instant::now();
    let mut goal_owed = SweepOwed::Settled;
    let mut goal_sweep_now = true;
    loop {
        if cancel.is_cancelled() {
            return Ok(());
        }
        if let Some(sweep) = sweep {
            let mut sweep_failed = false;
            for kind in CommandKind::ALL {
                let selected = agents
                    .as_ref()
                    .map(|snapshot| {
                        snapshot
                            .borrow()
                            .agents
                            .iter()
                            .map(|(did, agent)| (did.clone(), agent.agent_identity.clone()))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                for (agent, agent_identity) in selected {
                    anyhow::ensure!(
                        agent_identity.did() == agent,
                        "session command Agent identity differs from snapshot"
                    );
                    let result = match kind {
                        CommandKind::GoalControl => {
                            unanswered_goal_commands(
                                &node,
                                identity.as_ref(),
                                agent_identity.as_ref(),
                                sweep,
                            )
                            .await
                        }
                        CommandKind::InputEdit => {
                            unanswered_commands(
                                kind,
                                &node,
                                identity.as_ref(),
                                agent_identity.as_ref(),
                                sweep,
                            )
                            .await
                        }
                    };
                    match result {
                        Ok(unanswered) => ids.extend(
                            unanswered
                                .into_iter()
                                .map(|id| (kind, id, Some(agent.clone()))),
                        ),
                        Err(error) => {
                            sweep_failed = true;
                            tracing::warn!(agent_did = %agent, collection = kind.collection(), %error, "session command sweep failed");
                        }
                    }
                }
            }
            if matches!(sweep, Sweep::Unverified) {
                full_sweep_owed = sweep_failed;
            }
        }
        ids.sort();
        ids.dedup();
        for (kind, id, actor) in ids.drain(..) {
            if cancel.is_cancelled() {
                return Ok(());
            }
            if !agents.as_ref().is_some_and(|snapshot| {
                actor
                    .as_ref()
                    .is_some_and(|did| snapshot.borrow().agents.contains_key(did))
            }) {
                deferred.remove(&(kind, id, actor));
                continue;
            }
            let processed = match kind {
                CommandKind::InputEdit => {
                    async {
                        let selected = actor
                            .as_deref()
                            .context("session edit lacks its selected Agent")?;
                        let agent_identity = agents
                            .as_ref()
                            .and_then(|snapshot| {
                                snapshot
                                    .borrow()
                                    .agent(selected)
                                    .map(|agent| agent.agent_identity.clone())
                            })
                            .context("session edit Agent identity is unavailable")?;
                        anyhow::ensure!(
                            agent_identity.did() == selected,
                            "session edit Agent identity differs from snapshot"
                        );
                        super::session_input_edit::process_command(
                            &node,
                            &identity,
                            &id,
                            agent_identity.as_ref(),
                        )
                        .await
                    }
                    .await
                }
                CommandKind::GoalControl => {
                    async {
                        let selected = actor
                            .as_deref()
                            .context("goal command lacks its selected agent")?;
                        let agent_identity = agents
                            .as_ref()
                            .and_then(|snapshot| {
                                snapshot
                                    .borrow()
                                    .agent(selected)
                                    .map(|agent| agent.agent_identity.clone())
                            })
                            .context("goal command Agent identity is unavailable")?;
                        anyhow::ensure!(
                            agent_identity.did() == selected,
                            "goal command Agent identity differs from snapshot"
                        );
                        gents_observe::goal::session_goal_control::process_command(
                            &node,
                            &identity,
                            &id,
                            agent_identity.as_ref(),
                            None,
                        )
                        .await
                    }
                    .await
                }
            };
            match processed {
                Ok(Some(issued_at)) => {
                    deferred.insert((kind, id, actor), issued_at);
                }
                Ok(None) => {
                    deferred.remove(&(kind, id.clone(), actor));
                }
                Err(error) => {
                    deferred.remove(&(kind, id.clone(), actor.clone()));
                    tracing::warn!(collection = kind.collection(), command_doc_id = id, %error, "session command could not be processed");
                    failed.push((kind, id, actor));
                }
            }
        }
        let retry_tick = std::mem::take(&mut goal_retry_now);
        if retry_tick {
            goal_stalled = false;
        }
        if goal_sweep_now
            || (!changed_goals.is_empty() && !goal_stalled)
            || (retry_tick && !retry_goals.is_empty())
        {
            changed_goals.sort();
            changed_goals.dedup();
            let identities = match agents
                .as_ref()
                .map(|snapshot| snapshot.borrow().watcher_identities())
            {
                Some(Ok(identities)) => Some(identities),
                Some(Err(error)) => {
                    tracing::warn!(
                        %error,
                        "session goal observations cannot read Agent identities; next tick retries"
                    );
                    goal_owed = SweepOwed::RetryOwed;
                    goal_sweep_now = false;
                    goal_stalled = true;
                    None
                }
                None => Some(Vec::new()),
            };
            if let Some(recovery_identities) = identities {
                let full = goal_sweep_now;
                let swept_agents: BTreeSet<String> = if full {
                    recovery_identities
                        .iter()
                        .map(|identity| identity.did().to_owned())
                        .collect()
                } else {
                    BTreeSet::new()
                };
                let retried = if retry_tick || full {
                    std::mem::take(&mut retry_goals)
                } else {
                    Vec::new()
                };
                match gents_observe::goal::reconcile_goal_observations_with_identities(
                    &node,
                    &identity,
                    &recovery_identities,
                    full,
                    &changed_goals,
                    &retried,
                )
                .await
                {
                    Ok(outcome) => {
                        if full {
                            last_goal_sweep = nuclei::time::Instant::now();
                            goal_owed = SweepOwed::Settled;
                            covered_goal_agents = swept_agents;
                            retry_goals = outcome.unresolved_sessions;
                        } else {
                            goal_stalled = false;
                            retry_goals.extend(outcome.unresolved_sessions);
                            retry_goals.sort();
                            retry_goals.dedup();
                        }
                        goal_sweep_now = false;
                        changed_goals.clear();
                    }
                    Err(error) => {
                        if full {
                            last_goal_sweep = nuclei::time::Instant::now();
                            goal_owed = SweepOwed::RetryOwed;
                            covered_goal_agents = swept_agents;
                            goal_sweep_now = false;
                            changed_goals.clear();
                        } else {
                            goal_stalled = true;
                        }
                        retry_goals.extend(retried);
                        retry_goals.sort();
                        retry_goals.dedup();
                        tracing::warn!(%error, "session goal observations could not be reconciled");
                    }
                }
            }
        }
        let retry = deferred
            .values()
            .min()
            .map(|at| (*at - Utc::now()).to_std().unwrap_or_default());
        sweep = nuclei::select! {
            biased;
            _ = cancel.cancelled() => return Ok(()),
            tick = ticks.next() => {
                anyhow::ensure!(tick.is_some(), "session command sweep clock closed");
                ids.append(&mut failed);
                goal_retry_now = true;
                if has_unswept_agent(agents.as_ref(), &covered_goal_agents) {
                    goal_owed = SweepOwed::RetryOwed;
                }
                let cause = if subscription_open {
                    SweepCause::Tick
                } else {
                    SweepCause::FeedClosed
                };
                let age = classify_sweep_age(last_goal_sweep.elapsed());
                if decide_sweep(cause, goal_owed, age) == SweepDecision::RunFull {
                    goal_sweep_now = true;
                }
                Some(if subscription_open && !full_sweep_owed {
                    Sweep::Unanswered
                } else {
                    Sweep::Unverified
                })
            }
            changed = async {
                match agents.as_mut() {
                    Some(rx) => rx.changed().await.is_ok(),
                    None => std::future::pending().await,
                }
            }, if agents_open => {
                if changed {
                    if has_unswept_agent(agents.as_ref(), &covered_goal_agents) {
                        goal_owed = SweepOwed::RetryOwed;
                        let age = classify_sweep_age(last_goal_sweep.elapsed());
                        goal_sweep_now |= decide_sweep(SweepCause::Tick, goal_owed, age)
                            == SweepDecision::RunFull;
                    }
                    Some(Sweep::Unverified)
                } else {
                    agents_open = false;
                    None
                }
            }
            _ = nuclei::time::sleep(retry.unwrap_or_default()), if retry.is_some() => {
                let now = Utc::now();
                ids.extend(deferred.iter().filter(|(_, at)| **at <= now).map(|(id, _)| id.clone()));
                None
            }
            event = changes.next(), if subscription_open => match event {
                Some(event) => {
                    let mut command_changed = false;
                    let access_only = gents_store::subscription_source::access_changed(&event);
                    for change in event.changes {
                        // Branchable collection-block updates have no document identity.
                        if change.doc_id.is_empty() {
                            continue;
                        }
                        if collections.contains_key(&change.collection_id) {
                            command_changed = true;
                        }
                        if let Some(source) = goal_sources.get(&change.collection_id) {
                            changed_goals.push((*source, change.doc_id));
                        }
                    }
                    if event.resync_required {
                        let cause = if access_only {
                            SweepCause::AccessChanged
                        } else {
                            SweepCause::Overflow
                        };
                        let age = classify_sweep_age(last_goal_sweep.elapsed());
                        if decide_sweep(cause, goal_owed, age) == SweepDecision::RunFull {
                            goal_sweep_now = true;
                        } else if goal_owed != SweepOwed::RetryOwed {
                            goal_owed = SweepOwed::AccessOwed;
                        }
                        Some(Sweep::Unverified)
                    }
                    else if command_changed { Some(Sweep::Unanswered) }
                    else { None }
                }
                None => {
                    subscription_open = false;
                    let age = classify_sweep_age(last_goal_sweep.elapsed());
                    if decide_sweep(SweepCause::FeedClosed, goal_owed, age) == SweepDecision::RunFull
                    {
                        goal_sweep_now = true;
                    }
                    Some(Sweep::Unverified)
                }
            },
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_protocol::goal_control::{
        GoalOperation, GoalRevision, SessionGoalControl, SESSION_GOAL_CONTROL_VERSION,
    };
    use gents_store::config_client::ConfigAccess;

    #[nuclei::test]
    async fn generated_session_command_discovery_uses_held_agent_and_native_visibility() {
        let db = gents_store::test_support::TestStore::start(
            "session-command-discovery",
            gents_observe::lifecycle_hooks::composition(),
        )
        .await;
        let node = db.node.clone();
        let identity = Arc::new(gents_store::test_support::held_runtime_identity(
            db.node_identity.did(),
        ));
        let temp = tempfile::tempdir().unwrap();
        let user =
            gents_store::identity::KeyIdentity::load_or_create(temp.path().join("user.key"), None)
                .unwrap();
        gents_store::test_support::grant_operator_user(&node, identity.as_ref(), &user).await;
        let binding = gents_store::identity::provision_agent_identity(identity.as_ref()).unwrap();
        let agent =
            gents_store::identity::resolve_agent_identity(identity.as_ref(), &binding).unwrap();
        let access = db.client_access(&user);
        let (session_doc_id, agent_doc_id) = access.transact_write("test.sweep.session", |txn| Box::pin(async {
            let root = txn.execute_client_signed_create("mutation($input: NodeMutationInputArg!) { create_Node(input: $input) { _docID } }",
                &serde_json::json!({"input": {"node_did":identity.did()}}), gents_protocol::schemas::NODE).await?;
            let node_doc = gents_store::graphql::created_doc_id(&root, "Node")?;
            let selected = txn.execute_client_signed_create("mutation($input: AgentMutationInputArg!) { create_Agent(input: $input) { _docID } }",
                &serde_json::json!({"input": {"node_did":identity.did(),"agent_did":binding.agent_did,"creation_nonce":binding.creation_nonce,"enabled":true}}), gents_protocol::schemas::AGENT).await?;
            let agent_doc = gents_store::graphql::created_doc_id(&selected, "Agent")?;
            txn.add_resource_relationship("Agent", &agent_doc, "parent", "nodes", &node_doc).await?;
            txn.add_actor_relationship("Agent", &agent_doc, "executor", &::identity::Did::new(agent.did())?).await?;
            let response = txn.execute_client_signed_create("mutation($input: AgentSessionMutationInputArg!) { create_AgentSession(input: $input) { _docID } }",
                &serde_json::json!({"input": gents_store::test_support::filed_input_in_txn(txn, "AgentSession", serde_json::json!({"session_id": "session", "node_did": identity.did(), "requester_did": user.did(), "agent_did": agent.did(), "created_at": "2026-10-10T00:00:00Z", "relationships_pending":false})).await}), gents_protocol::schemas::AGENT_SESSION).await?;
            let session = gents_store::graphql::created_doc_id(&response, "AgentSession")?;
            txn.add_resource_relationship("AgentSession", &session, "parent", "agents", &agent_doc).await?;
            txn.add_actor_relationship("AgentSession", &session, "working_agent", &::identity::Did::new(agent.did())?).await?;
            Ok::<_, anyhow::Error>((session, agent_doc))
        })).await.unwrap();
        let mut command = SessionGoalControl {
            version: SESSION_GOAL_CONTROL_VERSION,
            command_id: "valid-command".into(),
            requester_did: user.did().into(),
            requester_peer_id: None,
            node_did: identity.did().into(),
            agent_did: agent.did().into(),
            agent_doc_id,
            session_id: "session".into(),
            session_doc_id: Some(session_doc_id.clone()),
            issued_at: "2000-01-01T00:00:00Z".into(),
            expires_at: "2100-01-01T00:00:00Z".into(),
            expected: Some(GoalRevision {
                document: "goal-document".into(),
                composite: "goal-commit".into(),
            }),
            operation: GoalOperation::Pause {},
            initial_request: None,
            native_evidence: None,
            signature: Vec::new(),
        };
        command.signature = user
            .sign(&command.signing_payload().unwrap())
            .await
            .unwrap();
        let valid = serde_json::to_string(&command).unwrap();
        let mut expected = access.transact_write("test.sparse_goal_commands", |txn| Box::pin(async {
            let mut ids = Vec::new();
            for (id, intent) in [("incomplete-command", None), ("valid-command", Some(valid.as_str()))] {
                let response = txn.execute_client_signed_create("mutation($input: AgentSessionGoalControlMutationInputArg!) { create_AgentSessionGoalControl(input: $input) { _docID } }",
                    &serde_json::json!({"input": {"command_id": id, "node_did":identity.did(),
                        "requester_did": user.did(), "agent_did": agent.did(),
                        "session_id": "session", "_filed_underID": session_doc_id, "session_doc_id": session_doc_id, "intent_json":intent}}), gents_protocol::schemas::AGENT_SESSION_GOAL_CONTROL).await?;
                let doc = gents_store::graphql::created_doc_id(&response, "AgentSessionGoalControl")?;
                txn.add_resource_relationship("AgentSessionGoalControl", &doc, "parent", "sessions", &session_doc_id).await?;
                txn.add_actor_relationship("AgentSessionGoalControl", &doc, "working_agent", &::identity::Did::new(agent.did())?).await?;
                ids.push(doc);
            }
            Ok::<_, anyhow::Error>(ids)
        })).await.unwrap();
        expected.sort();
        let other_binding =
            gents_store::identity::provision_agent_identity(identity.as_ref()).unwrap();
        access.transact_write("test.sweep.other_agent", |txn| Box::pin(async {
            txn.execute_client_signed_create("mutation($input: AgentMutationInputArg!) { create_Agent(input: $input) { _docID } }",
                &serde_json::json!({"input": {"node_did":identity.did(),"agent_did":other_binding.agent_did,"creation_nonce":other_binding.creation_nonce,"enabled":true}}), gents_protocol::schemas::AGENT).await?;
            Ok::<_, anyhow::Error>(())
        })).await.unwrap();
        let other =
            gents_store::identity::resolve_agent_identity(identity.as_ref(), &other_binding)
                .unwrap();
        let cases = gents_lean_vocab::families::session_input_edit_native_discovery::cases();
        assert!(!cases.is_empty());
        for case in &cases {
            let agent = match case.input.actor.as_str() {
                "agent" => agent.as_ref(),
                "other" => other.as_ref(),
                role => panic!("unknown modeled actor {role}"),
            };
            let access = ConfigAccess::local_managed_agent(
                node.clone(),
                ::identity::Did::new(agent.did()).unwrap(),
                agent,
            )
            .unwrap();
            let query = format!(
                r#"{{ AgentSessionGoalControl(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
                escape_graphql_string(&expected[0])
            );
            let response = access.execute(&query).await.unwrap();
            let response: defra_node::QueryResponse = serde_json::from_value(response)
                .expect("decode native session-command query response");
            let visible = !gents_store::graphql::rows::<serde_json::Value>(
                &response,
                "AgentSessionGoalControl",
            )
            .unwrap()
            .is_empty();
            let mut actual =
                unanswered_goal_commands(&node, identity.as_ref(), agent, Sweep::Unverified)
                    .await
                    .unwrap();
            actual.sort();
            assert!(
                actual.is_empty() || actual == expected,
                "unanswered commands are listed whole or not at all: {actual:?}"
            );
            case.check(
                gents_lean_vocab::families::session_input_edit_native_discovery::DiscoveryOutput {
                    visible,
                    selected: actual == expected,
                },
            );
        }
        node.shutdown().await.expect("node shutdown");
    }
}
