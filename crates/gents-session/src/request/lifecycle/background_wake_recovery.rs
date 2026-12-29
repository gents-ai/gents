use std::collections::BTreeSet;

use anyhow::{Context, Result};
#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::row::AgentRequestRow;

use crate::request::lifecycle::materialize::{
    build_signed_request, ParentLink, RequestIdentity, RequestSigner, RequestSpec, RetryLink,
};
use crate::request::lifecycle::ExecutionOrigin;
use gents_protocol::background_completion::BACKGROUND_COMPLETION_WAKE_PROMPT;
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn, ConfigClientError};
use gents_store::graphql::escape_graphql_string;

use super::queue::{row_queue, RequestQueue};
#[cfg(feature = "embedded-node")]
use super::{BackgroundWakeRedriveReport, RequestLifecycle};
use crate::request::scoped_scan::{collect_scoped_scans, ActorScan};

const BACKGROUND_WAKE_REDRIVE_BATCH_LIMIT: usize = 64;
const BACKGROUND_WAKE_RETRY_BASE_SECONDS: i64 = 5;
const BACKGROUND_WAKE_RETRY_MAX_SECONDS: i64 = 60;

#[derive(Debug, Clone, PartialEq, Eq)]
enum RedriveOutcome {
    Created { request_id: String },
    AlreadyCreated,
    Coalesced,
    Deferred,
    Ineligible,
}

pub(super) fn verify_background_wake_retry(
    parent: &AgentRequestRow,
    retry: &AgentRequestRow,
    node_did: &str,
    requester: &str,
) -> Result<()> {
    let parent_doc = required_str(parent.doc_id.as_deref(), "_docID")?;
    anyhow::ensure!(
        parent.lifecycle_state == Some(RequestLifecycleState::Failed)
            && parent
                .input
                .as_ref()
                .is_some_and(super::is_background_completion_request)
            && retry.retry_parent_request.as_deref() == Some(parent.request_id.as_str())
            && retry.retry_parent_request_doc_id.as_deref() == Some(parent_doc)
            && retry.caused_by_parent_request_doc_id.as_deref() == Some(parent_doc),
        "background retry does not name its physical failed wake"
    );
    gents_store::identity::request_receipt::verify_runtime_local_control_receipt(
        retry,
        node_did,
        &parent.request_id,
        requester,
    )?;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum BackgroundWakeRetryReadError {
    #[error("reading the background wake retry failed")]
    Read(#[from] ConfigClientError),
    #[error("decoding the background wake retry failed")]
    Decode(#[source] anyhow::Error),
}

pub async fn load_background_wake_retry(
    access: &ConfigAccess,
    failed: &AgentRequestRow,
) -> Result<Option<String>, BackgroundWakeRetryReadError> {
    use gents_protocol::document_query::{
        fields::agent_request as fields, filed_under_session, Filter, Query, Selection,
    };
    let (Some(doc), Some(node), Some(session), Some(requester), Some(agent)) = (
        failed.doc_id.as_deref(),
        failed.node_did.as_deref(),
        failed.session_id.as_deref(),
        failed.requester_did.as_deref(),
        failed.agent_did.as_deref(),
    ) else {
        return Ok(None);
    };
    let rendered = Query::select(Selection::owned(
        gents_protocol::request_admission::SIGNED_REQUEST_FIELDS,
    ))
    .filter(Filter::eq(
        fields::RETRY_KEY,
        background_wake_retry_key(doc),
    ))
    .filter(Filter::eq(fields::NODE_DID, node))
    .filter(Filter::eq(fields::SESSION_ID, session))
    .filter(filed_under_session(node, session))
    .filter(Filter::eq(fields::REQUESTER_DID, requester))
    .filter(Filter::eq(fields::AGENT_DID, agent))
    .limit(2)
    .render();
    let response = access.read(&rendered).await?;
    let rows = agent_request_rows(&response["data"], "AgentRequest")
        .map_err(BackgroundWakeRetryReadError::Decode)?;
    match rows.as_slice() {
        [retry]
            if retry.input == failed.input
                && verify_background_wake_retry(failed, retry, node, requester).is_ok() =>
        {
            Ok(retry.doc_id.clone())
        }
        _ => Ok(None),
    }
}

fn background_wake_retry_key(doc_id: &str) -> String {
    format!("retry:doc:{doc_id}")
}

#[cfg(feature = "embedded-node")]
impl RequestLifecycle {
    pub async fn redrive_failed_background_wakeups_with_identities(
        node: &std::sync::Arc<EmbeddedNode>,
        node_did: &str,
        identities: &[std::sync::Arc<dyn gents_store::identity::NodeIdentity>],
    ) -> Result<BackgroundWakeRedriveReport> {
        let accesses = super::recovery::configured_agent_accesses(node, node_did, identities)?;
        let (candidates, successors, pending) = load_candidates(node_did, &accesses).await?;
        let mut report = BackgroundWakeRedriveReport {
            scanned: candidates.len(),
            ..Default::default()
        };
        let successor_parents = successors
            .into_iter()
            .filter_map(|row: AgentRequestRow| {
                clean(row.retry_parent_request_doc_id).zip(row.session_id)
            })
            .collect::<BTreeSet<_>>();
        let pending_keys = pending
            .into_iter()
            .filter_map(|row: AgentRequestRow| {
                let key = automated_queue_key(row_queue(&row)?);
                row.session_id.zip(key)
            })
            .collect::<BTreeSet<_>>();

        let mut needs_pin = Vec::new();
        for candidate in candidates {
            let Some(queue_key) = background_queue_key(&candidate)? else {
                report.ineligible += 1;
                continue;
            };
            if successor_parents.contains(&(
                required_str(candidate.doc_id.as_deref(), "_docID")?.to_owned(),
                required_str(candidate.session_id.as_deref(), "session_id")?.to_owned(),
            )) {
                report.already_redriven += 1;
                continue;
            }
            needs_pin.push((candidate, queue_key));
        }

        let pins = load_candidate_pins(&accesses, &needs_pin).await?;
        let mut with_budget = Vec::with_capacity(needs_pin.len());
        for (candidate, queue_key) in needs_pin {
            let doc_id = required_str(candidate.doc_id.as_deref(), "_docID")?;
            let Some(pin) = pins.get(doc_id).copied() else {
                report.deferred += 1;
                continue;
            };
            let retry_count = required_i64(candidate.retry_count, "retry_count")?;
            if !crate::request::retry_budget::successor_budget_remains(true, retry_count, pin) {
                report.ineligible += 1;
                continue;
            }
            with_budget.push((candidate, queue_key, pin));
        }

        let now = chrono::Utc::now();
        let eligibility = load_candidate_eligibility(&accesses, &with_budget, now).await?;
        let mut evaluated = Vec::with_capacity(with_budget.len());
        for (candidate, queue_key, pin) in with_budget {
            let doc_id = required_str(candidate.doc_id.as_deref(), "_docID")?;
            let Some(el) = eligibility.get(doc_id).copied() else {
                report.deferred += 1;
                continue;
            };
            let pending_sibling = pending_keys.contains(&(
                required_str(candidate.session_id.as_deref(), "session_id")?.to_string(),
                queue_key,
            ));
            let backoff_due = retry_is_due(&candidate, now)?;
            let decision = super::wake_eligibility::redrive_candidate_decision(
                true,
                el.session_exists,
                el.session_open,
                el.is_session_head,
                el.has_unacknowledged_notifications,
                el.parent_failed,
                el.explicitly_resumed,
                pending_sibling,
                backoff_due,
                el.usage_limit_standing,
            );
            match decision {
                super::wake_eligibility::RedriveDecision::Ineligible => {
                    report.ineligible += 1;
                    continue;
                }
                super::wake_eligibility::RedriveDecision::Coalesced => {
                    report.coalesced += 1;
                    continue;
                }
                super::wake_eligibility::RedriveDecision::Deferred => {
                    report.deferred += 1;
                    continue;
                }
                super::wake_eligibility::RedriveDecision::Redriven => {
                    evaluated.push((candidate, pin, decision));
                }
            }
        }

        let (selected, has_more_eligible) = super::wake_eligibility::select_redrive_batch(
            BACKGROUND_WAKE_REDRIVE_BATCH_LIMIT,
            evaluated,
            |(candidate, _, _)| {
                candidate
                    .session_id
                    .as_deref()
                    .unwrap_or_default()
                    .to_owned()
            },
            |(_, _, decision)| *decision,
        );
        report.has_more_eligible = has_more_eligible;

        for (candidate, pin, _) in selected {
            let agent_did = candidate
                .agent_did
                .as_deref()
                .context("wake is missing agent DID")?;
            let access = accesses
                .get(agent_did)
                .context("wake agent signer unavailable")?;
            let signer = identities
                .iter()
                .find(|identity| identity.did() == agent_did)
                .context("wake identity unavailable")?;
            match redrive_one(access, signer.as_ref(), &candidate, pin).await {
                Ok(RedriveOutcome::Created { request_id }) => {
                    report.redriven += 1;
                    tracing::info!(
                        source_request_id = %candidate.request_id,
                        request_id,
                        session_id = required_str(candidate.session_id.as_deref(), "session_id")?,
                        retry_count = required_i64(candidate.retry_count, "retry_count")? + 1,
                        max_retries = ?pin,
                        "redrove failed background-completion wake"
                    );
                }
                Ok(RedriveOutcome::AlreadyCreated) => report.already_redriven += 1,
                Ok(RedriveOutcome::Coalesced) => report.coalesced += 1,
                Ok(RedriveOutcome::Deferred) => report.deferred += 1,
                Ok(RedriveOutcome::Ineligible) => report.ineligible += 1,
                Err(error) => {
                    report.failed += 1;
                    tracing::warn!(
                        request_id = %candidate.request_id,
                        session_id = required_str(candidate.session_id.as_deref(), "session_id")?,
                        error = ?error,
                        "failed to redrive background-completion wake"
                    );
                }
            }
        }
        Ok(report)
    }
}

fn failed_candidates_query(node_did: &str, agent_did: &str) -> String {
    format!(
        r#"{{
            failed: AgentRequest(filter: {{
                node_did: {{ _eq: "{node_did}" }},
                agent_did: {{ _eq: "{agent_did}" }},
                lifecycle_state: {{ _eq: "{failed}" }},
                execution_origin: {{ _eq: "scheduled" }}
            }}, order: [{{ terminalized_at: ASC }}, {{ request_id: ASC }}]) {{
                _docID request_id node_did requester_did agent_did session_id
                filed_under {{ node_did session_id }}
                retry_root_request input
                request_hop retry_count
                created_at terminalized_at
            }}
        }}"#,
        failed = RequestLifecycleState::Failed.as_str(),
    )
}

const WAKE_CONTEXT_CHUNK_SIZE: usize = 64;

fn quoted_id_list(values: &[&str]) -> String {
    values
        .iter()
        .map(|value| format!("\"{}\"", escape_graphql_string(value)))
        .collect::<Vec<_>>()
        .join(", ")
}

fn actor_wake_context_query(
    node_did: &str,
    agent_did: &str,
    candidate_doc_ids: &[&str],
    candidate_sessions: &[&str],
) -> String {
    let doc_ids = quoted_id_list(candidate_doc_ids);
    let sessions = quoted_id_list(candidate_sessions);
    format!(
        r#"{{
            successors: AgentRequest(filter: {{
                node_did: {{ _eq: "{node_did}" }},
                agent_did: {{ _eq: "{agent_did}" }},
                retry_parent_request_doc_id: {{ _in: [{doc_ids}] }}
            }}) {{ _docID request_id node_did session_id filed_under {{ node_did session_id }} retry_parent_request_doc_id }}
            pending: AgentRequest(filter: {{
                node_did: {{ _eq: "{node_did}" }},
                agent_did: {{ _eq: "{agent_did}" }},
                lifecycle_state: {{ _eq: "{pending}" }},
                session_id: {{ _in: [{sessions}] }}
            }}) {{ _docID request_id node_did session_id filed_under {{ node_did session_id }} requester_did input }}
        }}"#,
        pending = RequestLifecycleState::Pending.as_str(),
    )
}

struct ActorWakes {
    failed: Vec<AgentRequestRow>,
    successors: Vec<AgentRequestRow>,
    pending: Vec<AgentRequestRow>,
}

#[cfg(feature = "embedded-node")]
async fn load_candidates(
    node_did: &str,
    accesses: &std::collections::BTreeMap<String, gents_store::config_client::ConfigAccess>,
) -> Result<(
    Vec<AgentRequestRow>,
    Vec<AgentRequestRow>,
    Vec<AgentRequestRow>,
)> {
    let node_did = escape_graphql_string(node_did);
    let mut scans = Vec::with_capacity(accesses.len());
    for (actor, access) in accesses {
        scans.push(ActorScan {
            actor: actor.clone(),
            outcome: scan_actor_wakes(&node_did, actor, access).await,
        });
    }
    let collected = collect_scoped_scans(accesses.keys().map(String::as_str), scans);
    for failure in &collected.failures {
        tracing::warn!(
            agent_did = %failure.actor,
            cause = ?failure.cause,
            "background wake scan failed for this actor; its wakes wait for a later tick"
        );
    }
    let mut failed = Vec::new();
    let mut successors = Vec::new();
    let mut pending = Vec::new();
    let mut seen_failed = BTreeSet::new();
    let mut seen_successors = BTreeSet::new();
    let mut seen_pending = BTreeSet::new();
    for (_, wakes) in collected.scanned {
        append_unique_rows(&mut failed, &mut seen_failed, wakes.failed)?;
        append_unique_rows(&mut successors, &mut seen_successors, wakes.successors)?;
        append_unique_rows(&mut pending, &mut seen_pending, wakes.pending)?;
    }
    failed.sort_by(|a, b| {
        a.terminalized_at
            .cmp(&b.terminalized_at)
            .then_with(|| a.request_id.cmp(&b.request_id))
    });
    for candidate in &failed {
        validate_failed_wake(candidate)?;
    }
    Ok((failed, successors, pending))
}

#[cfg(feature = "embedded-node")]
async fn scan_actor_wakes(
    node_did: &str,
    actor: &str,
    access: &gents_store::config_client::ConfigAccess,
) -> Result<ActorWakes> {
    let agent_did = escape_graphql_string(actor);
    let failed_response = access
        .execute(&failed_candidates_query(node_did, &agent_did))
        .await?;
    let failed_data = failed_response
        .get("data")
        .context("background wake query has no data")?;
    anyhow::ensure!(
        failed_data.get("failed").is_some(),
        "background wake scan omitted this actor's rows"
    );
    let mut wakes = ActorWakes {
        failed: agent_request_rows(failed_data, "failed")?,
        successors: Vec::new(),
        pending: Vec::new(),
    };
    let mut wake_doc_ids = BTreeSet::new();
    let mut wake_sessions = BTreeSet::new();
    for row in &wakes.failed {
        if background_queue_key(row).ok().flatten().is_some() {
            if let Some(doc_id) = row.doc_id.as_deref() {
                wake_doc_ids.insert(doc_id.to_owned());
            }
            if let Some(session_id) = row.session_id.as_deref() {
                wake_sessions.insert(session_id.to_owned());
            }
        }
    }
    if wake_doc_ids.is_empty() || wake_sessions.is_empty() {
        return Ok(wakes);
    }
    let doc_id_list: Vec<&str> = wake_doc_ids.iter().map(String::as_str).collect();
    let session_list: Vec<&str> = wake_sessions.iter().map(String::as_str).collect();
    let max_chunks = doc_id_list
        .len()
        .div_ceil(WAKE_CONTEXT_CHUNK_SIZE)
        .max(session_list.len().div_ceil(WAKE_CONTEXT_CHUNK_SIZE));
    for chunk_idx in 0..max_chunks {
        let doc_start = (chunk_idx * WAKE_CONTEXT_CHUNK_SIZE).min(doc_id_list.len());
        let doc_end = (doc_start + WAKE_CONTEXT_CHUNK_SIZE).min(doc_id_list.len());
        let doc_chunk = if doc_start < doc_end {
            &doc_id_list[doc_start..doc_end]
        } else {
            &doc_id_list[..1]
        };
        let sess_start = (chunk_idx * WAKE_CONTEXT_CHUNK_SIZE).min(session_list.len());
        let sess_end = (sess_start + WAKE_CONTEXT_CHUNK_SIZE).min(session_list.len());
        let sess_chunk = if sess_start < sess_end {
            &session_list[sess_start..sess_end]
        } else {
            &session_list[..1]
        };
        let context_response = access
            .execute(&actor_wake_context_query(
                node_did, &agent_did, doc_chunk, sess_chunk,
            ))
            .await?;
        let context_data = context_response
            .get("data")
            .context("background wake context query has no data")?;
        anyhow::ensure!(
            ["successors", "pending"]
                .iter()
                .all(|name| context_data.get(name).is_some()),
            "background wake scan omitted this actor's context rows"
        );
        wakes
            .successors
            .extend(agent_request_rows(context_data, "successors")?);
        wakes
            .pending
            .extend(agent_request_rows(context_data, "pending")?);
    }
    Ok(wakes)
}

fn append_unique_rows(
    target: &mut Vec<AgentRequestRow>,
    seen: &mut BTreeSet<String>,
    rows: Vec<AgentRequestRow>,
) -> Result<()> {
    for row in rows.into_iter().filter(|row| !row.names_another_session()) {
        let doc_id = row
            .doc_id
            .as_ref()
            .context("background wake request is missing _docID")?;
        if seen.insert(doc_id.clone()) {
            target.push(row);
        }
    }
    Ok(())
}

fn required_str<'a>(value: Option<&'a str>, field: &str) -> Result<&'a str> {
    value.ok_or_else(|| anyhow::anyhow!("failed background wake is missing {field}"))
}

fn required_i64(value: Option<i64>, field: &str) -> Result<i64> {
    value.ok_or_else(|| anyhow::anyhow!("failed background wake is missing {field}"))
}

fn validate_failed_wake(candidate: &AgentRequestRow) -> Result<()> {
    required_str(candidate.doc_id.as_deref(), "_docID")?;
    required_str(candidate.node_did.as_deref(), "node_did")?;
    required_str(candidate.agent_did.as_deref(), "agent_did")?;
    required_str(candidate.session_id.as_deref(), "session_id")?;
    required_i64(candidate.retry_count, "retry_count")?;
    candidate
        .request_hop
        .map(u32::try_from)
        .transpose()
        .context("failed background wake request_hop must fit in u32")?;
    Ok(())
}

fn clean(value: Option<String>) -> Option<String> {
    value.and_then(|value| (!value.trim().is_empty()).then_some(value))
}

fn automated_queue_key(queue: &RequestQueue) -> Option<String> {
    (queue.source == gents_protocol::request_input::QueueSource::BackgroundCompletion
        && queue.policy == gents_protocol::request_input::QueuePolicy::Coalesce)
        .then(|| clean(queue.key.clone()))
        .flatten()
}

/// The wake's pin as its Node signed it, read as the wake's own Agent.
#[cfg(test)]
async fn candidate_pin(
    accesses: &std::collections::BTreeMap<String, gents_store::config_client::ConfigAccess>,
    candidate: &AgentRequestRow,
) -> Result<Option<i64>> {
    let agent_did = required_str(candidate.agent_did.as_deref(), "agent_did")?;
    let access = accesses
        .get(agent_did)
        .context("wake agent signer unavailable")?;
    Ok(crate::request::retry_budget::read_pin(
        access,
        required_str(candidate.node_did.as_deref(), "node_did")?,
        required_str(candidate.doc_id.as_deref(), "_docID")?,
    )
    .await?)
}

/// Batches Node-signed retry-budget pin lookups per `(agent_did, node_did)` so
/// surviving candidates issue one query per actor rather than one per row.
/// Maps each candidate whose Agent's pins were read to its pin (`None` when it
/// holds none); a candidate left out waits for a later tick.
#[cfg(feature = "embedded-node")]
async fn load_candidate_pins(
    accesses: &std::collections::BTreeMap<String, gents_store::config_client::ConfigAccess>,
    candidates: &[(AgentRequestRow, String)],
) -> Result<rapidhash::RapidHashMap<String, Option<i64>>> {
    let mut grouped: std::collections::BTreeMap<(&str, &str), Vec<&str>> =
        std::collections::BTreeMap::new();
    for (candidate, _) in candidates {
        let agent_did = required_str(candidate.agent_did.as_deref(), "agent_did")?;
        let node_did = required_str(candidate.node_did.as_deref(), "node_did")?;
        let doc_id = required_str(candidate.doc_id.as_deref(), "_docID")?;
        grouped
            .entry((agent_did, node_did))
            .or_default()
            .push(doc_id);
    }
    let mut scans = Vec::with_capacity(grouped.len());
    for ((agent_did, node_did), doc_ids) in &grouped {
        let access = accesses
            .get(*agent_did)
            .context("wake agent signer unavailable")?;
        let outcome = crate::request::retry_budget::read_pins_batch(access, node_did, doc_ids)
            .await
            .map(|read| {
                doc_ids
                    .iter()
                    .map(|doc_id| ((*doc_id).to_owned(), read.get(*doc_id).copied()))
                    .collect::<Vec<_>>()
            });
        scans.push(ActorScan {
            actor: (*agent_did).to_owned(),
            outcome,
        });
    }
    let collected = collect_scoped_scans(grouped.keys().map(|(agent_did, _)| *agent_did), scans);
    for failure in &collected.failures {
        tracing::warn!(
            agent_did = %failure.actor,
            cause = ?failure.cause,
            "background wake pin read failed for this actor; its wakes wait for a later tick"
        );
    }
    Ok(collected
        .scanned
        .into_iter()
        .flat_map(|(_, pins)| pins)
        .collect())
}

#[derive(Debug, Clone, Copy)]
struct CandidateEligibility {
    session_exists: bool,
    session_open: bool,
    is_session_head: bool,
    has_unacknowledged_notifications: bool,
    parent_failed: bool,
    explicitly_resumed: bool,
    usage_limit_standing: bool,
}

#[cfg(feature = "embedded-node")]
async fn load_candidate_eligibility(
    accesses: &std::collections::BTreeMap<String, gents_store::config_client::ConfigAccess>,
    candidates: &[(AgentRequestRow, String, Option<i64>)],
    now: chrono::DateTime<chrono::Utc>,
) -> Result<rapidhash::RapidHashMap<String, CandidateEligibility>> {
    if candidates.is_empty() {
        return Ok(rapidhash::RapidHashMap::default());
    }
    let mut grouped: std::collections::BTreeMap<&str, Vec<&AgentRequestRow>> =
        std::collections::BTreeMap::new();
    for (candidate, _, _) in candidates {
        let agent_did = required_str(candidate.agent_did.as_deref(), "agent_did")?;
        grouped.entry(agent_did).or_default().push(candidate);
    }
    let mut scans = Vec::with_capacity(grouped.len());
    for (agent_did, rows) in &grouped {
        let access = accesses
            .get(*agent_did)
            .context("wake agent signer unavailable")?;
        let outcome = async {
            let mut actor_results = Vec::with_capacity(rows.len());
            for candidate in rows {
                let doc_id = required_str(candidate.doc_id.as_deref(), "_docID")?.to_owned();
                let node_did = required_str(candidate.node_did.as_deref(), "node_did")?.to_owned();
                let session_id =
                    required_str(candidate.session_id.as_deref(), "session_id")?.to_owned();
                let requester_did = candidate.requester_did.clone();
                let request_id = candidate.request_id.clone();
                let created_at = candidate.created_at.clone();
                let agent_did_owned = (*agent_did).to_owned();
                match access
                    .transact_readonly("lifecycle.background_wake_eligibility", |txn| {
                        let doc_id = doc_id.clone();
                        let node_did = node_did.clone();
                        let agent_did = agent_did_owned.clone();
                        let session_id = session_id.clone();
                        let requester_did = requester_did.clone();
                        let request_id = request_id.clone();
                        let created_at = created_at.clone();
                        Box::pin(async move {
                            evaluate_candidate_eligibility_in_txn(
                                txn,
                                &EligibilityTarget {
                                    doc_id: &doc_id,
                                    request_id: &request_id,
                                    node_did: &node_did,
                                    agent_did: &agent_did,
                                    session_id: &session_id,
                                    requester_did: requester_did.as_deref(),
                                    created_at: created_at.as_deref(),
                                    now,
                                },
                            )
                            .await
                        })
                    })
                    .await
                {
                    Ok(el) => actor_results.push((doc_id, el)),
                    Err(error) => {
                        tracing::warn!(
                            doc_id = %doc_id,
                            agent_did = %agent_did,
                            error = ?error,
                            "background wake eligibility read failed; candidate waits for a later tick"
                        );
                    }
                }
            }
            Ok::<_, anyhow::Error>(actor_results)
        }
        .await;
        scans.push(ActorScan {
            actor: (*agent_did).to_owned(),
            outcome,
        });
    }
    let collected = collect_scoped_scans(grouped.keys().copied(), scans);
    for failure in &collected.failures {
        tracing::warn!(
            agent_did = %failure.actor,
            cause = ?failure.cause,
            "background wake eligibility read failed for this actor; its wakes wait for a later tick"
        );
    }
    Ok(collected
        .scanned
        .into_iter()
        .flat_map(|(_, rows)| rows)
        .collect())
}

#[cfg(feature = "embedded-node")]
struct EligibilityTarget<'a> {
    doc_id: &'a str,
    request_id: &'a str,
    node_did: &'a str,
    agent_did: &'a str,
    session_id: &'a str,
    requester_did: Option<&'a str>,
    created_at: Option<&'a str>,
    now: chrono::DateTime<chrono::Utc>,
}

#[cfg(feature = "embedded-node")]
async fn evaluate_candidate_eligibility_in_txn(
    txn: &ConfigApplyTxn<'_>,
    target: &EligibilityTarget<'_>,
) -> Result<CandidateEligibility> {
    let originating_parent =
        super::wake_eligibility::resolve_originating_parent_doc_id_in_txn(txn, target.doc_id)
            .await?;
    let parent_ctx = super::wake_eligibility::load_parent_wake_context_in_txn(
        txn,
        target.node_did,
        target.session_id,
        target.requester_did,
        originating_parent.as_deref(),
    )
    .await?;
    if !parent_ctx.session_exists || !parent_ctx.session_open {
        return Ok(CandidateEligibility {
            session_exists: parent_ctx.session_exists,
            session_open: parent_ctx.session_open,
            is_session_head: false,
            has_unacknowledged_notifications: false,
            parent_failed: parent_ctx.parent_blocks_wake(),
            explicitly_resumed: parent_ctx.parent_has_later_active_or_completed_turn,
            usage_limit_standing: false,
        });
    }
    let head =
        crate::session::load_latest_request_in_txn(txn, target.node_did, target.session_id, None)
            .await?;
    let is_session_head = head.is_some_and(|head| {
        head.observed.request_doc_id == target.doc_id
            && head.observed.request_id == target.request_id
    });
    let has_unacknowledged_notifications = if is_session_head {
        super::wake_eligibility::session_has_unacknowledged_notifications_in_txn(
            txn,
            target.node_did,
            target.session_id,
            target.requester_did,
            Some(target.doc_id),
            target.created_at,
        )
        .await?
    } else {
        false
    };
    let usage_limit_standing = if is_session_head && has_unacknowledged_notifications {
        gents_inference::usage_refusal::request_usage_limit_standing_in_txn(
            txn,
            target.node_did,
            target.session_id,
            target.agent_did,
            target.doc_id,
            target.now,
        )
        .await?
    } else {
        false
    };
    Ok(CandidateEligibility {
        session_exists: parent_ctx.session_exists,
        session_open: parent_ctx.session_open,
        is_session_head,
        has_unacknowledged_notifications,
        parent_failed: parent_ctx.parent_blocks_wake(),
        explicitly_resumed: parent_ctx.parent_has_later_active_or_completed_turn,
        usage_limit_standing,
    })
}

pub(super) fn background_queue_key(candidate: &AgentRequestRow) -> Result<Option<String>> {
    let own_key = gents_protocol::request_input::QueueSource::BackgroundCompletion
        .queue_key(required_str(candidate.session_id.as_deref(), "session_id")?);
    Ok(candidate
        .input
        .as_ref()
        .and_then(|input| input.queue.as_ref())
        .and_then(automated_queue_key)
        .filter(|key| *key == own_key))
}

fn eligible_queue_key(candidate: &AgentRequestRow, pin: Option<i64>) -> Result<Option<String>> {
    let retry_count = required_i64(candidate.retry_count, "retry_count")?;
    if !crate::request::retry_budget::successor_budget_remains(true, retry_count, pin) {
        return Ok(None);
    }
    background_queue_key(candidate)
}

pub fn background_wake_retry_delay(retry_count: i64) -> chrono::Duration {
    let exponent = u32::try_from(retry_count.max(0))
        .unwrap_or(u32::MAX)
        .min(30);
    let multiplier = 1_i64.checked_shl(exponent).unwrap_or(i64::MAX);
    chrono::Duration::seconds(
        BACKGROUND_WAKE_RETRY_BASE_SECONDS
            .saturating_mul(multiplier)
            .min(BACKGROUND_WAKE_RETRY_MAX_SECONDS),
    )
}

pub fn background_wake_next_retry_at(
    terminalized_at: Option<&str>,
    retry_count: i64,
) -> Option<chrono::DateTime<chrono::Utc>> {
    let terminalized_at = chrono::DateTime::parse_from_rfc3339(terminalized_at?)
        .ok()?
        .with_timezone(&chrono::Utc);
    Some(terminalized_at + background_wake_retry_delay(retry_count))
}

fn retry_is_due(candidate: &AgentRequestRow, now: chrono::DateTime<chrono::Utc>) -> Result<bool> {
    Ok(background_wake_next_retry_at(
        candidate.terminalized_at.as_deref(),
        required_i64(candidate.retry_count, "retry_count")?,
    )
    .is_none_or(|next_retry_at| next_retry_at <= now))
}

#[cfg(feature = "embedded-node")]
async fn redrive_one(
    access: &gents_store::config_client::ConfigAccess,
    signer: &dyn gents_store::identity::NodeIdentity,
    candidate: &AgentRequestRow,
    pin: Option<i64>,
) -> Result<RedriveOutcome> {
    let request_id = uuid::Uuid::new_v4().to_string();
    let request_id = &request_id;
    access
        .transact_idempotent(
            gents_store::config_client::IdempotentTransactionRetry::Standard,
            "lifecycle.background_wake_redrive",
            move |txn| {
                Box::pin(async move {
                    redrive_in_transaction(txn, signer, candidate, pin, request_id).await
                })
            },
        )
        .await
}

#[cfg(feature = "embedded-node")]
async fn redrive_in_transaction(
    txn: &ConfigApplyTxn<'_>,
    signer: &dyn gents_store::identity::NodeIdentity,
    candidate: &AgentRequestRow,
    pin: Option<i64>,
    request_id: &str,
) -> Result<RedriveOutcome> {
    let retry_key = background_wake_retry_key(required_str(candidate.doc_id.as_deref(), "_docID")?);
    let response = txn
        .execute(&precondition_query(candidate, &retry_key)?)
        .await?;
    let data = response.get("data").context("redrive query has no data")?;
    if !agent_request_rows(data, "successor")?.is_empty() {
        return Ok(RedriveOutcome::AlreadyCreated);
    }
    let sources = agent_request_rows(data, "source")?;
    let Some(current) = sources.first().filter(|_| sources.len() == 1) else {
        return Ok(RedriveOutcome::Ineligible);
    };
    if current.request_id != candidate.request_id
        || current.session_id != candidate.session_id
        || current.requester_did != candidate.requester_did
        || current.node_did != candidate.node_did
        || current.agent_did != candidate.agent_did
        || eligible_queue_key(current, pin)?.is_none()
    {
        return Ok(RedriveOutcome::Ineligible);
    }
    let candidate = current;
    let queue_key = eligible_queue_key(candidate, pin)?.context("wake became ineligible")?;
    let node_did = required_str(candidate.node_did.as_deref(), "node_did")?;
    let session_id = required_str(candidate.session_id.as_deref(), "session_id")?;
    let marker =
        crate::session::interrupt_marker::read_for_session_in_txn(txn, node_did, session_id)
            .await?;
    for row in agent_request_rows(data, "pending")?.iter().filter(|row| {
        row_queue(row)
            .and_then(automated_queue_key)
            .is_some_and(|key| key == queue_key)
    }) {
        let drained = marker.as_ref().is_some_and(|marker| {
            crate::session::interrupt_marker::wake_drained_at_claim(
                row.interrupt_generation,
                marker.generation,
            )
        });
        if !drained {
            return Ok(RedriveOutcome::Coalesced);
        }
        crate::request::interrupt::interrupt_pending_in_txn(
            txn,
            RequestLifecycleState::Pending,
            required_str(row.doc_id.as_deref(), "_docID")?,
            node_did,
            &row.request_id,
            crate::request::interrupt::INTERRUPT_DRAIN_REASON,
        )
        .await?;
    }

    let source_doc_id = required_str(candidate.doc_id.as_deref(), "_docID")?;
    let agent_did = required_str(candidate.agent_did.as_deref(), "agent_did")?;
    let eligibility = evaluate_candidate_eligibility_in_txn(
        txn,
        &EligibilityTarget {
            doc_id: source_doc_id,
            request_id: &candidate.request_id,
            node_did,
            agent_did,
            session_id,
            requester_did: candidate.requester_did.as_deref(),
            created_at: candidate.created_at.as_deref(),
            now: chrono::Utc::now(),
        },
    )
    .await?;
    match super::wake_eligibility::redrive_candidate_decision(
        true,
        eligibility.session_exists,
        eligibility.session_open,
        eligibility.is_session_head,
        eligibility.has_unacknowledged_notifications,
        eligibility.parent_failed,
        eligibility.explicitly_resumed,
        false,
        true,
        eligibility.usage_limit_standing,
    ) {
        super::wake_eligibility::RedriveDecision::Redriven => {}
        super::wake_eligibility::RedriveDecision::Deferred => return Ok(RedriveOutcome::Deferred),
        super::wake_eligibility::RedriveDecision::Coalesced => {
            return Ok(RedriveOutcome::Coalesced)
        }
        super::wake_eligibility::RedriveDecision::Ineligible => {
            return Ok(RedriveOutcome::Ineligible)
        }
    }
    // Lean `CausalHop.continuation_preserves_hop`: the retried wake copies
    // the session's current hop.
    let hop = crate::session::load_session_current_hop_in_txn(txn, node_did, session_id).await?;
    let create = build_redrive_request(candidate, request_id, &retry_key, hop, signer).await?;
    let doc_id = super::runtime_publication::publish(txn, &create).await?;
    crate::request::interrupt::record_wake_generation_in_txn(txn, &doc_id, marker.as_ref()).await?;
    let response = txn
        .execute(&format!(
            "{{ AgentRequest(docIDs: [\"{}\"]) {{ {} }} }}",
            escape_graphql_string(&doc_id),
            gents_protocol::row::AGENT_REQUEST_FIELDS,
        ))
        .await?;
    let rows: Vec<AgentRequestRow> =
        serde_json::from_value(response["data"]["AgentRequest"].clone())?;
    let [row] = rows.as_slice() else {
        anyhow::bail!("background wake successor is unavailable")
    };
    let created = gents_protocol::row::AgentRequest::try_from(row.clone())?;
    let successor = crate::session::load_latest_request_in_txn(txn, node_did, session_id, None)
        .await?
        .context("background wake successor is missing")?;
    anyhow::ensure!(
        successor.observed.request_doc_id == created.doc_id
            && successor.observed.request_id == created.request_id,
        "background wake successor is not the canonical request head"
    );
    // The observation never supplies retry authority; reopening remains the
    // claim owner's responsibility.
    anyhow::ensure!(
        crate::session::advance_session_request_observation_in_txn(
            txn,
            &successor,
            &created.content,
            &created.created_at,
        )
        .await?,
        "background wake successor observation was not advanced"
    );
    Ok(RedriveOutcome::Created {
        request_id: request_id.to_string(),
    })
}

fn agent_request_rows(data: &serde_json::Value, name: &str) -> Result<Vec<AgentRequestRow>> {
    serde_json::from_value(
        data.get(name)
            .cloned()
            .with_context(|| format!("query omitted {name}"))?,
    )
    .with_context(|| format!("decoding {name} AgentRequest rows"))
}

fn precondition_query(candidate: &AgentRequestRow, retry_key: &str) -> Result<String> {
    let doc_id = escape_graphql_string(required_str(candidate.doc_id.as_deref(), "_docID")?);
    let node_did = escape_graphql_string(required_str(candidate.node_did.as_deref(), "node_did")?);
    let session_id =
        escape_graphql_string(required_str(candidate.session_id.as_deref(), "session_id")?);
    let retry_key = escape_graphql_string(retry_key);
    Ok(format!(
        r#"{{
            source: AgentRequest(filter: {{
                _docID: {{ _eq: "{doc_id}" }}, node_did: {{ _eq: "{node_did}" }},
                lifecycle_state: {{ _eq: "{failed}" }},
                execution_origin: {{ _eq: "scheduled" }}
            }}, limit: 2) {{ {request_fields} retry_count retry_root_request }}
            successor: AgentRequest(
                filter: {{ filed_under: {{ node_did: {{ _eq: "{node_did}" }}, session_id: {{ _eq: "{session_id}" }} }}, retry_key: {{ _eq: "{retry_key}" }} }}, limit: 1
            ) {{ request_id _docID }}
            pending: AgentRequest(filter: {{
                filed_under: {{ node_did: {{ _eq: "{node_did}" }}, session_id: {{ _eq: "{session_id}" }} }}, session_id: {{ _eq: "{session_id}" }}, node_did: {{ _eq: "{node_did}" }},
                lifecycle_state: {{ _eq: "{pending}" }}
            }}) {{ request_id input }}
        }}"#,
        request_fields = gents_protocol::row::AGENT_REQUEST_FIELDS,
        failed = RequestLifecycleState::Failed.as_str(),
        pending = RequestLifecycleState::Pending.as_str()
    ))
}

async fn build_redrive_request(
    candidate: &AgentRequestRow,
    request_id: &str,
    retry_key: &str,
    hop: u32,
    signer: &dyn gents_store::identity::NodeIdentity,
) -> Result<gents_protocol::request_admission::AgentRequestCreate> {
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let retry_root = candidate
        .retry_root_request
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(&candidate.request_id);
    let node_did = required_str(candidate.node_did.as_deref(), "node_did")?;
    let agent_did = required_str(candidate.agent_did.as_deref(), "agent_did")?;
    let session_id = required_str(candidate.session_id.as_deref(), "session_id")?;
    let doc_id = required_str(candidate.doc_id.as_deref(), "_docID")?;
    let retry_count = required_i64(candidate.retry_count, "retry_count")?;
    let admission =
        gents_protocol::request_admission::AgentRequestAdmissionRecord::runtime_local_control(
            agent_did,
            &candidate.request_id,
        );
    let parent_link = ParentLink {
        depth: hop,
        parent_request_id: candidate.request_id.clone(),
        parent_request_doc_id: doc_id.to_string(),
        ..Default::default()
    };
    let identity = RequestIdentity {
        requester_did: candidate.requester_did.clone(),
        request_id: request_id.to_string(),
        node_did: node_did.to_string(),
        agent_did: agent_did.to_string(),
        session_id: session_id.to_string(),
        content: BACKGROUND_COMPLETION_WAKE_PROMPT.to_string(),
        execution_origin: ExecutionOrigin::Scheduled,
        created_at: now.clone(),
    };
    let spec = RequestSpec {
        parent: Some(parent_link),
        retry: Some(RetryLink {
            parent_request_id: Some(candidate.request_id.clone()),
            parent_request_doc_id: Some(doc_id.to_string()),
            root_request_id: retry_root.to_string(),
            retry_count: retry_count + 1,
        }),
        input: candidate.input.clone().unwrap_or_default(),
        retry_key: Some(retry_key.to_string()),
        ..RequestSpec::new(
            gents_protocol::request_admission::RequestPurpose::Normal,
            identity,
            admission,
        )
    };
    build_signed_request(spec, RequestSigner::Identity(signer)).await
}

#[cfg(test)]
mod pushdown_tests;

#[cfg(test)]
mod rows_conformance;
