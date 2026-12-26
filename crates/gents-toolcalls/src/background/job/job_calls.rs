//! `job_calls` host implementation (`JobCaller`) serving a job step's children
//! and a job row's stored result for `gents_plugin_exec::job_calls::JobRoundHost`.

use rapidhash::RapidHashMap;
use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use defra_node::Node as EmbeddedNode;
use gents_loop::live_output::LiveToolOutputRegistry;
use gents_plugin_exec::data::{Invocation, Stamp, StampContext};
use gents_plugin_exec::job_calls::{result_offer, JobRoundHost};
use gents_protocol::job::job_state;
use gents_protocol::job::{
    ChildOutputRequest, ChildOutputResponse, ChildOutputSlice, JobCall, JobChildView, JobPin,
    JobProgress, JobResultRequest, JobResultResponse, RoundResult,
};
use gents_protocol::session::{filed_under_named_session, FILED_UNDER_SELECTION};
use gents_protocol::tool_call::ToolCallState;
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::graphql_string_list_literal;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::background::job::input::derive_children;
use crate::background::status::{
    read_tool_output_slice_with_access, ProcessControlScope, ReadToolOutputOutcome,
};
use gents_observe::job_view::final_output::load_caused_request_terminals;
use gents_observe::job_view::CausedRequestTerminal;

/// The invoking tool call a plugin's `job_calls` run for.
#[derive(Clone)]
pub struct JobCaller {
    node: Arc<EmbeddedNode>,
    scope: ProcessControlScope,
    stamp: StampContext,
    agent_access: Option<ConfigAccess>,
    chain: Vec<String>,
    result_bytes: u64,
}

impl JobCaller {
    /// A caller with no children: `child_output` finds no slot.
    pub fn new(node: Arc<EmbeddedNode>, scope: ProcessControlScope, stamp: StampContext) -> Self {
        Self {
            node,
            scope,
            stamp,
            agent_access: None,
            chain: Vec::new(),
            result_bytes: 0,
        }
    }

    /// The host supplies the actual managed Agent capability for this invocation.
    pub fn with_agent_access(mut self, access: ConfigAccess) -> Self {
        self.agent_access = Some(access);
        self
    }

    fn caller_access(&self) -> Result<&ConfigAccess> {
        anyhow::ensure!(
            self.node.node_identity_did() == Some(self.scope.node_did.as_str()),
            "job caller belongs to another runtime"
        );
        let caller = self
            .stamp
            .value(Stamp::CallerDid)
            .context("job caller has no identity")?;
        let access = self
            .agent_access
            .as_ref()
            .context("job caller has no held agent access")?;
        let signer = access
            .managed_agent_signer()
            .context("job caller has no managed agent signer")?;
        anyhow::ensure!(
            access
                .local_node()
                .is_some_and(|node| Arc::ptr_eq(node, &self.node))
                && access.actor_did().as_deref() == Some(caller)
                && signer.did() == caller
                && signer.node_did() == self.scope.node_did,
            "job caller access does not match its invocation"
        );
        Ok(access)
    }

    /// A job step's chain rows, whose caused requests are its children, and
    /// the `result_bytes` that caps each slot's page.
    pub fn with_children(mut self, chain: Vec<String>, result_bytes: u64) -> Self {
        self.chain = chain;
        self.result_bytes = result_bytes;
        self
    }

    pub fn into_host(self) -> Arc<dyn JobRoundHost> {
        Arc::new(self)
    }
}

#[async_trait::async_trait]
impl JobRoundHost for JobCaller {
    fn result_offered(&self) -> bool {
        result_offer(&self.stamp)
    }

    fn is_step(&self) -> bool {
        matches!(self.stamp.invocation(), Invocation::JobStep)
    }

    async fn serve(
        &self,
        coordinate: &str,
        requests: Vec<JobCall>,
        max_output_bytes: usize,
    ) -> Map<String, Value> {
        let mut results = Map::new();
        for request in requests {
            let (id, answer) = match request {
                JobCall::ChildOutput { id, child_output } => {
                    (id, answer(child_output_slots(self, &child_output).await))
                }
                JobCall::Result {
                    id,
                    result: request,
                } => (
                    id,
                    answer(result(self, coordinate, &request, max_output_bytes).await),
                ),
            };
            results.insert(id, answer);
        }
        results
    }
}

/// Lean `resultReadAuthorized`: the caller may manage the owner's background
/// calls, the row belongs to the same plugin, and it is terminal.
pub fn result_read(
    caller: &ProcessControlScope,
    owner: &ProcessControlScope,
    same_plugin: bool,
    terminal: bool,
) -> bool {
    caller.authorizes(
        &owner.session_id,
        &owner.node_did,
        owner.requester_did.as_deref(),
    ) && same_plugin
        && terminal
}

fn answer<T>(outcome: Result<T>) -> Value
where
    T: Serialize,
{
    let round = match outcome {
        Ok(result) => RoundResult::Result { result },
        Err(error) => RoundResult::Error {
            error: format!("{error:#}"),
        },
    };
    serde_json::to_value(round).expect("a round result has a JSON encoding")
}

/// `text` from byte `offset` for at most `max` bytes on character boundaries,
/// and whether the text continues past the page.
fn page(text: &str, offset: u64, max: usize) -> (&str, bool) {
    let mut start = usize::try_from(offset)
        .unwrap_or(usize::MAX)
        .min(text.len());
    while !text.is_char_boundary(start) {
        start += 1;
    }
    let mut end = start.saturating_add(max).min(text.len());
    while end > start && !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[start..end], end < text.len())
}

/// Each requested slot's latest attempt's terminal text, paged and capped at
/// the step's `result_bytes`.
async fn child_output_slots(
    caller: &JobCaller,
    request: &ChildOutputRequest,
) -> Result<ChildOutputResponse> {
    let access = caller
        .caller_access()
        .map_err(|_| anyhow::anyhow!("child output is not in this call's scope"))?;
    let mut latest: BTreeMap<String, JobChildView> = BTreeMap::new();
    for (child, view) in derive_children(access, &caller.chain, caller.result_bytes).await? {
        if latest
            .get(&child.slot)
            .is_none_or(|kept| kept.attempt <= view.attempt)
        {
            latest.insert(child.slot, view);
        }
    }
    let wanted = request
        .slots
        .iter()
        .map(|slot| {
            latest.get(slot).map(|view| (slot, view)).with_context(|| {
                format!("slot {slot:?} has no child; the step input's children names the slots")
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let list = graphql_string_list_literal(wanted.iter().map(|(_, view)| view.request_id.as_str()));
    let requests = access
        .execute(&format!(
            "{{ AgentRequest(filter: {{ request_id: {{ _in: {list} }} }}) {{ _docID request_id {FILED_UNDER_SELECTION} }} }}"
        ))
        .await?;
    let doc_ids: RapidHashMap<&str, &str> = requests
        .pointer("/data/AgentRequest")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter(|row| {
            filed_under_named_session(row)
                && wanted.iter().any(|(_, view)| {
                    row["request_id"] == view.request_id.as_str()
                        && row["session_id"] == view.session_id.as_str()
                })
        })
        .filter_map(|row| Some((row["request_id"].as_str()?, row["_docID"].as_str()?)))
        .collect();
    let terminals = load_caused_request_terminals(
        access,
        &doc_ids
            .values()
            .map(|doc_id| (*doc_id).to_owned())
            .collect::<Vec<_>>(),
    )
    .await?;
    let cap = usize::try_from(request.limit.min(caller.result_bytes)).unwrap_or(usize::MAX);
    let mut slots = BTreeMap::new();
    for (slot, view) in wanted {
        let terminal = doc_ids
            .get(view.request_id.as_str())
            .and_then(|doc_id| terminals.get(*doc_id));
        let Some(CausedRequestTerminal::Completed { output }) = terminal else {
            bail!(
                "slot {slot:?} has no output yet (it is {:?}); read it once its children state is completed",
                view.state
            );
        };
        let (text, truncated) = page(output, request.offset, cap);
        slots.insert(
            slot.clone(),
            ChildOutputSlice {
                text: text.to_owned(),
                truncated,
            },
        );
    }
    Ok(ChildOutputResponse { slots })
}

#[derive(Deserialize)]
struct Row {
    tool_call_id: String,
    session_id: String,
    node_did: String,
    #[serde(default)]
    requester_did: Option<String>,
    #[serde(default)]
    lifecycle_state: Option<String>,
    #[serde(default)]
    job_pin: Option<JobPin>,
    #[serde(default)]
    job_progress: Option<JobProgress>,
}

/// `job_calls.result`: a terminal job row's stored canonical output from
/// `offset`, at most `limit` and `max_bytes` bytes, never re-rendered. The row
/// must lie in the caller's scope and be pinned to `coordinate`; both
/// decisions and the terminal check are [`result_read`].
pub async fn result(
    caller: &JobCaller,
    coordinate: &str,
    request: &JobResultRequest,
    max_bytes: usize,
) -> Result<JobResultResponse> {
    let row_doc_id = request.row_doc_id.as_str();
    let outside = || {
        anyhow::anyhow!(
            "job row {row_doc_id} is not in this call's scope; read only the results of this session's jobs"
        )
    };
    let access = caller.caller_access().map_err(|_| outside())?;
    use gents_protocol::document_query::{
        fields::agent_tool_call as tool_call, Filter, Query, Selection,
    };
    let rendered = Query::select(
        Selection::new()
            .field(tool_call::TOOL_CALL_ID)
            .field(tool_call::SESSION_ID)
            .field(tool_call::NODE_DID)
            .field(tool_call::REQUESTER_DID)
            .field(tool_call::LIFECYCLE_STATE)
            .field(tool_call::JOB_PIN)
            .field(tool_call::JOB_PROGRESS),
    )
    .filter(Filter::eq(tool_call::DOC_ID, row_doc_id))
    .render();
    let response = access.read(&rendered).await?;
    let row = response
        .pointer("/data/AgentToolCall/0")
        .ok_or_else(outside)?
        .clone();
    let row: Row = serde_json::from_value(row).context("decoding the job row")?;
    let owner = ProcessControlScope {
        request_id: String::new(),
        session_id: row.session_id,
        node_did: row.node_did,
        requester_did: row.requester_did,
    };
    let lifecycle = row
        .lifecycle_state
        .as_deref()
        .and_then(ToolCallState::from_persisted)
        .unwrap_or(ToolCallState::Running);
    let terminal = !matches!(lifecycle, ToolCallState::Pending | ToolCallState::Running);
    let same_plugin = row
        .job_pin
        .as_ref()
        .is_some_and(|pin| pin.plugin_ref == coordinate);
    if !result_read(&caller.scope, &owner, same_plugin, terminal) {
        if !result_read(&caller.scope, &owner, true, true) {
            return Err(outside());
        }
        if !same_plugin {
            bail!("job row {row_doc_id} belongs to another plugin; read it through that plugin");
        }
        bail!(
            "not_terminal: job row {row_doc_id} is still running; call `status` on it and read its result once it is terminal"
        );
    }
    let limit = usize::try_from(request.limit)
        .unwrap_or(usize::MAX)
        .min(max_bytes);
    let ReadToolOutputOutcome::Found(page) = read_tool_output_slice_with_access(
        access,
        &caller.scope,
        &LiveToolOutputRegistry::default(),
        &row.tool_call_id,
        request.offset,
        limit,
    )
    .await?
    else {
        return Err(outside());
    };
    Ok(JobResultResponse {
        row_doc_id: row_doc_id.to_owned(),
        state: job_state(lifecycle, row.job_progress.as_ref()),
        offset: page.next_offset.saturating_sub(page.output.len() as u64),
        result: page.output,
        total_bytes: page.total_bytes,
        truncated: page.has_more,
    })
}
