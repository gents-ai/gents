//! Derived job children, chain traversal, pin reads, and job address helpers.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use gents_loop::provider_usage::{sum_charged_from_persisted_parts, sum_persisted_usage_columns};
use gents_protocol::job::keys::decode_job_retry_key;
use gents_protocol::job::{JobChildState, JobChildView, JobPin, JobUsage};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn, ConfigRead};
use gents_store::graphql::{escape_graphql_string, graphql_string_list_literal};
use rapidhash::{HashMapExt, RapidHashMap, RapidHashSet};
use serde::Deserialize;
use serde_json::Value;

use super::final_output::{caused_request_terminals_in_txn, CausedRequestTerminal};

/// Lean `Child`: the retry key, the `(node_did, agent_did)` target and the
/// slot attempt's message count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepChild {
    pub retry_key: String,
    pub slot: String,
    pub attempt: u32,
    pub target: (String, String),
    pub state: JobChildState,
    pub messages: u32,
}

/// Lean `splitAddress`: `(session_id, tool_call_id)` at the last `:`.
pub fn split_address(address: &str) -> Option<(String, String)> {
    address
        .rsplit_once(':')
        .map(|(session, call)| (session.to_owned(), call.to_owned()))
}

pub async fn read_record<R>(reader: &R, row_doc_id: &str, field: &str) -> Result<Option<Value>>
where
    R: ConfigRead,
{
    let query = format!(
        r#"{{ AgentToolCall(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ {field} }} }}"#,
        escape_graphql_string(row_doc_id)
    );
    let response = reader.execute_read(&query).await?;
    let rows = response
        .pointer("/data/AgentToolCall")
        .and_then(Value::as_array)
        .with_context(|| format!("AgentToolCall query omitted rows for {row_doc_id}"))?;
    let row = rows
        .first()
        .with_context(|| format!("job row {row_doc_id} does not exist"))?;
    Ok(row.get(field).filter(|value| !value.is_null()).cloned())
}

pub async fn read_pin<R>(reader: &R, row_doc_id: &str) -> Result<Option<JobPin>>
where
    R: ConfigRead,
{
    read_record(reader, row_doc_id, "job_pin")
        .await?
        .map(|value| serde_json::from_value(value).context("decoding job_pin"))
        .transpose()
}

/// `row_doc_id` and the rows its pin resumes, oldest first.
pub async fn chain_of<R>(reader: &R, row_doc_id: &str, pin: Option<&JobPin>) -> Result<Vec<String>>
where
    R: ConfigRead,
{
    let mut chain = vec![row_doc_id.to_owned()];
    let mut next = pin.and_then(|pin| pin.resume_of.clone());
    while let Some(prior) = next.take().filter(|prior| !chain.contains(prior)) {
        next = read_pin(reader, &prior)
            .await?
            .and_then(|pin| pin.resume_of);
        chain.push(prior);
    }
    chain.reverse();
    Ok(chain)
}

const FIELDS: &str = "_docID caused_by_parent_tool_call_doc_id request_id node_did agent_did session_id retry_key lifecycle_state input created_at terminalized_at";

#[derive(Clone, Deserialize)]
struct Stored {
    #[serde(default, rename = "_docID")]
    doc_id: Option<String>,
    request_id: String,
    #[serde(default)]
    caused_by_parent_tool_call_doc_id: Option<String>,
    #[serde(default)]
    node_did: Option<String>,
    #[serde(default)]
    agent_did: Option<String>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    retry_key: Option<String>,
    #[serde(default)]
    lifecycle_state: Option<RequestLifecycleState>,
    #[serde(default)]
    input: Option<Value>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    terminalized_at: Option<String>,
}

struct Attempt {
    slot: String,
    attempt: u32,
    spawn: Stored,
    messages: Vec<Stored>,
    usage_only: Vec<String>,
}

pub async fn derive_children(
    access: &ConfigAccess,
    chain_rows: &[String],
    result_bytes: u64,
) -> Result<Vec<(StepChild, JobChildView)>> {
    access
        .transact_readonly("plugin_job.derive_children", |txn| {
            Box::pin(derive_children_in_txn(txn, chain_rows, result_bytes))
        })
        .await
}

/// [`derive_children`], read through `txn`.
pub async fn derive_children_in_txn(
    txn: &ConfigApplyTxn<'_>,
    chain_rows: &[String],
    result_bytes: u64,
) -> Result<Vec<(StepChild, JobChildView)>> {
    Ok(
        derive_scoped_children_in_txn(txn, &[(chain_rows, result_bytes)])
            .await?
            .pop()
            .unwrap_or_default(),
    )
}

/// Each scope names one canonical job chain; attempt uniqueness and the pinned
/// output limit apply within that scope.
pub async fn derive_children_for_jobs(
    access: &ConfigAccess,
    scopes: &[(&[String], u64)],
) -> Result<Vec<Vec<(StepChild, JobChildView)>>> {
    if scopes.is_empty() {
        return Ok(Vec::new());
    }
    access
        .transact_readonly("plugin_job.derive_children", |txn| {
            Box::pin(derive_scoped_children_in_txn(txn, scopes))
        })
        .await
}

struct ChildRead {
    attempts: BTreeMap<(String, u32), Attempt>,
    sessions: RapidHashMap<String, (String, u32)>,
    caused: RapidHashSet<String>,
    result_bytes: u64,
}

impl ChildRead {
    fn new(rows: Vec<Stored>, result_bytes: u64) -> Result<Self> {
        let caused: RapidHashSet<String> = rows.iter().map(|row| row.request_id.clone()).collect();
        let mut attempts: BTreeMap<(String, u32), Attempt> = BTreeMap::new();
        let mut sessions: RapidHashMap<String, (String, u32)> = RapidHashMap::new();
        for row in rows {
            let key = row.retry_key.clone().unwrap_or_default();
            let Some((slot, attempt)) = decode_job_retry_key(&key) else {
                continue;
            };
            let session = row
                .session_id
                .clone()
                .context("spawn request omitted session_id")?;
            if sessions.insert(session, (slot.clone(), attempt)).is_some() {
                anyhow::bail!("two spawn requests share a session");
            }
            if attempts
                .insert(
                    (slot.clone(), attempt),
                    Attempt {
                        slot,
                        attempt,
                        spawn: row,
                        messages: Vec::new(),
                        usage_only: Vec::new(),
                    },
                )
                .is_some()
            {
                anyhow::bail!("duplicate slot attempt");
            }
        }
        Ok(Self {
            attempts,
            sessions,
            caused,
            result_bytes,
        })
    }

    fn add_session_rows(&mut self, rows: &RapidHashMap<String, Vec<Stored>>) -> Result<()> {
        for (session, (slot, attempt)) in &self.sessions {
            let attempt = self
                .attempts
                .get_mut(&(slot.clone(), *attempt))
                .context("spawn session missing its attempt")?;
            for row in rows.get(session).into_iter().flatten() {
                if row.request_id == attempt.spawn.request_id {
                    continue;
                }
                if self.caused.contains(&row.request_id) {
                    attempt.messages.push(row.clone());
                } else {
                    attempt.usage_only.push(row.request_id.clone());
                }
            }
        }
        Ok(())
    }
}

async fn derive_scoped_children_in_txn(
    txn: &ConfigApplyTxn<'_>,
    scopes: &[(&[String], u64)],
) -> Result<Vec<Vec<(StepChild, JobChildView)>>> {
    let chain_rows: BTreeSet<_> = scopes.iter().flat_map(|(chain, _)| chain.iter()).collect();
    if chain_rows.is_empty() {
        return Ok(scopes.iter().map(|_| Vec::new()).collect());
    }
    let list = graphql_string_list_literal(chain_rows.into_iter().map(String::as_str));
    let document = format!(
        "{{ AgentRequest(filter: {{ caused_by_parent_tool_call_doc_id: {{ _in: {list} }} }}) {{ {FIELDS} }} }}"
    );
    let rows: Vec<Stored> = read(txn, &document, "AgentRequest").await?;
    let mut by_parent: RapidHashMap<String, Vec<Stored>> = RapidHashMap::new();
    for row in rows {
        let parent = row
            .caused_by_parent_tool_call_doc_id
            .clone()
            .context("caused request omitted its parent tool call document")?;
        by_parent.entry(parent).or_default().push(row);
    }
    let mut reads = scopes
        .iter()
        .map(|(chain, result_bytes)| {
            let chain: BTreeSet<_> = chain.iter().collect();
            let rows = chain
                .into_iter()
                .filter_map(|parent| by_parent.get(parent))
                .flatten()
                .cloned()
                .collect();
            ChildRead::new(rows, *result_bytes)
        })
        .collect::<Result<Vec<_>>>()?;
    drop(by_parent);
    let sessions: BTreeSet<_> = reads.iter().flat_map(|read| read.sessions.keys()).collect();
    if sessions.is_empty() {
        return Ok(reads.into_iter().map(|_| Vec::new()).collect());
    }
    let list = graphql_string_list_literal(sessions.into_iter().map(String::as_str));
    let document =
        format!("{{ AgentRequest(filter: {{ session_id: {{ _in: {list} }} }}) {{ {FIELDS} }} }}");
    let rows: Vec<Stored> = read(txn, &document, "AgentRequest").await?;
    let mut by_session: RapidHashMap<String, Vec<Stored>> = RapidHashMap::new();
    for row in rows {
        if let Some(session) = row.session_id.as_ref() {
            by_session.entry(session.clone()).or_default().push(row);
        }
    }
    for read in &mut reads {
        read.add_session_rows(&by_session)?;
    }
    drop(by_session);
    let mut request_ids = Vec::new();
    let mut latest_docs = Vec::new();
    for attempt in reads.iter().flat_map(|read| read.attempts.values()) {
        request_ids.push(attempt.spawn.request_id.clone());
        request_ids.extend(attempt.messages.iter().map(|row| row.request_id.clone()));
        request_ids.extend(attempt.usage_only.iter().cloned());
        latest_docs.push(
            latest(attempt)?
                .doc_id
                .clone()
                .context("child request omitted _docID")?,
        );
    }
    let usage = usage_by_request(txn, &request_ids).await?;
    let terminals = caused_request_terminals_in_txn(txn, &latest_docs).await?;
    reads
        .into_iter()
        .map(|read| {
            read.attempts
                .into_values()
                .map(|attempt| pair(attempt, &usage, &terminals, read.result_bytes))
                .collect()
        })
        .collect()
}

fn latest(attempt: &Attempt) -> Result<&Stored> {
    std::iter::once(&attempt.spawn)
        .chain(&attempt.messages)
        .max_by(|left, right| {
            (left.created_at.as_deref(), left.request_id.as_str())
                .cmp(&(right.created_at.as_deref(), right.request_id.as_str()))
        })
        .context("attempt has no spawn request")
}

/// Prompt and completion token counts of each request's inference calls.
type UsageByRequest = RapidHashMap<String, Vec<(Option<i64>, Option<i64>)>>;

fn pair(
    attempt: Attempt,
    usage: &UsageByRequest,
    terminals: &RapidHashMap<String, CausedRequestTerminal>,
    result_bytes: u64,
) -> Result<(StepChild, JobChildView)> {
    let latest_id = latest(&attempt)?.request_id.clone();
    let mut rows = vec![attempt.spawn];
    let message_count = u32::try_from(attempt.messages.len()).unwrap_or(u32::MAX);
    rows.extend(attempt.messages);
    let spawn = &rows[0];
    let latest = rows
        .iter()
        .find(|row| row.request_id == latest_id)
        .context("attempt lost its latest request")?;
    let terminal = latest.doc_id.as_ref().and_then(|doc| terminals.get(doc));
    let state = child_state(terminal);
    let parts = rows
        .iter()
        .map(|row| &row.request_id)
        .chain(&attempt.usage_only)
        .flat_map(|id| usage.get(id).into_iter().flatten().copied());
    let (input, output, _) = sum_persisted_usage_columns(
        parts
            .clone()
            .map(|(prompt, completion)| (prompt, completion, None)),
    );
    let total = sum_charged_from_persisted_parts(parts)?;
    let len = match terminal {
        Some(CausedRequestTerminal::Completed { output }) => output.len() as u64,
        _ => 0,
    };
    Ok((
        StepChild {
            retry_key: spawn.retry_key.clone().unwrap_or_default(),
            slot: attempt.slot,
            attempt: attempt.attempt,
            target: (
                spawn
                    .node_did
                    .clone()
                    .context("spawn request omitted node_did")?,
                spawn
                    .agent_did
                    .clone()
                    .context("spawn request omitted agent_did")?,
            ),
            state,
            messages: message_count,
        },
        JobChildView {
            attempt: attempt.attempt,
            session_id: spawn.session_id.clone().unwrap_or_default(),
            request_id: latest.request_id.clone(),
            title: title_of(spawn),
            state,
            output_bytes: len.min(result_bytes),
            truncated: len > result_bytes,
            usage: JobUsage {
                input: input.unwrap_or_default(),
                output: output.unwrap_or_default(),
                total,
            },
            duration_ms: duration_ms(&rows, &latest_id, state),
        },
    ))
}

fn child_state(terminal: Option<&CausedRequestTerminal>) -> JobChildState {
    match terminal {
        None => JobChildState::Live,
        Some(CausedRequestTerminal::Completed { .. }) => JobChildState::Completed,
        Some(CausedRequestTerminal::Failed { .. }) => JobChildState::Failed,
        Some(CausedRequestTerminal::Interrupted) => JobChildState::Interrupted,
        Some(CausedRequestTerminal::Dead | CausedRequestTerminal::Superseded) => {
            JobChildState::Other
        }
    }
}

fn title_of(row: &Stored) -> String {
    row.input
        .as_ref()
        .and_then(|input| input.pointer("/initial_title/text"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

fn duration_ms(rows: &[Stored], latest_id: &str, latest_state: JobChildState) -> u64 {
    let start = rows
        .iter()
        .filter_map(|row| stamp(row.created_at.as_deref()))
        .min();
    let end = rows
        .iter()
        .filter(|row| {
            if row.request_id == latest_id {
                latest_state != JobChildState::Live
            } else {
                row.lifecycle_state
                    .is_some_and(RequestLifecycleState::is_terminal)
            }
        })
        .filter_map(|row| stamp(row.terminalized_at.as_deref()))
        .max();
    match (start, end) {
        (Some(start), Some(end)) if end >= start => u64::try_from(end - start).unwrap_or(0),
        _ => 0,
    }
}

fn stamp(value: Option<&str>) -> Option<i64> {
    value
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        .map(|value| value.timestamp_millis())
}

async fn usage_by_request<R>(reader: &R, request_ids: &[String]) -> Result<UsageByRequest>
where
    R: ConfigRead,
{
    let mut grouped: UsageByRequest = RapidHashMap::new();
    if request_ids.is_empty() {
        return Ok(grouped);
    }
    let list = graphql_string_list_literal(request_ids.iter().map(String::as_str));
    let document = format!(
        "{{ InferenceCall(filter: {{ request_id: {{ _in: {list} }} }}) {{ request_id prompt_tokens completion_tokens }} }}"
    );
    #[derive(Deserialize)]
    struct UsageRow {
        #[serde(default)]
        request_id: Option<String>,
        #[serde(default)]
        prompt_tokens: Option<i64>,
        #[serde(default)]
        completion_tokens: Option<i64>,
    }
    for row in read::<UsageRow>(reader, &document, "InferenceCall").await? {
        let Some(request_id) = row.request_id else {
            continue;
        };
        grouped
            .entry(request_id)
            .or_default()
            .push((row.prompt_tokens, row.completion_tokens));
    }
    Ok(grouped)
}

async fn read<T>(reader: &impl ConfigRead, document: &str, collection: &str) -> Result<Vec<T>>
where
    T: serde::de::DeserializeOwned,
{
    let response = reader.execute_read(document).await?;
    let rows = response
        .pointer(&format!("/data/{collection}"))
        .cloned()
        .with_context(|| format!("{collection} child query omitted rows"))?;
    serde_json::from_value(rows).with_context(|| format!("decoding {collection} child rows"))
}
