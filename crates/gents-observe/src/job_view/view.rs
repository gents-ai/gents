//! A client's read of one plugin job row, through any [`ConfigAccess`].

use std::collections::BTreeMap;

use gents_protocol::job::{
    JobChildRow, JobChildView, JobOutcome, JobPin, JobPinSummary, JobProgress, JobReadError,
    JobScope, JobState, JobView,
};
use serde_json::Value;

use super::children::{chain_of, derive_children, derive_children_for_jobs, StepChild};
use super::jobs::{JobFields, JobRow, Jobs};
use gents_protocol::job::job_state;
use gents_protocol::job::keys::job_spawn_key;
use gents_protocol::session::{filed_under_named_session, FILED_UNDER_SELECTION};
use gents_protocol::tool_call::ToolCallState;
use gents_session::session::tool_output_rows::{
    observe_canonical_tool_output_with_access, CanonicalToolOutputObservation,
};
use gents_session::tool_control::background_status::ProcessControlScope;
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;
use rapidhash::RapidHashSet;
pub mod query;

/// Which job row a view reads: by physical doc id, or by its address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobKey {
    RowDocId(String),
    Address {
        session_id: String,
        tool_call_id: String,
    },
}

struct Owner {
    session_id: String,
    node_did: String,
    requester_did: Option<String>,
}

struct Stored {
    doc_id: String,
    tool_call_id: String,
    request_id: String,
    request_doc_id: String,
    lifecycle_state: String,
    started_at: Option<String>,
    completed_at: Option<String>,
    job_progress: Option<Value>,
}

fn malformed(message: impl std::fmt::Display) -> JobReadError {
    JobReadError::Malformed {
        message: message.to_string(),
    }
}

fn unavailable(error: impl Into<anyhow::Error>) -> JobReadError {
    let error = error.into();
    if gents_store::config_client::TransactionFailure::config_client_error(&error)
        .is_some_and(gents_store::config_client::ConfigClientError::is_permission_denied)
    {
        return JobReadError::PermissionDenied;
    }
    JobReadError::Unavailable {
        message: format!("{error:#}; retry when the node answers"),
    }
}

pub fn unavailable_view(error: gents_store::views::ViewError) -> JobReadError {
    if gents_store::config_client::TransactionFailure::permission_denied(&error) {
        JobReadError::PermissionDenied
    } else {
        unavailable(error)
    }
}

fn decode<T>(value: &Value, what: &str) -> Result<T, JobReadError>
where
    T: serde::de::DeserializeOwned,
{
    serde_json::from_value(value.clone()).map_err(|error| malformed(format!("{what}: {error}")))
}

fn epoch_ms(field: &str, stamp: &str) -> Result<u64, JobReadError> {
    let parsed = chrono::DateTime::parse_from_rfc3339(stamp)
        .map_err(|error| malformed(format!("{field} `{stamp}`: {error}")))?;
    u64::try_from(parsed.timestamp_millis())
        .map_err(|_| malformed(format!("{field} `{stamp}` is before the epoch")))
}

/// A job row's decoded fields, before children and outcome.
struct Decoded {
    owner: Owner,
    stored: Stored,
    pin: JobPin,
    progress: Option<JobProgress>,
    state: JobState,
    created_at: u64,
    completed_at: Option<u64>,
}

fn decode_job(row: JobFields) -> Result<Decoded, JobReadError> {
    let pin = row.job_pin.as_ref().ok_or(JobReadError::NotAJob)?;
    let pin: JobPin = decode(pin, "job_pin")?;
    let owner = Owner {
        session_id: row.session_id,
        node_did: row.node_did,
        requester_did: row.requester_did,
    };
    let stored = Stored {
        doc_id: row.doc_id,
        tool_call_id: row.tool_call_id,
        request_id: row.request_id,
        request_doc_id: row.request_doc_id,
        lifecycle_state: row.lifecycle_state,
        started_at: row.started_at,
        completed_at: row.completed_at,
        job_progress: row.job_progress,
    };
    let progress = stored
        .job_progress
        .as_ref()
        .map(|progress| decode::<JobProgress>(progress, "job_progress"))
        .transpose()?;
    let lifecycle = ToolCallState::from_persisted(&stored.lifecycle_state).ok_or_else(|| {
        malformed(format!(
            "unknown lifecycle_state `{}`",
            stored.lifecycle_state
        ))
    })?;
    let created_at = match stored.started_at.as_deref() {
        Some(stamp) => epoch_ms("started_at", stamp)?,
        None => return Err(malformed("the job row has no started_at")),
    };
    let completed_at = stored
        .completed_at
        .as_deref()
        .map(|stamp| epoch_ms("completed_at", stamp))
        .transpose()?;
    let state = job_state(lifecycle, progress.as_ref());
    Ok(Decoded {
        owner,
        stored,
        pin,
        progress,
        state,
        created_at,
        completed_at,
    })
}

fn assemble(decoded: Decoded, outcome: Option<JobOutcome>, children: Vec<JobChildRow>) -> JobView {
    let Decoded {
        owner,
        stored,
        pin,
        progress,
        state,
        created_at,
        completed_at,
    } = decoded;
    JobView {
        address: format!("{}:{}", owner.session_id, stored.tool_call_id),
        row_doc_id: stored.doc_id,
        session_id: owner.session_id.clone(),
        tool_call_id: stored.tool_call_id,
        scope: JobScope {
            session_id: owner.session_id,
            request_id: stored.request_id,
            node_did: owner.node_did,
            requester_did: owner.requester_did,
        },
        handle: pin.handle.clone(),
        state,
        outcome,
        progress,
        children,
        created_at,
        adopted_at: pin.adopted_at,
        completed_at,
        pin: JobPinSummary {
            script_id: pin.script_id,
            origin: pin.origin,
            engine_digest: pin.engine_digest,
            plugin_ref: pin.plugin_ref,
            agent_budget: pin.agent_budget,
            cwd: pin.cwd,
            chain_root_doc_id: pin.chain_root_doc_id,
            resume_of: pin.resume_of,
        },
    }
}

/// `scope` is the reader's: `Some` refuses a row it does not authorize with
/// `NotAuthorized`; `None` reads as the node's operator, who holds `access`.
pub async fn load_job_view(
    access: &ConfigAccess,
    scope: Option<&ProcessControlScope>,
    key: JobKey,
) -> Result<JobView, JobReadError> {
    load_scoped_job_view(access, scope, key, None).await
}

const JOBS_PAGE_SIZE: usize = 200;

pub async fn load_scoped_job_view(
    access: &ConfigAccess,
    scope: Option<&ProcessControlScope>,
    key: JobKey,
    node_did: Option<String>,
) -> Result<JobView, JobReadError> {
    let rows = access
        .read_view(&Jobs { key, node_did })
        .await
        .map_err(unavailable_view)?;
    let row = rows
        .into_iter()
        .next()
        .ok_or(JobReadError::NotYetObservable)?;
    let row = row
        .fields
        .map_err(|error| malformed(format!("job row: {error}")))?;
    if scope.is_some_and(|scope| {
        !scope.authorizes(&row.session_id, &row.node_did, row.requester_did.as_deref())
    }) {
        return Err(JobReadError::NotAuthorized);
    }
    let decoded = decode_job(row)?;
    let outcome = outcome_of(access, &decoded).await?;
    let chain = chain_of(access, &decoded.stored.doc_id, Some(&decoded.pin))
        .await
        .map_err(unavailable)?;
    let pairs = derive_children(access, &chain, decoded.pin.ceiling_at_pin.result_bytes)
        .await
        .map_err(unavailable)?;
    let children = children_of(&decoded.pin, pairs);
    Ok(assemble(decoded, outcome, children))
}

/// Which job rows [`list_jobs`] returns: an optional session, a `JobState` set and an
/// optional plugin. `None` does not filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobFilter {
    pub session_id: Option<String>,
    pub state: StateFilter,
    /// `namespace/name`, matched against `JobView.pin.plugin_ref`.
    pub plugin: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateFilter {
    /// Rows whose `JobView.state` is one of these.
    States(Vec<JobState>),
}

impl StateFilter {
    fn keeps(&self, view: &Decoded) -> bool {
        match self {
            StateFilter::States(states) => states.contains(&view.state),
        }
    }
}

enum LifecycleFilter {
    Empty,
    All,
    In(Vec<&'static str>),
}

fn lifecycle_filter_for(state: &StateFilter) -> LifecycleFilter {
    let StateFilter::States(states) = state;
    if states.is_empty() {
        return LifecycleFilter::Empty;
    }
    let has_running = states.contains(&JobState::Running);
    let has_completed_bucket = states.iter().any(|state| {
        matches!(
            state,
            JobState::Completed | JobState::Paused | JobState::AwaitingUser
        )
    });
    let has_failed = states.contains(&JobState::Failed);
    let has_timed_out = states.contains(&JobState::TimedOut);
    let has_cancelled = states.contains(&JobState::Cancelled);
    if has_running && has_completed_bucket && has_failed && has_timed_out && has_cancelled {
        return LifecycleFilter::All;
    }
    let mut allowed = Vec::new();
    if has_running {
        allowed.push("pending");
        allowed.push("running");
    }
    if has_completed_bucket {
        allowed.push("completed");
    }
    if has_failed {
        allowed.push("failed");
    }
    if has_timed_out {
        allowed.push("timedOut");
    }
    if has_cancelled {
        allowed.push("cancelled");
    }
    LifecycleFilter::In(allowed)
}

fn excluded_doc_ids_filter(doc_ids: &[String]) -> String {
    doc_ids
        .iter()
        .map(|id| format!(r#""{}""#, escape_graphql_string(id)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The job rows matching `filter`, newest first by `adopted_at`. A row that
/// does not decode is skipped with a warning; children are derived in one batch.
pub async fn list_jobs(
    access: &ConfigAccess,
    filter: &JobFilter,
) -> Result<Vec<JobView>, JobReadError> {
    list_scoped_jobs(access, filter, None).await
}

pub async fn list_scoped_jobs(
    access: &ConfigAccess,
    filter: &JobFilter,
    node_did: Option<String>,
) -> Result<Vec<JobView>, JobReadError> {
    let lifecycle_filter = match lifecycle_filter_for(&filter.state) {
        LifecycleFilter::Empty => return Ok(Vec::new()),
        LifecycleFilter::All => String::new(),
        LifecycleFilter::In(allowed) => {
            let quoted = allowed
                .iter()
                .map(|state| format!(r#""{state}""#))
                .collect::<Vec<_>>()
                .join(", ");
            format!(r#", lifecycle_state: {{ _in: [{quoted}] }}"#)
        }
    };
    let mut scope_filter = String::new();
    if let Some(node) = node_did.as_deref() {
        scope_filter.push_str(&format!(
            r#", node_did: {{ _eq: "{}" }}"#,
            escape_graphql_string(node)
        ));
    }
    if let Some(session) = filter.session_id.as_deref() {
        scope_filter.push_str(&format!(
            r#", session_id: {{ _eq: "{session}" }}, filed_under: {{ session_id: {{ _eq: "{session}" }} }}"#,
            session = escape_graphql_string(session)
        ));
    }
    let query_limit = JOBS_PAGE_SIZE + 1;
    let mut cursor_started_at: Option<String> = None;
    let mut seen_at_cursor: Vec<String> = Vec::new();
    let mut seen_doc_ids: RapidHashSet<String> = RapidHashSet::default();
    let mut jobs = Vec::new();
    loop {
        let seek_filter = match (cursor_started_at.as_deref(), seen_at_cursor.is_empty()) {
            (Some(stamp), false) => format!(
                r#", started_at: {{ _lte: "{}" }}, _docID: {{ _nin: [{}] }}"#,
                escape_graphql_string(stamp),
                excluded_doc_ids_filter(&seen_at_cursor)
            ),
            (Some(stamp), true) => {
                format!(
                    r#", started_at: {{ _lte: "{}" }}"#,
                    escape_graphql_string(stamp)
                )
            }
            (None, false) => format!(
                r#", _docID: {{ _nin: [{}] }}"#,
                excluded_doc_ids_filter(&seen_at_cursor)
            ),
            (None, true) => String::new(),
        };
        let query = format!(
            r#"{{ AgentToolCall(filter: {{ has_job_pin: {{ _eq: true }}{scope_filter}{lifecycle_filter}{seek_filter} }}, order: [{{ started_at: DESC }}, {{ _docID: DESC }}], limit: {query_limit}) {{ _docID {FILED_UNDER_SELECTION} tool_call_id request_id request_doc_id requester_did lifecycle_state started_at completed_at job_pin job_progress }} }}"#
        );
        let response = access.execute(&query).await.map_err(unavailable)?;
        let data = response.get("data").unwrap_or(&response);
        if !data.is_object() {
            return Err(unavailable(anyhow::anyhow!(
                "job list response has no data object"
            )));
        }
        let mut page: Vec<(bool, JobRow)> = match data.get("AgentToolCall") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(rows)) => rows
                .iter()
                .map(|row| {
                    serde_json::from_value(row.clone())
                        .map(|job| (filed_under_named_session(row), job))
                })
                .collect::<Result<_, _>>()
                .map_err(unavailable)?,
            Some(_) => {
                return Err(unavailable(anyhow::anyhow!(
                    "job list response omitted AgentToolCall array"
                )));
            }
        };
        let has_more = page.len() > JOBS_PAGE_SIZE;
        page.truncate(JOBS_PAGE_SIZE);
        let page_last_started = page.last().and_then(|(_, row)| row.started_at.clone());
        let mut advanced = false;
        let mut cursor_matches = Vec::new();
        for (filed, row) in page {
            let doc_id = row.doc_id.clone();
            if !seen_doc_ids.insert(doc_id.clone()) {
                continue;
            }
            advanced = true;
            if has_more && row.started_at == page_last_started {
                cursor_matches.push(doc_id.clone());
            }
            if !filed {
                continue;
            }
            match row
                .fields
                .map_err(|error| malformed(format!("job row: {error}")))
                .and_then(decode_job)
            {
                Ok(decoded)
                    if filter
                        .plugin
                        .as_ref()
                        .is_none_or(|plugin| *plugin == decoded.pin.plugin_ref)
                        && filter.state.keeps(&decoded) =>
                {
                    jobs.push(decoded)
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(row_doc_id = %doc_id, %error, "skipping an undecodable plugin job row")
                }
            }
        }
        if !has_more || !advanced {
            break;
        }
        match (cursor_started_at.as_deref(), page_last_started) {
            (Some(prev), Some(stamp)) if prev == stamp => {
                seen_at_cursor.extend(cursor_matches);
            }
            (_, Some(stamp)) => {
                cursor_started_at = Some(stamp);
                seen_at_cursor = cursor_matches;
            }
            (None, None) => {
                seen_at_cursor.extend(cursor_matches);
            }
            (Some(_), None) => break,
        }
    }
    let mut chains = Vec::new();
    for job in &jobs {
        chains.push(
            chain_of(access, &job.stored.doc_id, Some(&job.pin))
                .await
                .map_err(unavailable)?,
        );
    }
    let scopes: Vec<_> = chains
        .iter()
        .zip(&jobs)
        .map(|(chain, job)| (chain.as_slice(), job.pin.ceiling_at_pin.result_bytes))
        .collect();
    let children = derive_children_for_jobs(access, &scopes)
        .await
        .map_err(unavailable)?;
    let mut views = Vec::new();
    for (job, pairs) in jobs.into_iter().zip(children) {
        let outcome = outcome_of(access, &job).await?;
        let children = children_of(&job.pin, pairs);
        views.push(assemble(job, outcome, children));
    }
    views.sort_by(|left, right| {
        right
            .adopted_at
            .cmp(&left.adopted_at)
            .then_with(|| left.row_doc_id.cmp(&right.row_doc_id))
    });
    Ok(views)
}

/// The code and message of a failed or timed-out row's closed terminal
/// output; a guest `Result` value is never read as an outcome.
async fn outcome_of(
    access: &ConfigAccess,
    decoded: &Decoded,
) -> Result<Option<JobOutcome>, JobReadError> {
    if !matches!(decoded.state, JobState::Failed | JobState::TimedOut) {
        return Ok(None);
    }
    let (stored, owner) = (&decoded.stored, &decoded.owner);
    let observed = observe_canonical_tool_output_with_access(
        access,
        &stored.doc_id,
        &stored.request_doc_id,
        &owner.session_id,
        &owner.node_did,
        owner.requester_did.as_deref(),
    )
    .await
    .map_err(unavailable)?;
    let CanonicalToolOutputObservation::Closed(text) = observed else {
        return Ok(None);
    };
    let output: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let field = |name| output.get(name).and_then(Value::as_str).map(str::to_owned);
    Ok(field("code")
        .zip(field("message"))
        .map(|(code, message)| JobOutcome { code, message }))
}

/// One row per slot from its highest attempt, among the children spawned by
/// this job's own retry keys.
fn children_of(pin: &JobPin, pairs: Vec<(StepChild, JobChildView)>) -> Vec<JobChildRow> {
    let mut latest: BTreeMap<String, (StepChild, JobChildView)> = BTreeMap::new();
    for (child, view) in pairs {
        if child.retry_key != job_spawn_key(&pin.chain_root_doc_id, &child.slot, child.attempt) {
            continue;
        }
        if latest
            .get(&child.slot)
            .is_none_or(|(held, _)| held.attempt < child.attempt)
        {
            latest.insert(child.slot.clone(), (child, view));
        }
    }
    latest
        .into_values()
        .map(|(child, view)| JobChildRow {
            slot: child.slot,
            attempt: child.attempt,
            session_id: view.session_id,
            request_id: view.request_id,
            state: view.state,
            title: view.title,
            usage: view.usage,
            duration_ms: view.duration_ms,
            target: child.target.1,
        })
        .collect()
}
