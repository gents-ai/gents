//! Agent memory: flat facts and experience records in DefraDB, an in-process
//! multilingual embedder, hybrid retrieval, and a bounded `memory` tool.
//!
//! The collections are part of the runtime baseline under the household
//! `agent_memory` policy. A row's `agent` relation (`_agentID`) names its
//! Agent document, so ACP grants the agent the owner boundary and memory
//! outlives the session that wrote it.

use std::sync::Arc;

use self::embedder::EmbedError;
use base64::Engine as _;
use defra_node::Node as EmbeddedNode;
use gents_loop::tool::ToolDefinition;
use gents_loop::tool::ToolDyn;
use gents_loop::tool::{Tool, ToolCallEnvelope};
use gents_protocol::document_query::{fields::agent_session, Filter, Query, Selection};
use gents_protocol::tool_names::MEMORY_TOOL_NAME;
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

mod carry;
mod carry_read;
pub(crate) mod embedder;
mod experience;
mod experience_rows;
mod experience_store;
mod experience_write;
mod facts;
mod query;

pub use self::embedder::StaticEmbedder;
pub use experience::{fold, lands_on, merge_admitted, normalize, recall, resolve, MergeDecision};
pub(crate) use experience_write::{stage_attempt_in_txn, AttemptContext};
pub use facts::{inject, merge_context, RecallSetting};

pub const MEMORY_COLLECTION: &str = gents_protocol::schemas::AGENT_MEMORY_NAME;

pub(crate) const MAX_PAGE: usize = 100;
pub(crate) const MAX_ATTEMPTS_PER_PAGE: usize = 500;
pub(crate) const MAX_OUTCOMES_PER_PAGE: usize = 1000;
pub(crate) const PROBLEM_NEIGHBORS: usize = 3;
pub(crate) const MAX_RECALL_PROBLEMS: usize = 25;

#[derive(Debug, Clone, thiserror::Error)]
pub enum MemoryError {
    #[error("{message}")]
    Refused { message: String },
    #[error("agent memory could not be read or written: {message}")]
    Store { message: String },
    #[error("agent memory failed: {message}")]
    Failed { message: String },
}

impl MemoryError {
    /// A refusal the caller can repair by changing the call. Built where the
    /// rule was checked; never inferred from what an error wraps.
    pub fn refused(message: impl Into<String>) -> Self {
        Self::Refused {
            message: message.into(),
        }
    }

    fn store(error: &anyhow::Error) -> Self {
        Self::Store {
            message: format!("{error:#}"),
        }
    }

    fn failed(error: &anyhow::Error) -> Self {
        Self::Failed {
            message: format!("{error:#}"),
        }
    }
}

impl From<anyhow::Error> for MemoryError {
    fn from(error: anyhow::Error) -> Self {
        let cause: &(dyn std::error::Error + 'static) = error.as_ref();
        if let Some(memory) = gents_protocol::error_chain::find_map_source(cause, |cause| {
            cause.downcast_ref::<MemoryError>()
        }) {
            return memory.clone();
        }
        if let Some(refusal) = gents_protocol::error_chain::find_map_source(cause, |cause| {
            cause.downcast_ref::<MemoryRefusal>()
        }) {
            return Self::Refused {
                message: refusal.message.clone(),
            };
        }
        if gents_store::config_client::access_error(cause).is_some() {
            return Self::store(&error);
        }
        Self::failed(&error)
    }
}

/// Marks a failure the caller can repair. Application functions return it as
/// an `anyhow` error, and [`MemoryError`] reads the marker at the tool
/// boundary so the refusal keeps its own variant.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct MemoryRefusal {
    message: String,
}

pub(crate) fn refuse(message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(MemoryRefusal {
        message: message.into(),
    })
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryParams {
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub topic: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub texts: Option<Vec<String>>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub metadata: Option<Value>,
    #[serde(default)]
    pub memory_key: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub problem_key: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub new_problem: Option<String>,
    #[serde(default)]
    pub what: Option<String>,
    #[serde(default)]
    pub rationale: Option<String>,
    #[serde(default)]
    pub predicted: Option<Vec<String>>,
    #[serde(default)]
    pub accepted: Option<bool>,
    #[serde(default)]
    pub attempt_key: Option<String>,
    #[serde(default)]
    pub fixed: Option<Vec<String>>,
    #[serde(default)]
    pub missed: Option<Vec<String>>,
    #[serde(default)]
    pub passed: Option<i64>,
    #[serde(default)]
    pub total: Option<i64>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub from_agent: Option<String>,
    #[serde(default)]
    pub to_agent: Option<String>,
    #[serde(default)]
    pub include_facts: Option<bool>,
}

pub(crate) const MAX_PROBLEM_NAME_CHARS: usize = 1024;
pub(crate) const MAX_WHAT_CHARS: usize = 4096;
pub(crate) const MAX_RATIONALE_CHARS: usize = 8192;
pub(crate) const MAX_NOTE_CHARS: usize = 8192;
pub(crate) const MAX_LIST_ITEMS: usize = 32;
pub(crate) const MAX_LIST_ITEM_CHARS: usize = 512;
pub(crate) const MAX_METADATA_CHARS: usize = 8_192;

fn bounded(label: &str, value: Option<&str>, limit: usize) -> Result<(), MemoryError> {
    match value {
        Some(text) if text.chars().count() > limit => Err(MemoryError::refused(format!(
            "{label} exceeds {limit} characters; shorten it and retry"
        ))),
        _ => Ok(()),
    }
}

fn bounded_list(label: &str, items: &[String]) -> Result<(), MemoryError> {
    if items.len() > MAX_LIST_ITEMS {
        return Err(MemoryError::refused(format!(
            "{label} has {} items; pass at most {MAX_LIST_ITEMS}",
            items.len()
        )));
    }
    all_bounded(label, items, MAX_LIST_ITEM_CHARS)
}

fn all_bounded(label: &str, items: &[String], limit: usize) -> Result<(), MemoryError> {
    for item in items {
        if item.chars().count() > limit {
            return Err(MemoryError::refused(format!(
                "{label} has an item over {limit} characters; shorten it and retry"
            )));
        }
    }
    Ok(())
}

impl MemoryParams {
    /// Every free-text and list input is capped where it arrives, so a caller
    /// cannot store an unbounded value or an unbounded page of them.
    pub(crate) fn validate_bounds(&self) -> Result<(), MemoryError> {
        let texts = self.texts.as_ref().map_or(0, Vec::len) + usize::from(self.text.is_some());
        if texts > MAX_LIST_ITEMS {
            return Err(MemoryError::refused(format!(
                "remember takes at most {MAX_LIST_ITEMS} texts"
            )));
        }
        if let Some(metadata) = &self.metadata {
            let size =
                serde_json::to_string(metadata).map_or(usize::MAX, |text| text.chars().count());
            if size > MAX_METADATA_CHARS {
                return Err(MemoryError::refused(format!(
                    "metadata exceeds {MAX_METADATA_CHARS} characters; shorten it and retry"
                )));
            }
        }
        bounded("name", self.name.as_deref(), MAX_PROBLEM_NAME_CHARS)?;
        bounded(
            "new_problem",
            self.new_problem.as_deref(),
            MAX_PROBLEM_NAME_CHARS,
        )?;
        bounded("what", self.what.as_deref(), MAX_WHAT_CHARS)?;
        bounded("rationale", self.rationale.as_deref(), MAX_RATIONALE_CHARS)?;
        bounded("note", self.note.as_deref(), MAX_NOTE_CHARS)?;
        if let Some(predicted) = &self.predicted {
            bounded_list("predicted", predicted)?;
        }
        if let Some(fixed) = &self.fixed {
            bounded_list("fixed", fixed)?;
        }
        if let Some(missed) = &self.missed {
            bounded_list("missed", missed)?;
        }
        Ok(())
    }
}

/// The attempt a write records in its own transaction: one cited problem or
/// one new root cause, the change and why it should work.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExperienceArgs {
    #[serde(default)]
    pub problem_key: Option<String>,
    #[serde(default)]
    pub new_problem: Option<String>,
    #[serde(default)]
    pub what: Option<String>,
    pub rationale: String,
    #[serde(default)]
    pub predicted: Vec<String>,
}

impl ExperienceArgs {
    pub fn validate(&self) -> Result<(), MemoryError> {
        match (&self.problem_key, &self.new_problem) {
            (Some(key), None) if key.trim().is_empty() => {
                return Err(MemoryError::refused(
                    "experience.problem_key must not be blank",
                ));
            }
            (Some(_), None) => {}
            (None, Some(name)) if normalize(name).is_empty() => {
                return Err(MemoryError::refused(
                    "experience.new_problem must contain non-whitespace text",
                ));
            }
            (None, Some(_)) => {}
            (Some(_), Some(_)) => {
                return Err(MemoryError::refused(
                    "experience takes problem_key or new_problem, not both; call memory problems for an index",
                ));
            }
            (None, None) => {
                return Err(MemoryError::refused(
                    "experience needs problem_key from memory problems, or new_problem when none explains the failure",
                ));
            }
        }
        bounded(
            "experience.new_problem",
            self.new_problem.as_deref(),
            MAX_PROBLEM_NAME_CHARS,
        )?;
        bounded("experience.what", self.what.as_deref(), MAX_WHAT_CHARS)?;
        bounded(
            "experience.rationale",
            Some(&self.rationale),
            MAX_RATIONALE_CHARS,
        )?;
        bounded_list("experience.predicted", &self.predicted)?;
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ExperienceField {
    pub field: String,
    pub from_sha256: String,
    pub to_sha256: String,
}

/// One written document an attempt names: never its raw values, only the
/// field names and the sha256 of each serialized value.
#[derive(Debug, Clone, Serialize)]
pub struct ExperienceTarget {
    pub collection: String,
    pub target_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc_id: Option<String>,
    pub fields: Vec<ExperienceField>,
}

impl ExperienceTarget {
    pub fn from_changes(
        collection: &str,
        target_id: &str,
        doc_id: Option<String>,
        changes: &[gents_documents::patch::FieldDelta],
    ) -> Self {
        Self {
            collection: collection.to_owned(),
            target_id: target_id.to_owned(),
            doc_id,
            fields: changes
                .iter()
                .map(|change| ExperienceField {
                    field: change.field.clone(),
                    from_sha256: value_sha256(&change.from),
                    to_sha256: value_sha256(&change.to),
                })
                .collect(),
        }
    }
}

fn value_sha256(value: &Value) -> String {
    gents_protocol::digest::sha256_hex(value.to_string().as_bytes())
}

pub fn change_summary(
    collection: &str,
    target_id: &str,
    changes: &[gents_documents::patch::FieldDelta],
) -> String {
    if changes.is_empty() {
        return String::new();
    }
    let fields = changes
        .iter()
        .map(|change| change.field.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    format!("{collection} {target_id}: {fields}")
}

pub(crate) use gents_session::agent_operations::StagedAttempt;

/// The attempt a configuration write carries, with the request facts its
/// provenance reads.
#[derive(Clone)]
pub struct AttemptRequest {
    pub args: ExperienceArgs,
    pub embedder: Arc<StaticEmbedder>,
    pub agent_did: String,
    pub request_id: Option<String>,
    pub session_id: Option<String>,
    pub correlation: Option<String>,
    /// The item this attempt records within its call; a batch item number for
    /// a self-config batch, zero otherwise.
    pub item_index: usize,
}

#[async_trait::async_trait]
impl gents_session::agent_operations::AttemptStager for AttemptRequest {
    async fn stage_changes_in_txn(
        &self,
        txn: &gents_store::config_client::ConfigApplyTxn<'_>,
        owner: &str,
        collection: &str,
        target_id: &str,
        doc_id: Option<String>,
        changes: &[gents_documents::patch::FieldDelta],
    ) -> anyhow::Result<StagedAttempt> {
        let targets = [ExperienceTarget::from_changes(
            collection, target_id, doc_id, changes,
        )];
        let summary = change_summary(collection, target_id, changes);
        self.stage_in_txn(txn, owner, &targets, &summary).await
    }
}

impl AttemptRequest {
    pub fn from_envelope(
        args: ExperienceArgs,
        embedder: Arc<StaticEmbedder>,
        agent_did: &str,
        envelope: &ToolCallEnvelope,
        item_index: usize,
    ) -> Self {
        let runtime = envelope.runtime();
        Self {
            args,
            embedder,
            agent_did: agent_did.to_owned(),
            request_id: runtime
                .as_ref()
                .and_then(|runtime| runtime.request_id.clone()),
            session_id: runtime
                .as_ref()
                .and_then(|runtime| runtime.session_id.clone()),
            correlation: runtime
                .as_ref()
                .and_then(|runtime| runtime.correlation.clone()),
            item_index,
        }
    }

    pub async fn stage_in_txn(
        &self,
        txn: &gents_store::config_client::ConfigApplyTxn<'_>,
        node_did: &str,
        targets: &[ExperienceTarget],
        summary: &str,
    ) -> anyhow::Result<StagedAttempt> {
        stage_attempt_in_txn(
            txn,
            &self.args,
            &AttemptContext {
                node_did,
                agent_did: &self.agent_did,
                embedder: &self.embedder,
                request_id: self.request_id.as_deref(),
                session_id: self.session_id.as_deref(),
                correlation: self.correlation.as_deref(),
                targets,
                accepted: true,
                summary,
                item_index: self.item_index,
            },
        )
        .await
    }
}

pub(crate) struct MemoryStore<'a> {
    node: &'a Arc<EmbeddedNode>,
    node_did: &'a str,
    actor: identity::Did,
    agent_did: &'a str,
    agent_doc_id: String,
    access: &'a ConfigAccess,
    embedder: &'a StaticEmbedder,
}

pub(crate) async fn agent_doc_id_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    node_did: &str,
    agent_did: &str,
) -> anyhow::Result<String> {
    let (agent_doc_id, _) = gents_documents::read_desired_state_record_in_txn(
        txn,
        Collection::Agent,
        node_did,
        agent_did,
    )
    .await?
    .ok_or_else(|| anyhow::anyhow!("the agent has no readable Agent document"))?;
    Ok(agent_doc_id)
}

pub(crate) async fn agent_doc_id(
    access: &ConfigAccess,
    node_did: &str,
    agent_did: &str,
) -> anyhow::Result<String> {
    let node_did = node_did.to_owned();
    let agent_did = agent_did.to_owned();
    access
        .transact_readonly("tool.memory.agent", move |txn| {
            let node_did = node_did.clone();
            let agent_did = agent_did.clone();
            Box::pin(async move { agent_doc_id_in_txn(txn, &node_did, &agent_did).await })
        })
        .await
}

impl<'a> MemoryStore<'a> {
    /// One snapshot read of a typed document. Ranked searches and reads that are
    /// both ordered and bounded keep an escaped document, because `BM25` and
    /// `SIMILARITY` have no typed form and the query-plan screen must see the
    /// ordered ones.
    pub(crate) async fn read(
        &self,
        query: &gents_protocol::document_query::Rendered,
    ) -> anyhow::Result<Value> {
        let query = query.clone();
        ConfigAccess::transact_local_readonly(
            self.node,
            Some(self.actor.clone()),
            "tool.memory.read",
            move |txn| {
                let query = query.clone();
                Box::pin(async move { txn.run(&query).await })
            },
        )
        .await
        .map_err(anyhow::Error::from)
    }

    pub(crate) async fn read_document(&self, query: &str) -> anyhow::Result<Value> {
        let query = query.to_owned();
        ConfigAccess::transact_local_readonly(
            self.node,
            Some(self.actor.clone()),
            "tool.memory.read",
            move |txn| {
                let query = query.clone();
                Box::pin(async move { txn.execute(&query).await })
            },
        )
        .await
        .map_err(anyhow::Error::from)
    }

    pub(crate) async fn write(
        &self,
        mutation: &gents_protocol::document_query::Rendered,
    ) -> anyhow::Result<Value> {
        self.access
            .write_rendered("tool.memory.write", mutation)
            .await
            .map_err(anyhow::Error::from)
    }

    pub(crate) async fn create(
        &self,
        collection: &str,
        mutation: &gents_protocol::document_query::Rendered,
        operation: &'static str,
    ) -> anyhow::Result<String> {
        let created = self
            .access
            .write_rendered(operation, mutation)
            .await
            .map_err(anyhow::Error::from)?;
        gents_store::graphql::created_doc_id(&created, collection).map_err(anyhow::Error::from)
    }

    pub(crate) async fn session_scope(
        &self,
        runtime: Option<&gents_loop::tool_call_lifecycle::runtime::CurrentToolRuntimeContext>,
        requested_session: Option<&str>,
    ) -> anyhow::Result<(String, String)> {
        let session_id = requested_session
            .map(str::to_owned)
            .or_else(|| runtime.and_then(|runtime| runtime.session_id.clone()))
            .ok_or_else(|| {
                refuse(
                    "memory writes need a session; call from a session request or pass session_id",
                )
            })?;
        let value = self
            .read(
                &Query::select(Selection::owned("_docID session_id"))
                    .filter(Filter::eq(agent_session::NODE_DID, self.node_did))
                    .filter(Filter::eq(agent_session::SESSION_ID, &session_id))
                    .limit(1)
                    .render(),
            )
            .await?;
        if let Some(doc_id) = value
            .pointer("/data/AgentSession/0/_docID")
            .and_then(Value::as_str)
        {
            return Ok((session_id, doc_id.to_owned()));
        }
        Err(refuse(format!(
            "session {session_id} has no readable document"
        )))
    }
}

pub(crate) fn content_hash(agent_did: &str, text: &str) -> String {
    digest_key(&[agent_did, text])
}

pub(crate) fn digest_key(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part.as_bytes());
        hasher.update(b"\n");
    }
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(hasher.finalize())
}

pub(crate) fn created_at_millis(created_at: &str) -> u64 {
    chrono::DateTime::parse_from_rfc3339(created_at)
        .map(|value| value.timestamp_millis().max(0) as u64)
        .unwrap_or(0)
}

pub(crate) fn vector_literal(vector: &[f32]) -> String {
    vector
        .iter()
        .map(|value| value.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

pub struct MemoryTool {
    node: Arc<EmbeddedNode>,
    node_did: String,
    agent_did: String,
    access: ConfigAccess,
}

impl MemoryTool {
    async fn store<'a>(&'a self, embedder: &'a StaticEmbedder) -> anyhow::Result<MemoryStore<'a>> {
        Ok(MemoryStore {
            node: &self.node,
            node_did: &self.node_did,
            actor: identity::Did::new(&self.agent_did)?,
            agent_did: &self.agent_did,
            agent_doc_id: agent_doc_id(&self.access, &self.node_did, &self.agent_did).await?,
            access: &self.access,
            embedder,
        })
    }
}

fn tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: MEMORY_TOOL_NAME.to_string(),
        description: "Flat JSON memory ({action, topic?, ...}; NOT argv). Pass native JSON arrays/objects. Call {action:\"help\", topic:\"attempt\"} for per-action fields.".into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["help", "remember", "search", "forget", "list", "ingest", "problem", "attempt", "outcome", "merge", "problems", "share", "unshare", "carry"]},
                "topic": {"type": "string"},
                "query": {"type": "string"},
                "text": {"type": "string"}
            }
        }),
    }
}

impl Tool for MemoryTool {
    const NAME: &'static str = MEMORY_TOOL_NAME;

    type Error = MemoryError;
    type Args = MemoryParams;
    type Output = String;

    async fn definition(&self, _prompt: String) -> ToolDefinition {
        tool_definition()
    }

    async fn call(
        &self,
        args: Self::Args,
        context: &ToolCallEnvelope,
    ) -> Result<Self::Output, Self::Error> {
        let runtime = context.runtime();
        let runtime = runtime.as_ref();
        let action = args.action.as_deref().unwrap_or_else(|| {
            if args.query.is_some() {
                "search"
            } else {
                "list"
            }
        });
        if action == "help" {
            let value = json!({"help": help_text(args.topic.as_deref())});
            return Ok(serde_json::to_string(&value).map_err(anyhow::Error::from)?);
        }
        args.validate_bounds()?;
        let embedder = embedder().await?;
        let store = self.store(&embedder).await?;
        let value = match action {
            "remember" => {
                let (session_id, session_doc_id) = store
                    .session_scope(runtime, args.session_id.as_deref())
                    .await?;
                let requester = runtime.and_then(|runtime| runtime.requester_did.as_deref());
                let request = runtime.and_then(|runtime| runtime.request_id.as_deref());
                let kind = args.kind.as_deref().unwrap_or("fact");
                let source = args.source.as_deref().unwrap_or("agent");
                let mut texts = args.texts.clone().unwrap_or_default();
                if let Some(text) = args.text.clone() {
                    texts.push(text);
                }
                if texts.is_empty() {
                    return Err(MemoryError::refused("remember requires text or texts"));
                }
                let mut stored = Vec::new();
                for text in texts {
                    let (hit, _) = store
                        .remember(
                            &text,
                            kind,
                            source,
                            &session_id,
                            &session_doc_id,
                            request,
                            requester,
                            args.metadata.as_ref(),
                        )
                        .await?;
                    stored.push(hit);
                }
                json!({"stored": stored})
            }
            "search" => {
                let query = args
                    .query
                    .as_deref()
                    .ok_or_else(|| MemoryError::refused("search requires query"))?;
                let outcome = store
                    .search(
                        query,
                        args.limit
                            .unwrap_or(gents_documents::tool_limits::DEFAULT_MEMORY_TOP_K),
                    )
                    .await?;
                json!({"ranking": outcome.ranking, "hits": outcome.hits})
            }
            "forget" => {
                let key = args
                    .memory_key
                    .as_deref()
                    .ok_or_else(|| MemoryError::refused("forget requires memory_key"))?;
                json!({"forgotten": store.forget(key).await?})
            }
            "list" => {
                let requested = args
                    .limit
                    .unwrap_or(gents_documents::tool_limits::DEFAULT_MEMORY_TOP_K);
                let outcome = store.list(requested).await?;
                let mut payload = json!({
                    "hits": outcome.hits,
                    "truncated": outcome.truncated,
                });
                if outcome.limit_capped {
                    payload["limit_capped"] = json!(true);
                    payload["max_limit"] = json!(gents_documents::tool_limits::MAX_MEMORY_TOP_K);
                }
                payload
            }
            "ingest" => {
                let (session_id, session_doc_id) = store
                    .session_scope(runtime, args.session_id.as_deref())
                    .await?;
                let offset = args
                    .cursor
                    .as_deref()
                    .and_then(|cursor| cursor.parse::<usize>().ok())
                    .unwrap_or(0);
                let (stored, next) = store
                    .ingest(
                        &session_id,
                        &session_doc_id,
                        args.limit.unwrap_or(facts::DEFAULT_INGEST_LIMIT),
                        offset,
                    )
                    .await?;
                json!({"stored": stored, "next_cursor": next})
            }
            "problem" => store.problem(args, runtime).await?,
            "attempt" => store.attempt(args, runtime).await?,
            "outcome" => store.outcome(args, runtime).await?,
            "merge" => store.merge(args, runtime).await?,
            "problems" => store.problems(args, runtime).await?,
            "share" => store.share(args, false).await?,
            "unshare" => store.share(args, true).await?,
            "carry" => store.carry(args).await?,
            other => {
                return Err(MemoryError::refused(format!(
                    "unsupported memory action {other}; use help"
                )))
            }
        };
        Ok(serde_json::to_string(&value).map_err(anyhow::Error::from)?)
    }
}

pub async fn build_memory_tool(
    node: Arc<EmbeddedNode>,
    node_did: String,
    agent_did: String,
    agent_identity: &dyn gents_store::identity::NodeIdentity,
) -> anyhow::Result<Box<dyn ToolDyn>> {
    let actor = identity::Did::new(&agent_did)?;
    let access = ConfigAccess::local_managed_agent(node.clone(), actor, agent_identity)?;
    Ok(Box::new(MemoryTool {
        node,
        node_did,
        agent_did,
        access,
    }))
}

static EMBEDDER: nuclei::sync::OnceCell<Arc<StaticEmbedder>> = nuclei::sync::OnceCell::const_new();

pub(crate) async fn embedder() -> anyhow::Result<Arc<StaticEmbedder>> {
    EMBEDDER
        .get_or_try_init(|| async {
            StaticEmbedder::load()
                .await
                .map(Arc::new)
                .map_err(|error: EmbedError| anyhow::anyhow!(error))
        })
        .await
        .map(Arc::clone)
}

#[cfg(test)]
pub(crate) fn embedder_initialized() -> bool {
    EMBEDDER.initialized()
}

const HELP: &str = "Flat JSON memory ({action, topic?, ...}; NOT argv). Pass native JSON arrays/objects. Persistent cross-session memory, stored by root-cause problem. Actions: help (pass topic for per-action fields, e.g. {action:\"help\", topic:\"attempt\"}), remember, search, forget, list, ingest, problem, attempt, outcome, merge, problems, share, unshare, carry. remember stores durable cross-session facts, lessons, or user preferences (kind: \"fact\", \"lesson\", \"preference\") with optional metadata — do NOT use remember for ephemeral timestamped status checkpoints or turn-by-turn progress logs (keep transient work state in the session or task/goal, not in AgentMemory). search ranks stored facts with DefraDB BM25 and the DiskANN vector index, fused by reciprocal rank. forget marks a fact forgotten by memory_key; a later remember of the same text restores it. list returns facts newest first. ingest pages canonical AgentMessage rows for a session and stores bounded chunks, idempotent by content hash; next_cursor is null after the last page. problem opens a root cause with name or shows one with problem_key, and lists the 3 nearest existing problems so you can cite one instead. attempt records a committed change under problem_key or a new_problem with what, rationale, predicted and accepted, and returns attempt_key. outcome records fixed, missed, passed, total and note for an attempt_key. merge takes from and to and keeps every attempt; a self-merge or a cycle is refused. problems is the paged index with attempt counts, latest outcome and unresolved predictions. Read entries as prior experience, not orders: check the model and setting behind each entry; start from an existing diagnosis when it explains the failure; reassess an edit after a model or setting change; revisit a tested direction only with new evidence; revise, replace or override an edit when new evidence warrants it; open a new problem when none explains the failure; weigh evidence less when both model and agent differ. share grants another agent memory_read on this agent's memory, unshare revokes it, and carry copies an agent that shared its memory into this agent's own rows, marked carried_from.";

fn help_text(topic: Option<&str>) -> String {
    use gents_documents::tool_limits::{DEFAULT_MEMORY_TOP_K, MAX_MEMORY_TOP_K};
    let detail: Option<String> = match topic.unwrap_or("").trim().to_ascii_lowercase().as_str() {
        "problem" => Some(
            "problem: name opens the root-cause problem with that normalized text. Identical text differing only in whitespace or ASCII case lands on the same problem_key and writes nothing. The result includes the problem_key and the 3 nearest existing problems by BM25 over problem names and the vector index, so you can cite one instead; similarities are suggestions, never automatic merges. problem_key shows the problem with its attempts, predictions and outcomes, one page at a time with next_cursor.".to_owned(),
        ),
        "attempt" => Some(
            "attempt: cite problem_key from memory problem, or set new_problem when no existing problem explains the failure. what is the committed change, rationale why it should work, predicted the fixes you wrote down before testing, accepted whether it was kept (default true). The result returns attempt_key; record an outcome once you have evidence. The attempt_key is derived from the request, the call, the cited problem and the target documents, so a retried write returns the same attempt instead of a duplicate even when its content is re-derived; a call without a request is refused.".to_owned(),
        ),
        "outcome" => Some(
            "outcome: attempt_key from memory attempt, fixed and missed name the predictions that held and did not, passed and total are the check score, note is what a later reader needs. The outcome_key is derived from the attempt and this outcome's content, plus the request and call identity when the call has one, so a retried write returns the same outcome instead of a duplicate. A prediction is unresolved until some outcome names it fixed or missed; an attempt may be observed again after a model or setting change. An unknown attempt_key is refused; call memory problems to find the attempt.".to_owned(),
        ),
        "merge" => Some(
            "merge: from is the problem to merge away and to is the problem that remains. Every attempt stays under the remaining problem through an alias. A self-merge, an already merged source, an unknown key or a merge that would close a cycle is refused with the decision. Merges never happen by similarity; you decide.".to_owned(),
        ),
        "problems" => Some(
            "problems: the paged index, newest first. Each entry carries attempt count, latest outcome, unresolved predictions and where its evidence came from. pages are bounded; next_cursor is null on the last page. A page states attempts_truncated or outcomes_truncated when a bound was reached.".to_owned(),
        ),
        "share" | "unshare" => Some(
            "share grants the agent DID in to_agent memory_read on this agent's memory until unshare revokes it. ACP decides: only this agent's executor may grant on its own Agent document. Then the other agent runs memory carry from_agent with this agent_did.".to_owned(),
        ),
        "carry" => Some(
            format!("carry copies another agent's problems, attempts, outcomes and aliases into this agent's memory, one page at a time through from_agent and the optional cursor and limit (at most {MAX_PAGE} rows per collection per page); the source must share memory first. Facts are copied only with include_facts and a memory_fact_reader grant from the source; without it the result says facts were not copied. Copies are owned by this agent and marked carried_from, with source keys kept, and re-running stores nothing twice. Each carried alias is admitted like memory merge; an alias already carried from the same source counts in stored.aliases, one that check refuses is listed with its decision, and one that fails to write is listed with its error, while the page still returns its counts and cursor. unparsable counts fetched source rows the page could not parse; they are not carried and a non-zero count says the page is incomplete. The cursor binds from_agent and include_facts, so pass the same values with it. An identical normalized problem name lands on this agent's existing problem, and carried attempts cite it. next_cursor is null on the last page; a page states every stored count."),
        ),
        "remember" => Some(format!(
            "remember: stores one or more durable cross-session facts, lessons, or preferences (avoid storing ephemeral timestamped checkpoints or status-log spam; keep transient progress in the session, task, or goal, and forget superseded entries). Fields: text (string) and/or texts (array of up to {MAX_LIST_ITEMS} strings; at least one required), optional kind (\"fact\", \"lesson\", or \"preference\"; default \"fact\"), optional source (string, default \"agent\"), optional metadata (JSON value, max {MAX_METADATA_CHARS} chars), optional session_id (defaults to the current session). Deduplicates by content hash; remembering a previously forgotten text restores it. Returns {{stored: [hit, ...]}}."
        )),
        "search" => Some(format!(
            "search: hybrid BM25 + vector search over this agent's stored facts and updates last_used_at on returned rows. Fields: query (non-empty string, required), optional limit (integer 1..{MAX_MEMORY_TOP_K}, default {DEFAULT_MEMORY_TOP_K}). Returns {{ranking: \"hybrid\"|\"bm25\"|\"dense\"|\"none\", hits: [...]}}."
        )),
        "forget" => Some(
            "forget: marks a stored fact forgotten so it no longer appears in list or search. Fields: memory_key (string, required; copy from list or search). Returns {forgotten: count}. Calling remember with the same text later restores it.".to_owned(),
        ),
        "list" => Some(format!(
            "list: returns this agent's stored facts newest first. Fields: optional limit (integer 1..{MAX_MEMORY_TOP_K}, default {DEFAULT_MEMORY_TOP_K}; larger values clamp to {MAX_MEMORY_TOP_K}). Returns {{hits: [...], truncated: bool}} plus limit_capped: true and max_limit: {MAX_MEMORY_TOP_K} when requested limit exceeded {MAX_MEMORY_TOP_K}. When truncated is true, more facts exist than returned; use search to find older entries."
        )),
        "ingest" => Some(format!(
            "ingest: pages canonical AgentMessage rows from a session into bounded fact chunks, idempotent by content hash. Fields: optional session_id (defaults to the current session), optional limit (integer 1..{}, default {} messages per page), optional cursor (string offset from previous next_cursor). Returns {{stored: count, next_cursor: offset|null}}.",
            facts::MAX_INGEST_LIMIT,
            facts::DEFAULT_INGEST_LIMIT,
        )),
        _ => None,
    };
    match detail {
        Some(detail) => format!("{detail}\n\n{HELP}"),
        None => HELP.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_definition_stays_under_the_prompt_budget() {
        let definition = tool_definition();
        let serialized = serde_json::to_string(&json!({
            "name": definition.name,
            "description": definition.description,
            "parameters": definition.parameters,
        }))
        .unwrap();
        assert!(
            serialized.len() < 600,
            "memory tool definition is {} characters: {serialized}",
            serialized.len()
        );
    }

    #[test]
    fn digest_key_depends_on_every_part() {
        assert_eq!(digest_key(&["a", "b"]), digest_key(&["a", "b"]));
        assert_ne!(digest_key(&["a", "b"]), digest_key(&["a", "c"]));
        assert_ne!(digest_key(&["a", "b"]), digest_key(&["a"]));
    }

    #[test]
    fn help_topics_extend_the_core() {
        let merge_help = help_text(Some("merge"));
        assert!(merge_help.starts_with("merge:") && merge_help.contains("cycle"));
        assert_eq!(help_text(Some("unknown")), HELP);
        assert!(HELP.contains("prior experience"));
        for (topic, expected_prefix, expected_detail) in [
            ("remember", "remember:", "texts"),
            ("search", "search:", "limit"),
            ("forget", "forget:", "memory_key"),
            ("list", "list:", "limit_capped"),
            ("ingest", "ingest:", "next_cursor"),
        ] {
            let text = help_text(Some(topic));
            assert!(
                text.starts_with(expected_prefix) && text.contains(expected_detail),
                "topic {topic}: {text}"
            );
        }
        let def = tool_definition();
        assert!(def.parameters["properties"].get("topic").is_some());
    }

    #[test]
    fn params_accept_the_experience_fields() {
        let params: MemoryParams = serde_json::from_value(json!({
            "action": "attempt",
            "problem_key": "p",
            "what": "change",
            "predicted": ["a"],
            "accepted": false
        }))
        .unwrap();
        assert_eq!(params.problem_key.as_deref(), Some("p"));
        assert_eq!(params.predicted, Some(vec!["a".to_owned()]));
        assert_eq!(params.accepted, Some(false));
    }

    #[test]
    fn remember_bounds_texts_and_metadata() {
        let many = MemoryParams {
            texts: Some(vec!["x".to_owned(); MAX_LIST_ITEMS + 1]),
            ..MemoryParams::default()
        };
        assert!(many.validate_bounds().is_err());
        let combined = MemoryParams {
            text: Some("x".to_owned()),
            texts: Some(vec!["x".to_owned(); MAX_LIST_ITEMS]),
            ..MemoryParams::default()
        };
        assert!(combined.validate_bounds().is_err());
        let big = MemoryParams {
            metadata: Some(json!({"note": "x".repeat(MAX_METADATA_CHARS)})),
            ..MemoryParams::default()
        };
        assert!(big.validate_bounds().is_err());
        let ok = MemoryParams {
            text: Some("x".to_owned()),
            metadata: Some(json!({"note": "ok"})),
            ..MemoryParams::default()
        };
        assert!(ok.validate_bounds().is_ok());
    }

    #[test]
    fn experience_arguments_take_exactly_one_problem_source() {
        let cited = ExperienceArgs {
            problem_key: Some("p".into()),
            rationale: "why".into(),
            ..ExperienceArgs::default()
        };
        cited.validate().unwrap();
        let opened = ExperienceArgs {
            new_problem: Some("a race".into()),
            rationale: "why".into(),
            ..ExperienceArgs::default()
        };
        opened.validate().unwrap();
        let both = ExperienceArgs {
            problem_key: Some("p".into()),
            new_problem: Some("a race".into()),
            rationale: "why".into(),
            ..ExperienceArgs::default()
        };
        assert!(both.validate().is_err());
        let neither = ExperienceArgs {
            rationale: "why".into(),
            ..ExperienceArgs::default()
        };
        assert!(neither.validate().is_err());
    }

    #[test]
    fn experience_targets_name_fields_and_hash_values() {
        let changes = vec![gents_documents::patch::FieldDelta {
            field: "model_name".into(),
            from: json!("old-secret-model"),
            to: json!("new-secret-model"),
        }];
        let target = ExperienceTarget::from_changes(
            gents_documents::patch::SelfConfigTarget::Agent.collection_name(),
            "agent-1",
            Some("doc-1".into()),
            &changes,
        );
        assert_eq!(
            target.collection,
            gents_documents::patch::SelfConfigTarget::Agent.collection_name()
        );
        assert_eq!(target.target_id, "agent-1");
        assert_eq!(target.doc_id.as_deref(), Some("doc-1"));
        assert_eq!(target.fields.len(), 1);
        assert_eq!(target.fields[0].field, "model_name");
        for digest in [&target.fields[0].from_sha256, &target.fields[0].to_sha256] {
            assert_eq!(digest.len(), 64, "sha256 hex");
            assert!(digest.chars().all(|digit| digit.is_ascii_hexdigit()));
        }
        assert_ne!(target.fields[0].from_sha256, target.fields[0].to_sha256);
        let serialized = serde_json::to_string(&[&target]).unwrap();
        assert!(!serialized.contains("secret-model"), "{serialized}");
        assert_eq!(
            change_summary(
                gents_documents::patch::SelfConfigTarget::Agent.collection_name(),
                "agent-1",
                &changes
            ),
            format!(
                "{} agent-1: model_name",
                gents_documents::patch::SelfConfigTarget::Agent.collection_name()
            )
        );
    }

    /// A memory is filed only under the session its call names. A foreign
    /// request with the caller's request_id offers no other.
    #[nuclei::test]
    async fn a_foreign_request_names_no_session_for_a_memory() {
        use gents_session::test_support::{file_row, AgentHome};
        let home = AgentHome::start("memory-foreign-request").await;
        let file_foreign = |request_id: &'static str, session: &'static str| {
            file_row(
                &home.user_access,
                home.node_did(),
                session,
                home.agent_did(),
                ("AgentRequest", gents_protocol::schemas::AGENT_REQUEST),
                json!({
                    "request_id": request_id, "retry_key": session, "purpose": "normal",
                    "node_did": home.node_did(), "session_id": "gone", "session_doc_id": session,
                    "agent_did": home.agent_did(), "content": "foreign",
                    "executed_model_name": "foreign-model",
                    "lifecycle_state": "completed", "created_at": "2026-01-01T00:00:00Z",
                }),
            )
        };
        file_foreign("subject", "foreign-session").await;
        let embedder = embedder().await.unwrap();
        let tool = MemoryTool {
            node: home.node.clone(),
            node_did: home.node_did().to_owned(),
            agent_did: home.agent_did().to_owned(),
            access: home.agent_access.clone(),
        };
        let store = tool.store(&embedder).await.unwrap();
        let runtime = gents_loop::tool_call_lifecycle::runtime::CurrentToolRuntimeContext {
            deadline_at: None,
            cancellation_token: Default::default(),
            workspace_cwd: None,
            session_id: Some("gone".into()),
            live_output: None,
            background: false,
            correlation: None,
            source_fields: Default::default(),
            requester_did: None,
            node_did: None,
            agent_did: None,
            request_id: Some("subject".into()),
        };
        let refused = store.session_scope(Some(&runtime), None).await.unwrap_err();
        assert!(
            refused.to_string().contains("no readable document"),
            "{refused}"
        );
        let context = store
            .caller_context(Some("subject"), Some("gone"))
            .await
            .unwrap();
        assert_eq!(context.executed_model_name, None);
        home.node.shutdown().await.expect("node shutdown");
    }
}
