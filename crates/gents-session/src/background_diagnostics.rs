use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::row::AgentRequestRow;
use serde::{Deserialize, Serialize};

use crate::request::lifecycle::is_background_completion_request;
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;

const WAKE_SCAN_LIMIT: usize = 1024;
const NOTIFICATION_SCAN_LIMIT: usize = 4096;
/// Lean `BackgroundCompletion.Diagnostics.retainedSettledLimit`.
const RETAINED_SETTLED_EPOCHS: usize = 16;

fn is_zero(value: &usize) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackgroundCompletionDiagnostics {
    pub scanned_wakes: usize,
    pub scanned_notifications: usize,
    pub scan_truncated: bool,
    pub pending_notifications: usize,
    pub acknowledged_notifications: usize,
    pub stranded_notifications: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oldest_pending_age_seconds: Option<i64>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub omitted_settled_epochs: usize,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub epoch_counts_by_state: BTreeMap<String, usize>,
    pub epochs: Vec<BackgroundCompletionEpochDiagnostic>,
}

/// Lean `BackgroundCompletion.Diagnostics.EpochDisposition`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EpochDisposition {
    Acknowledged,
    AcknowledgedBySuccessor,
    Active,
    RetryScheduled,
    Pending,
    Exhausted,
    RetryIneligibleNotLatest,
    RetryBackoff,
    Interrupted,
    Superseded,
    TerminalUnacknowledged,
}

impl EpochDisposition {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Acknowledged => "acknowledged",
            Self::AcknowledgedBySuccessor => "acknowledged_by_successor",
            Self::Active => "active",
            Self::RetryScheduled => "retry_scheduled",
            Self::Pending => "pending",
            Self::Exhausted => "exhausted",
            Self::RetryIneligibleNotLatest => "retry_ineligible_not_latest",
            Self::RetryBackoff => "retry_backoff",
            Self::Interrupted => "interrupted",
            Self::Superseded => "superseded",
            Self::TerminalUnacknowledged => "terminal_unacknowledged",
        }
    }

    pub fn is_stranded(self) -> bool {
        matches!(
            self,
            Self::Exhausted | Self::RetryIneligibleNotLatest | Self::TerminalUnacknowledged
        )
    }

    pub fn is_settled(self) -> bool {
        matches!(
            self,
            Self::Acknowledged
                | Self::AcknowledgedBySuccessor
                | Self::Interrupted
                | Self::Superseded
        )
    }

    pub fn counts_as_pending(self) -> bool {
        !self.is_settled()
    }
}

/// Lean `BackgroundCompletion.Diagnostics.classifyEpoch`.
pub fn classify_epoch(
    acknowledged: bool,
    completed_in_chain: bool,
    latest_state: Option<RequestLifecycleState>,
    retry_count_gt_zero: bool,
    budget_exhausted: bool,
    is_latest: bool,
) -> EpochDisposition {
    if acknowledged && completed_in_chain {
        EpochDisposition::Acknowledged
    } else if acknowledged {
        EpochDisposition::AcknowledgedBySuccessor
    } else {
        match latest_state {
            Some(
                RequestLifecycleState::Claimed
                | RequestLifecycleState::Processing
                | RequestLifecycleState::WaitingForBackend
                | RequestLifecycleState::ResumingBackend,
            ) => EpochDisposition::Active,
            Some(
                RequestLifecycleState::Pending | RequestLifecycleState::WorkspaceBindingPending,
            ) => {
                if retry_count_gt_zero {
                    EpochDisposition::RetryScheduled
                } else {
                    EpochDisposition::Pending
                }
            }
            Some(RequestLifecycleState::Failed) => {
                if budget_exhausted {
                    EpochDisposition::Exhausted
                } else if !is_latest {
                    EpochDisposition::RetryIneligibleNotLatest
                } else {
                    EpochDisposition::RetryBackoff
                }
            }
            Some(RequestLifecycleState::Interrupted) => EpochDisposition::Interrupted,
            Some(RequestLifecycleState::Superseded) => EpochDisposition::Superseded,
            Some(RequestLifecycleState::Completed | RequestLifecycleState::Dead) | None => {
                EpochDisposition::TerminalUnacknowledged
            }
        }
    }
}

/// Lean `BackgroundCompletion.Diagnostics.retainEpochs`.
pub fn retain_epochs<T, F>(entries: Vec<T>, is_settled: F) -> (Vec<T>, usize)
where
    F: Fn(&T) -> bool,
{
    let mut kept = Vec::with_capacity(entries.len());
    let mut settled_kept = 0usize;
    let mut omitted_settled = 0usize;
    for entry in entries {
        if is_settled(&entry) {
            if settled_kept < RETAINED_SETTLED_EPOCHS {
                settled_kept += 1;
                kept.push(entry);
            } else {
                omitted_settled += 1;
            }
        } else {
            kept.push(entry);
        }
    }
    (kept, omitted_settled)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackgroundCompletionEpochDiagnostic {
    pub root_request_id: String,
    pub active_request_id: String,
    pub session_id: String,
    pub coalescing_key: String,
    pub state: String,
    pub attempt_count: i64,
    pub retry_count: i64,
    pub max_retries: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_through_sequence: Option<i64>,
    pub notification_count: usize,
    pub acknowledged_notification_count: usize,
    pub attempted_notification_keys: Vec<String>,
    pub acknowledged_notification_keys: Vec<String>,
    pub pending_notification_keys: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_age_seconds: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_failure: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_retry_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claimed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminalized_at: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct NotificationRow {
    message_key: String,
    request_doc_id: Option<String>,
}

pub async fn load_background_completion_diagnostics(
    access: &ConfigAccess,
    node_did: &str,
) -> Result<BackgroundCompletionDiagnostics> {
    load_background_completion_diagnostics_scoped(access, node_did, None).await
}

pub async fn load_background_completion_diagnostics_for_session(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
) -> Result<BackgroundCompletionDiagnostics> {
    load_background_completion_diagnostics_scoped(access, node_did, Some(session_id)).await
}

async fn load_background_completion_diagnostics_scoped(
    access: &ConfigAccess,
    node_did: &str,
    session_id: Option<&str>,
) -> Result<BackgroundCompletionDiagnostics> {
    let query = diagnostics_query(node_did, session_id);
    access
        .transact_readonly("background_completion.diagnostics", |txn| {
            let query = &query;
            Box::pin(async move {
                let response = txn.execute(query).await?;
                let data = response
                    .get("data")
                    .context("background completion diagnostics has no data")?;
                let wakes: Vec<AgentRequestRow> = serde_json::from_value(
                    data.get("wakes")
                        .cloned()
                        .context("diagnostics omitted wakes")?,
                )
                .context("decoding background completion wakes")?;
                let notifications: Vec<NotificationRow> = if let Some(session_id) = session_id {
                    let wake_doc_ids = wakes
                        .iter()
                        .filter(|wake| {
                            wake.input
                                .as_ref()
                                .is_some_and(is_background_completion_request)
                        })
                        .filter_map(|wake| wake.doc_id.as_deref())
                        .collect::<BTreeSet<_>>();
                    if wake_doc_ids.is_empty() {
                        Vec::new()
                    } else {
                        let notifications_query = notification_query(
                            node_did,
                            session_id,
                            wake_doc_ids.into_iter().collect::<Vec<_>>().as_slice(),
                        );
                        let response = txn.execute(&notifications_query).await?;
                        let data = response.get("data").context(
                            "background completion diagnostics has no notification data",
                        )?;
                        serde_json::from_value(
                            data.get("notifications")
                                .cloned()
                                .context("diagnostics omitted notifications")?,
                        )
                        .context("decoding background completion notifications")?
                    }
                } else {
                    serde_json::from_value(
                        data.get("notifications")
                            .cloned()
                            .context("diagnostics omitted notifications")?,
                    )
                    .context("decoding background completion notifications")?
                };
                let mut sessions = BTreeSet::new();
                for wake in &wakes {
                    let session_id = wake
                        .session_id
                        .as_deref()
                        .filter(|id| !id.trim().is_empty())
                        .with_context(|| {
                            format!(
                                "background completion wake {} has no session_id",
                                wake.request_id
                            )
                        })?;
                    if wake
                        .input
                        .as_ref()
                        .is_some_and(is_background_completion_request)
                    {
                        sessions.insert(session_id);
                    }
                }
                let session_ids = sessions.into_iter().map(str::to_owned).collect::<Vec<_>>();
                let heads =
                    crate::session::load_latest_requests_in_txn(txn, node_did, &session_ids, None)
                        .await?
                        .into_iter()
                        .map(|(session_id, head)| (session_id, head.observed.request_doc_id))
                        .collect::<BTreeMap<_, _>>();
                let wake_doc_ids = wakes
                    .iter()
                    .filter_map(|wake| wake.doc_id.as_deref())
                    .collect::<Vec<_>>();
                let pins =
                    crate::request::retry_budget::read_pins_in_txn(txn, node_did, &wake_doc_ids)
                        .await?;
                Ok(summarize(wakes, notifications, heads, pins, Utc::now()))
            })
        })
        .await
}

fn diagnostics_query(node_did: &str, session_id: Option<&str>) -> String {
    let escaped_node_did = escape_graphql_string(node_did);
    let session_filter = session_id
        .map(|session_id| {
            format!(
                r#"session_id: {{ _eq: "{session}" }}, filed_under: {{ node_did: {{ _eq: "{escaped_node_did}" }}, session_id: {{ _eq: "{session}" }} }},"#,
                session = escape_graphql_string(session_id)
            )
        })
        .unwrap_or_default();
    let notifications = if session_id.is_none() {
        format!(
            r#"notifications: AgentMessage(filter: {{
                node_did: {{ _eq: "{escaped_node_did}" }},
                message_key: {{ _like: "background-completion-notification:%" }}
            }}, order: {{ created_at: DESC }}, limit: {NOTIFICATION_SCAN_LIMIT}) {{
                message_key request_doc_id
            }}"#
        )
    } else {
        String::new()
    };
    format!(
        r#"{{
            wakes: AgentRequest(filter: {{
                node_did: {{ _eq: "{escaped_node_did}" }},
                {session_filter}
                execution_origin: {{ _eq: "scheduled" }}
            }}, order: [{{ created_at: DESC }}, {{ request_id: DESC }}], limit: {WAKE_SCAN_LIMIT}) {{
                _docID request_id session_id retry_root_request input lifecycle_state
                failure_reason created_at claimed_at terminalized_at
                retry_count background_completion_input_through_sequence
                background_completion_notification_keys_json
            }}
            {notifications}
        }}"#
    )
}

fn notification_query(node_did: &str, session_id: &str, request_doc_ids: &[&str]) -> String {
    let filed = gents_protocol::session::filed_under_filter(node_did, session_id);
    let node_did = escape_graphql_string(node_did);
    let request_doc_ids = request_doc_ids
        .iter()
        .map(|doc_id| format!("\"{}\"", escape_graphql_string(doc_id)))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        r#"{{
            notifications: AgentMessage(filter: {{
                node_did: {{ _eq: "{node_did}" }},
                request_doc_id: {{ _in: [{request_doc_ids}] }}, {filed},
                message_key: {{ _like: "background-completion-notification:%" }}
            }}, order: {{ created_at: DESC }}, limit: {NOTIFICATION_SCAN_LIMIT}) {{
                message_key request_doc_id
            }}
        }}"#
    )
}

fn summarize(
    wakes: Vec<AgentRequestRow>,
    notifications: Vec<NotificationRow>,
    latest_request_by_session: BTreeMap<String, String>,
    retry_pins: BTreeMap<String, i64>,
    now: DateTime<Utc>,
) -> BackgroundCompletionDiagnostics {
    let scanned_wakes = wakes.len();
    let scanned_notifications = notifications.len();
    let wakes = wakes
        .into_iter()
        .filter(|wake| {
            wake.input
                .as_ref()
                .is_some_and(is_background_completion_request)
        })
        .collect::<Vec<_>>();
    let roots_by_request_doc = wakes
        .iter()
        .filter_map(|wake| {
            wake.doc_id
                .as_ref()
                .map(|doc_id| (doc_id.clone(), retry_root(wake).to_string()))
        })
        .collect::<BTreeMap<_, _>>();
    let mut notifications_by_root = BTreeMap::<String, BTreeSet<String>>::new();
    let mut notifications_by_request_doc = BTreeMap::<String, BTreeSet<String>>::new();
    for notification in notifications {
        if !gents_protocol::background_completion::is_background_completion_notification_message_key(
            &notification.message_key,
        ) {
            continue;
        }
        let Some(root) = notification
            .request_doc_id
            .as_deref()
            .and_then(|request_doc_id| roots_by_request_doc.get(request_doc_id))
        else {
            continue;
        };
        notifications_by_root
            .entry(root.clone())
            .or_default()
            .insert(notification.message_key.clone());
        notifications_by_request_doc
            .entry(notification.request_doc_id.unwrap_or_default())
            .or_default()
            .insert(notification.message_key);
    }

    let mut acknowledged_by_identity = BTreeMap::<(String, String), BTreeSet<String>>::new();
    let mut attempted_by_root = BTreeMap::<String, BTreeSet<String>>::new();
    for wake in &wakes {
        let identity = wake_identity(wake);
        let root = retry_root(wake).to_string();
        let mut attempted = snapshot_keys(wake);
        if attempted.is_empty() {
            attempted.extend(
                notifications_by_request_doc
                    .get(wake.doc_id.as_deref().unwrap_or_default())
                    .into_iter()
                    .flatten()
                    .cloned(),
            );
        }
        attempted_by_root
            .entry(root)
            .or_default()
            .extend(attempted.iter().cloned());
        if request_completed(wake) {
            acknowledged_by_identity
                .entry(identity)
                .or_default()
                .extend(attempted);
        }
    }

    let mut wakes_by_root = BTreeMap::<String, Vec<AgentRequestRow>>::new();
    for wake in wakes {
        wakes_by_root
            .entry(retry_root(&wake).to_string())
            .or_default()
            .push(wake);
    }
    let mut diagnostics = BackgroundCompletionDiagnostics {
        scanned_wakes,
        scanned_notifications,
        scan_truncated: scanned_wakes >= WAKE_SCAN_LIMIT
            || scanned_notifications >= NOTIFICATION_SCAN_LIMIT,
        ..Default::default()
    };
    let mut classified_epochs: Vec<(EpochDisposition, BackgroundCompletionEpochDiagnostic)> =
        Vec::new();
    for (root_request_id, mut chain) in wakes_by_root {
        chain.sort_by(|left, right| wake_rank(left).cmp(&wake_rank(right)));
        let latest = chain.last().expect("wake chain is non-empty");
        let notification_keys = notifications_by_root
            .get(&root_request_id)
            .cloned()
            .unwrap_or_default();
        let notification_count = notification_keys.len();
        let acknowledged_keys = acknowledged_by_identity
            .get(&wake_identity(latest))
            .cloned()
            .unwrap_or_default();
        let acknowledged_notification_keys = notification_keys
            .intersection(&acknowledged_keys)
            .cloned()
            .collect::<Vec<_>>();
        let pending_notification_keys = notification_keys
            .difference(&acknowledged_keys)
            .cloned()
            .collect::<Vec<_>>();
        let acknowledged_notification_count = acknowledged_notification_keys.len();
        let pending_notification_count = notification_count - acknowledged_notification_count;
        let completed_in_chain = chain.iter().any(request_completed);
        let acknowledged =
            notification_count > 0 && acknowledged_notification_count == notification_count;
        let pending_age_seconds = (!acknowledged)
            .then(|| parse_time(chain.first().and_then(|wake| wake.created_at.as_deref())))
            .flatten()
            .map(|created_at| now.signed_duration_since(created_at).num_seconds().max(0));
        let retry_count = latest.retry_count.unwrap_or_default().max(0);
        let max_retries = latest
            .doc_id
            .as_ref()
            .and_then(|doc_id| retry_pins.get(doc_id))
            .copied()
            .unwrap_or_default()
            .max(0);
        let latest_failed = request_failed(latest);
        let retry_is_latest = latest_request_by_session
            .get(latest.session_id.as_deref().expect("validated session_id"))
            .is_some_and(|request_doc_id| latest.doc_id.as_ref() == Some(request_doc_id));
        let next_retry = (latest_failed && retry_count < max_retries && retry_is_latest)
            .then(|| {
                crate::request::lifecycle::background_wake_next_retry_at(
                    latest.terminalized_at.as_deref(),
                    retry_count,
                )
            })
            .flatten();
        let disposition = classify_epoch(
            acknowledged,
            completed_in_chain,
            wake_lifecycle_state(latest),
            retry_count > 0,
            retry_count >= max_retries,
            retry_is_latest,
        );
        let state = disposition.as_str();
        let stranded = pending_notification_count > 0 && disposition.is_stranded();
        let pending_age_seconds = if disposition.counts_as_pending() {
            pending_age_seconds
        } else {
            None
        };
        let counted_pending = if disposition.counts_as_pending() {
            pending_notification_count
        } else {
            0
        };

        diagnostics.pending_notifications += counted_pending;
        diagnostics.acknowledged_notifications += acknowledged_notification_count;
        diagnostics.stranded_notifications += usize::from(stranded) * pending_notification_count;
        diagnostics.oldest_pending_age_seconds =
            match (diagnostics.oldest_pending_age_seconds, pending_age_seconds) {
                (Some(left), Some(right)) => Some(left.max(right)),
                (None, Some(age)) => Some(age),
                (current, None) => current,
            };
        *diagnostics
            .epoch_counts_by_state
            .entry(state.to_string())
            .or_default() += 1;
        classified_epochs.push((
            disposition,
            BackgroundCompletionEpochDiagnostic {
                root_request_id: root_request_id.clone(),
                active_request_id: latest.request_id.clone(),
                session_id: latest.session_id.clone().expect("validated session_id"),
                coalescing_key: latest
                    .input
                    .as_ref()
                    .and_then(|input| input.queue.as_ref())
                    .and_then(|queue| queue.key.clone())
                    .unwrap_or_default(),
                state: state.to_string(),
                attempt_count: retry_count + 1,
                retry_count,
                max_retries,
                input_through_sequence: latest.background_completion_input_through_sequence,
                notification_count,
                acknowledged_notification_count,
                attempted_notification_keys: attempted_by_root
                    .remove(&root_request_id)
                    .unwrap_or_default()
                    .into_iter()
                    .collect(),
                acknowledged_notification_keys,
                pending_notification_keys,
                pending_age_seconds,
                last_failure: chain
                    .iter()
                    .rev()
                    .find(|wake| request_failed(wake))
                    .and_then(|wake| non_empty(wake.failure_reason.clone())),
                next_retry_at: next_retry.map(|timestamp| timestamp.to_rfc3339()),
                created_at: latest.created_at.clone(),
                claimed_at: latest.claimed_at.clone(),
                terminalized_at: latest.terminalized_at.clone(),
            },
        ));
    }
    classified_epochs.sort_by(|(_, left), (_, right)| {
        right
            .pending_age_seconds
            .cmp(&left.pending_age_seconds)
            .then_with(|| right.created_at.cmp(&left.created_at))
            .then_with(|| left.root_request_id.cmp(&right.root_request_id))
    });
    let (kept_epochs, omitted_settled_epochs) =
        retain_epochs(classified_epochs, |(disposition, _)| {
            disposition.is_settled()
        });
    diagnostics.epochs = kept_epochs.into_iter().map(|(_, epoch)| epoch).collect();
    diagnostics.omitted_settled_epochs = omitted_settled_epochs;
    diagnostics
}

fn retry_root(wake: &AgentRequestRow) -> &str {
    wake.retry_root_request
        .as_deref()
        .map(str::trim)
        .filter(|root| !root.is_empty())
        .unwrap_or(&wake.request_id)
}

fn wake_identity(wake: &AgentRequestRow) -> (String, String) {
    (
        wake.session_id.clone().expect("validated session_id"),
        wake.input
            .as_ref()
            .and_then(|input| input.queue.as_ref())
            .and_then(|queue| queue.key.clone())
            .unwrap_or_default(),
    )
}

fn snapshot_keys(wake: &AgentRequestRow) -> BTreeSet<String> {
    let Some(json) = wake.background_completion_notification_keys_json.as_deref() else {
        return BTreeSet::new();
    };
    serde_json::from_str::<Vec<String>>(json)
        .unwrap_or_default()
        .into_iter()
        .filter(|key| {
            gents_protocol::background_completion::is_background_completion_notification_message_key(
                key,
            )
        })
        .collect()
}

fn wake_rank(wake: &AgentRequestRow) -> (i64, &str, &str) {
    (
        wake.retry_count.unwrap_or_default(),
        wake.created_at.as_deref().unwrap_or(""),
        &wake.request_id,
    )
}

fn wake_lifecycle_state(wake: &AgentRequestRow) -> Option<RequestLifecycleState> {
    wake.lifecycle_state
}

fn request_completed(wake: &AgentRequestRow) -> bool {
    wake_lifecycle_state(wake) == Some(RequestLifecycleState::Completed)
}

fn request_failed(wake: &AgentRequestRow) -> bool {
    wake_lifecycle_state(wake) == Some(RequestLifecycleState::Failed)
}

fn parse_time(value: Option<&str>) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value?)
        .ok()
        .map(|timestamp| timestamp.with_timezone(&Utc))
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input() -> gents_protocol::request_input::RequestInput {
        serde_json::from_value(serde_json::json!({"queue":{"source":"background_completion","policy":"coalesce","key":"parent-1","queued_after_request_id":"parent-1","background_completion_wake_version":1}})).unwrap()
    }

    fn wake(
        request_id: &str,
        root: Option<&str>,
        state: &str,
        retry_count: i64,
    ) -> AgentRequestRow {
        AgentRequestRow {
            request_id: request_id.to_string(),
            purpose: Some(gents_protocol::request_admission::RequestPurpose::Normal),
            session_id: Some("session-1".to_string()),
            retry_root_request: root.map(ToOwned::to_owned),
            input: Some(input()),
            doc_id: Some(format!("physical-{request_id}")),
            lifecycle_state: Some(
                RequestLifecycleState::parse(state).expect("valid test lifecycle state"),
            ),
            failure_reason: (state == "failed").then(|| "provider unavailable".to_string()),
            created_at: Some(format!("2026-08-12T00:00:0{retry_count}Z")),
            claimed_at: (state != "pending").then(|| "2026-08-12T00:00:03Z".to_string()),
            terminalized_at: (state == "failed").then(|| "2026-08-12T00:00:05Z".to_string()),
            retry_count: Some(retry_count),
            background_completion_input_through_sequence: Some(1),
            background_completion_notification_keys_json: Some(
                r#"["background-completion-notification:child-1:agent"]"#.to_string(),
            ),
            ..Default::default()
        }
    }

    /// The pins `summarize` reads, every listed wake pinned at `max_retries`.
    fn budget(request_ids: &[&str], max_retries: i64) -> BTreeMap<String, i64> {
        request_ids
            .iter()
            .map(|id| (format!("physical-{id}"), max_retries))
            .collect()
    }

    fn notification(request_id: &str, suffix: &str) -> NotificationRow {
        NotificationRow {
            message_key: format!("background-completion-notification:{suffix}:agent"),
            request_doc_id: Some(format!("physical-{request_id}")),
        }
    }

    fn head(request_id: &str) -> BTreeMap<String, String> {
        BTreeMap::from([("session-1".to_owned(), format!("physical-{request_id}"))])
    }

    #[test]
    fn scoped_query_filters_wakes_by_escaped_session_id() {
        let query = diagnostics_query("did:agent:amy", Some("session\"one"));
        assert!(query.contains("node_did: { _eq: \"did:agent:amy\" },"));
        assert!(query.contains("session_id: { _eq: \"session\\\"one\" },"));
        assert!(!query.contains("notifications: AgentMessage"));

        let notifications = notification_query("did:agent:amy", "session", &["doc\"id"]);
        assert!(notifications.contains("request_doc_id: { _in: [\"doc\\\"id\"] }"));
        assert!(notifications
            .contains("message_key: { _like: \"background-completion-notification:%\" }"));

        let full_query = diagnostics_query("did:agent:amy", None);
        assert!(!full_query.contains("session_id: { _eq:"));
        assert!(full_query.contains("notifications: AgentMessage"));
    }

    #[test]
    fn session_scope_preserves_the_timeline_epoch_projection() {
        let now = DateTime::parse_from_rfc3339("2026-08-12T00:00:06Z")
            .unwrap()
            .with_timezone(&Utc);
        let target = wake("wake-1", None, "failed", 0);
        let mut unrelated = wake("wake-elsewhere", None, "failed", 0);
        unrelated.session_id = Some("session-2".to_owned());
        let notifications = vec![
            notification("wake-1", "child-1"),
            notification("wake-elsewhere", "child-2"),
        ];
        let heads = BTreeMap::from([
            ("session-1".to_owned(), "physical-wake-1".to_owned()),
            ("session-2".to_owned(), "physical-wake-elsewhere".to_owned()),
        ]);
        let full = summarize(
            vec![target.clone(), unrelated],
            notifications.clone(),
            heads,
            budget(&["wake-1", "wake-elsewhere"], 3),
            now,
        );
        let scoped = summarize(
            vec![target],
            notifications,
            head("wake-1"),
            budget(&["wake-1"], 3),
            now,
        );
        let matching_full_epochs = full
            .epochs
            .into_iter()
            .filter(|epoch| epoch.session_id == "session-1")
            .collect::<Vec<_>>();
        assert_eq!(scoped.epochs, matching_full_epochs);
    }

    #[test]
    fn notification_membership_requires_the_physical_wake_not_its_logical_label() {
        let now = DateTime::parse_from_rfc3339("2026-08-12T00:00:06Z")
            .unwrap()
            .with_timezone(&Utc);
        let mut wrong = notification("wake-1", "foreign");
        wrong.request_doc_id = Some("wake-1".into());
        let diagnostics = summarize(
            vec![wake("wake-1", None, "failed", 0)],
            vec![notification("wake-1", "child-1"), wrong],
            head("wake-1"),
            budget(&["wake-1"], 3),
            now,
        );
        assert_eq!(diagnostics.scanned_notifications, 2);
        assert_eq!(diagnostics.pending_notifications, 1);
        assert_eq!(diagnostics.epochs[0].notification_count, 1);
    }

    #[test]
    fn completed_retry_acknowledges_the_whole_epoch() {
        let now = DateTime::parse_from_rfc3339("2026-08-12T00:01:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let diagnostics = summarize(
            vec![
                wake("wake-1", None, "failed", 0),
                wake("wake-2", Some("wake-1"), "completed", 1),
            ],
            vec![notification("wake-1", "child-1")],
            head("wake-2"),
            budget(&["wake-1", "wake-2"], 3),
            now,
        );

        assert_eq!(diagnostics.pending_notifications, 0);
        assert_eq!(diagnostics.acknowledged_notifications, 1);
        assert_eq!(diagnostics.stranded_notifications, 0);
        let epoch = &diagnostics.epochs[0];
        assert_eq!(epoch.state, "acknowledged");
        assert_eq!(epoch.active_request_id, "wake-2");
        assert_eq!(epoch.attempt_count, 2);
        assert_eq!(epoch.acknowledged_notification_count, 1);
    }

    #[test]
    fn completed_successor_epoch_acknowledges_failed_active_epoch_input() {
        let now = DateTime::parse_from_rfc3339("2026-08-12T00:01:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let first = wake("wake-1", None, "failed", 0);
        let mut successor = wake("wake-2", None, "completed", 0);
        successor.background_completion_notification_keys_json = Some(
            serde_json::to_string(&vec![
                "background-completion-notification:child-1:agent",
                "background-completion-notification:child-2:agent",
            ])
            .unwrap(),
        );
        let diagnostics = summarize(
            vec![first, successor],
            vec![
                notification("wake-1", "child-1"),
                notification("wake-2", "child-2"),
            ],
            head("wake-2"),
            budget(&["wake-1", "wake-2"], 3),
            now,
        );

        assert_eq!(diagnostics.pending_notifications, 0);
        assert_eq!(diagnostics.acknowledged_notifications, 2);
        let first = diagnostics
            .epochs
            .iter()
            .find(|epoch| epoch.root_request_id == "wake-1")
            .unwrap();
        assert_eq!(first.state, "acknowledged_by_successor");
        assert_eq!(first.acknowledged_notification_count, 1);
        assert!(first.pending_notification_keys.is_empty());
    }

    #[test]
    fn epoch_matches_lean() {
        gents_lean_vocab::families::background_diagnostics_epoch::replay::<String>(|case| {
            let mut failed = wake("wake-1", None, "failed", case.retry_count as i64);
            failed.failure_reason = Some(case.failure_reason.clone());
            let created = DateTime::parse_from_rfc3339(failed.created_at.as_deref().unwrap())
                .unwrap()
                .with_timezone(&Utc);
            let terminalized =
                DateTime::parse_from_rfc3339(failed.terminalized_at.as_deref().unwrap())
                    .unwrap()
                    .with_timezone(&Utc);
            let now = created + chrono::Duration::seconds(case.age_seconds as i64);
            let notifications = (0..case.notifications)
                .map(|index| notification("wake-1", &format!("child-{index}")))
                .collect();
            let head_request = if case.is_latest {
                "wake-1"
            } else {
                "later-interactive-request"
            };
            let diagnostics = summarize(
                vec![failed],
                notifications,
                head(head_request),
                budget(&["wake-1"], case.max_retries as i64),
                now,
            );
            let epoch = &diagnostics.epochs[0];
            gents_lean_vocab::families::background_diagnostics_epoch::EpochOutput {
                state: epoch.state.clone(),
                attempt_count: epoch.attempt_count as u64,
                pending_notifications: diagnostics.pending_notifications as u64,
                acknowledged_notifications: diagnostics.acknowledged_notifications as u64,
                stranded_notifications: diagnostics.stranded_notifications as u64,
                pending_notification_keys: epoch.pending_notification_keys.len() as u64,
                pending_age_seconds: epoch.pending_age_seconds.map(|age| age as u64),
                oldest_pending_age_seconds: diagnostics
                    .oldest_pending_age_seconds
                    .map(|age| age as u64),
                last_failure: epoch.last_failure.clone(),
                next_retry_delay_seconds: epoch.next_retry_at.as_deref().map(|at| {
                    let at = DateTime::parse_from_rfc3339(at)
                        .unwrap()
                        .with_timezone(&Utc);
                    (at - terminalized).num_seconds() as u64
                }),
            }
        });
    }

    #[test]
    fn failed_epoch_matches_lean() {
        gents_lean_vocab::families::background_diagnostics_failed_epoch::replay::<String, String>(
            |case: &gents_lean_vocab::families::background_diagnostics_failed_epoch::EpochInput<
                String,
            >| {
                let now = DateTime::parse_from_rfc3339("2026-08-12T00:01:00Z")
                    .unwrap()
                    .with_timezone(&Utc);
                let heads = match case.head.as_str() {
                    "same_row" => head("same-logical-id"),
                    "different_row" => BTreeMap::from([(
                        "session-1".to_owned(),
                        "different-physical-row".to_owned(),
                    )]),
                    _ => BTreeMap::new(),
                };
                let failed = wake(
                    "same-logical-id",
                    None,
                    "failed",
                    i64::try_from(case.retry_count).unwrap(),
                );
                let diagnostics = summarize(
                    vec![failed],
                    vec![notification("same-logical-id", "child-1")],
                    heads,
                    budget(
                        &["same-logical-id"],
                        i64::try_from(case.max_retries).unwrap(),
                    ),
                    now,
                );
                let epoch = &diagnostics.epochs[0];
                gents_lean_vocab::families::background_diagnostics_failed_epoch::EpochOutput {
                    state: epoch.state.clone(),
                    next_retry_scheduled: epoch.next_retry_at.is_some(),
                    stranded_notifications: diagnostics.stranded_notifications as u64,
                }
            },
        );
    }

    #[test]
    fn scan_limits_remain_visible_even_when_non_wake_requests_are_filtered() {
        let mut ordinary = wake("ordinary", None, "pending", 0);
        ordinary.input = None;
        let diagnostics = summarize(
            vec![ordinary; WAKE_SCAN_LIMIT],
            vec![],
            BTreeMap::new(),
            BTreeMap::new(),
            Utc::now(),
        );
        assert_eq!(diagnostics.scanned_wakes, WAKE_SCAN_LIMIT);
        assert!(diagnostics.scan_truncated);
        assert!(diagnostics.epochs.is_empty());
    }

    #[nuclei::test]
    async fn diagnostics_reads_actual_scoped_head_across_requesters_without_session_cache(
    ) -> Result<()> {
        use gents_store::identity::NodeIdentity as _;
        let (builder, runtime) = gents_store::test_support::keyed_node_builder();
        let node = std::sync::Arc::new(builder.build().await?);
        gents_store::test_support::acp_policies::install_identity_acp_policies(&node).await?;
        for schema in [
            gents_protocol::schemas::AGENT_REQUEST,
            gents_protocol::schemas::AGENT_MESSAGE,
            gents_protocol::schemas::AGENT_REQUEST_RETRY_BUDGET,
        ] {
            gents_store::test_support::register_with_related(&node, schema).await?;
        }
        let access = ConfigAccess::local(node.clone());
        let owner = runtime.did();
        let mut failed = serde_json::json!({
            "node_did":owner, "requester_did":"requester-a", "request_id":"wake", "session_id":"shared-session",
            "purpose":"normal",
            "agent_did":"general", "input":input(), "execution_origin":"scheduled",
            "lifecycle_state":"failed", "created_at":"2026-08-12T00:00:00Z",
            "terminalized_at":"2026-08-12T00:00:05Z", "retry_count":0
        });
        let mut wake_doc_id = None;
        for value in [
            failed.clone(),
            serde_json::json!({
                "node_did":"foreign-owner", "requester_did":"requester-z", "request_id":"foreign-later",
                "purpose":"normal",
                "session_id":"shared-session", "agent_did":"general", "execution_origin":"interactive",
                "lifecycle_state":"completed", "created_at":"2026-08-14T00:00:00Z"
            }),
        ] {
            let created = access
                .write(
                    "test.diagnostic.request",
                    &gents_store::test_support::filed_rows_as(
                        &access,
                        &format!(
                            "mutation {{ create_AgentRequest(input:{}){{_docID}} }}",
                            gents_protocol::graphql::graphql_input_literal(&value)?
                        ),
                    )
                    .await,
                )
                .await?;
            if value["request_id"] == "wake" {
                wake_doc_id = Some(gents_store::graphql::created_doc_id(
                    &created,
                    "AgentRequest",
                )?);
            }
        }
        let wake_doc_id = wake_doc_id.context("wake not created")?;
        crate::request::retry_budget::write_pin(
            node.clone(),
            runtime.clone(),
            owner,
            &wake_doc_id,
            3,
        )
        .await?;
        access.write("test.diagnostic.notification", &gents_store::test_support::filed_rows_as(&access, &format!("mutation {{ create_AgentMessage(input:{}){{_docID}} }}", gents_protocol::graphql::graphql_input_literal(&serde_json::json!({
            "node_did":owner,"session_id":"shared-session","message_key":"background-completion-notification:child:agent",
            "request_doc_id":wake_doc_id,"role":"user","sequence":1,"created_at":"2026-08-12T00:00:01Z"
        }))?)).await).await?;
        let diagnostics = load_background_completion_diagnostics(&access, owner).await?;
        assert_eq!(diagnostics.epochs.len(), 1);
        assert_eq!(diagnostics.epochs[0].state, "retry_backoff");
        assert!(diagnostics.epochs[0].next_retry_at.is_some());
        assert_eq!(diagnostics.pending_notifications, 1);

        failed["request_id"] = "later-user-turn".into();
        failed["requester_did"] = "requester-b".into();
        failed["execution_origin"] = "interactive".into();
        failed["created_at"] = "2026-08-13T00:00:00Z".into();
        failed["lifecycle_state"] = "completed".into();
        failed.as_object_mut().unwrap().remove("input");
        access
            .write(
                "test.diagnostic.later_turn",
                &gents_store::test_support::filed_rows_as(
                    &access,
                    &format!(
                        "mutation {{ create_AgentRequest(input:{}){{_docID}} }}",
                        gents_protocol::graphql::graphql_input_literal(&failed)?
                    ),
                )
                .await,
            )
            .await?;
        let diagnostics = load_background_completion_diagnostics(&access, owner).await?;
        assert_eq!(
            diagnostics.scanned_wakes, 1,
            "the ordinary head is outside the wake scan"
        );
        assert_eq!(diagnostics.epochs[0].state, "retry_ineligible_not_latest");
        assert_eq!(diagnostics.epochs[0].next_retry_at, None);
        assert_eq!(diagnostics.stranded_notifications, 1);
        Ok(())
    }

    #[test]
    fn epoch_classifier_and_predicates_conform_to_lean() {
        gents_lean_vocab::families::background_completion_diagnostics_classify_epoch::replay::<
            EpochDisposition,
            RequestLifecycleState,
        >(|i| {
            classify_epoch(
                i.acknowledged,
                i.completed_in_chain,
                Some(i.latest_state),
                i.retry_count_gt_zero,
                i.budget_exhausted,
                i.is_latest,
            )
        });
        gents_lean_vocab::families::background_completion_diagnostics_is_stranded::replay::<
            EpochDisposition,
        >(|i| i.epoch_disposition.is_stranded());
        gents_lean_vocab::families::background_completion_diagnostics_is_settled::replay::<
            EpochDisposition,
        >(|i| i.epoch_disposition.is_settled());
        gents_lean_vocab::families::background_completion_diagnostics_counts_as_pending::replay::<
            EpochDisposition,
        >(|i| i.d.counts_as_pending());
    }

    #[test]
    fn epoch_retention_conforms_to_lean() {
        gents_lean_vocab::families::background_diagnostics_epoch_retention::replay(|i| {
            let (kept, omitted_settled) =
                retain_epochs(i.entries.iter().collect(), |entry| entry.settled);
            gents_lean_vocab::families::background_diagnostics_epoch_retention::RetainedEpochs {
                kept_ids: kept.into_iter().map(|entry| entry.id).collect(),
                omitted_settled: omitted_settled as u64,
            }
        });
    }

    #[test]
    fn interrupted_and_superseded_wakes_are_settled_not_stranded() {
        let now = DateTime::parse_from_rfc3339("2026-08-12T00:00:06Z")
            .unwrap()
            .with_timezone(&Utc);
        let interrupted = wake("wake-int", None, "interrupted", 0);
        let superseded = wake("wake-sup", None, "superseded", 0);
        let notifications = vec![
            notification("wake-int", "child-int"),
            notification("wake-sup", "child-sup"),
        ];
        let diagnostics = summarize(
            vec![interrupted, superseded],
            notifications,
            head("wake-sup"),
            budget(&["wake-int", "wake-sup"], 3),
            now,
        );
        assert_eq!(diagnostics.stranded_notifications, 0);
        assert_eq!(diagnostics.pending_notifications, 0);
        let states: BTreeSet<&str> = diagnostics
            .epochs
            .iter()
            .map(|epoch| epoch.state.as_str())
            .collect();
        assert_eq!(states, BTreeSet::from(["interrupted", "superseded"]));
    }
}
