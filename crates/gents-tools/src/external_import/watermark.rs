use std::collections::BTreeMap;

use anyhow::{Context as _, Result};
use gents_protocol::document_query::{
    fields::{agent, external_import_cursor},
    Filter, Query, Selection,
};
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Lean `Tools.ExternalImport.CursorStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorStatus {
    Absent,
    Imported,
    Errored,
}

impl CursorStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Imported => "imported",
            Self::Errored => "errored",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "imported" => Self::Imported,
            "error" | "errored" => Self::Errored,
            _ => Self::Absent,
        }
    }
}

/// Lean `Tools.ExternalImport.OffsetRelation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OffsetRelation {
    Unchanged,
    Grew,
    Shrank,
}

/// Lean `Tools.ExternalImport.PrefixRelation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrefixRelation {
    Matched,
    Diverged,
}

/// Lean `Tools.ExternalImport.SyncAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncAction {
    SkipUnchanged,
    ImportFull,
    AppendIncremental,
    ReindexInPlace,
    ReindexNewGeneration,
}

/// Lean `Tools.ExternalImport.statMaySkip`.
pub fn stat_may_skip(
    status: CursorStatus,
    mtime_same: bool,
    byte_len_same: bool,
    options_changed: bool,
    force: bool,
) -> bool {
    !force && !options_changed && status == CursorStatus::Imported && mtime_same && byte_len_same
}

/// Lean `Tools.ExternalImport.decideSync`.
pub fn decide_sync(
    status: CursorStatus,
    offset: OffsetRelation,
    prefix_rel: PrefixRelation,
    options_changed: bool,
    force: bool,
) -> SyncAction {
    match status {
        CursorStatus::Absent => SyncAction::ImportFull,
        CursorStatus::Errored => {
            if options_changed {
                SyncAction::ReindexNewGeneration
            } else {
                match (offset, prefix_rel) {
                    (OffsetRelation::Shrank, _)
                    | (OffsetRelation::Unchanged, PrefixRelation::Diverged)
                    | (OffsetRelation::Grew, PrefixRelation::Diverged) => {
                        SyncAction::ReindexNewGeneration
                    }
                    (OffsetRelation::Unchanged, PrefixRelation::Matched)
                    | (OffsetRelation::Grew, PrefixRelation::Matched) => SyncAction::ReindexInPlace,
                }
            }
        }
        CursorStatus::Imported => {
            if options_changed {
                SyncAction::ReindexNewGeneration
            } else {
                match (offset, prefix_rel) {
                    (OffsetRelation::Shrank, _)
                    | (OffsetRelation::Unchanged, PrefixRelation::Diverged)
                    | (OffsetRelation::Grew, PrefixRelation::Diverged) => {
                        SyncAction::ReindexNewGeneration
                    }
                    (OffsetRelation::Grew, PrefixRelation::Matched) => {
                        SyncAction::AppendIncremental
                    }
                    (OffsetRelation::Unchanged, PrefixRelation::Matched) => {
                        if force {
                            SyncAction::ReindexInPlace
                        } else {
                            SyncAction::SkipUnchanged
                        }
                    }
                }
            }
        }
    }
}

pub fn compare_offset(previous: i64, current: i64) -> OffsetRelation {
    match current.cmp(&previous) {
        std::cmp::Ordering::Equal => OffsetRelation::Unchanged,
        std::cmp::Ordering::Greater => OffsetRelation::Grew,
        std::cmp::Ordering::Less => OffsetRelation::Shrank,
    }
}

pub fn compare_prefix_hash(
    stored_hash: Option<&str>,
    offset: OffsetRelation,
    full_hash: &str,
    prefix_hash_at_cursor: Option<&str>,
) -> PrefixRelation {
    let Some(stored) = stored_hash else {
        return PrefixRelation::Diverged;
    };
    match offset {
        OffsetRelation::Unchanged => {
            if stored == full_hash {
                PrefixRelation::Matched
            } else {
                PrefixRelation::Diverged
            }
        }
        OffsetRelation::Grew => {
            if prefix_hash_at_cursor.is_some_and(|prefix| prefix == stored) {
                PrefixRelation::Matched
            } else {
                PrefixRelation::Diverged
            }
        }
        OffsetRelation::Shrank => PrefixRelation::Diverged,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredCursor {
    pub doc_id: String,
    pub agent_did: String,
    pub cursor_key: String,
    pub source: String,
    pub source_path: String,
    pub session_id: Option<String>,
    pub last_mtime_ms: i64,
    pub last_byte_offset: i64,
    pub last_step_index: i64,
    pub content_hash: Option<String>,
    pub include_tool_outputs: bool,
    pub generation: i64,
    pub status: CursorStatus,
    pub skip_reason: Option<String>,
    pub imported_at: Option<String>,
}

const CURSOR_FIELDS: &str = "_docID agent_did cursor_key source source_path session_id \
    last_mtime_ms last_byte_offset last_step_index content_hash include_tool_outputs \
    generation status skip_reason imported_at node_did agent { node_did agent_did }";

/// Whether a cursor belongs to the Agent it names.
fn filed_under_its_agent(row: &Value) -> bool {
    ["node_did", "agent_did"]
        .iter()
        .all(|field| row[field].is_string() && row["agent"][field] == row[field])
}

pub async fn load_cursors(
    access: &ConfigAccess,
    node_did: &str,
    agent_did: &str,
) -> Result<BTreeMap<String, StoredCursor>> {
    let rendered = Query::select(Selection::owned(CURSOR_FIELDS))
        .filter(
            Filter::eq(external_import_cursor::NODE_DID, node_did)
                .and(Filter::eq(external_import_cursor::AGENT_DID, agent_did)),
        )
        .render();
    let response = access
        .transact_readonly("external_import.load_cursors", |txn| {
            let rendered = rendered.clone();
            Box::pin(async move {
                txn.execute_with_variables(&rendered.document, &rendered.variables)
                    .await
            })
        })
        .await?;
    let mut map = BTreeMap::new();
    let rows = response
        .pointer("/data/ExternalImportCursor")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for row in rows.into_iter().filter(filed_under_its_agent) {
        if let Some(cursor) = decode_cursor(&row) {
            map.insert(cursor.cursor_key.clone(), cursor);
        }
    }
    Ok(map)
}

pub async fn load_all_node_cursors(
    access: &ConfigAccess,
    node_did: &str,
) -> Result<Vec<StoredCursor>> {
    let rendered = Query::select(Selection::owned(CURSOR_FIELDS))
        .filter(Filter::eq(external_import_cursor::NODE_DID, node_did))
        .render();
    let response = access
        .transact_readonly("external_import.load_all_cursors", |txn| {
            let rendered = rendered.clone();
            Box::pin(async move {
                txn.execute_with_variables(&rendered.document, &rendered.variables)
                    .await
            })
        })
        .await?;
    let rows = response
        .pointer("/data/ExternalImportCursor")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(rows
        .iter()
        .filter(|row| filed_under_its_agent(row))
        .filter_map(decode_cursor)
        .collect())
}

pub async fn load_cursor_in_txn(
    txn: &ConfigApplyTxn<'_>,
    agent_doc_id: &str,
    cursor_key: &str,
) -> Result<Option<StoredCursor>> {
    let rendered = Query::select(Selection::owned(CURSOR_FIELDS))
        .filter(Filter::all([
            Filter::eq(external_import_cursor::AGENT_ID, agent_doc_id),
            Filter::eq(external_import_cursor::CURSOR_KEY, cursor_key),
        ]))
        .limit(1)
        .render();
    let response = txn
        .execute_with_variables(&rendered.document, &rendered.variables)
        .await?;
    Ok(response
        .pointer("/data/ExternalImportCursor/0")
        .filter(|row| filed_under_its_agent(row))
        .and_then(decode_cursor))
}

pub struct CursorWrite<'a> {
    pub cursor_key: &'a str,
    pub node_did: &'a str,
    pub agent_did: &'a str,
    pub agent_doc_id: &'a str,
    pub source: &'a str,
    pub source_path: &'a str,
    pub session_id: Option<&'a str>,
    pub last_mtime_ms: i64,
    pub last_byte_offset: i64,
    pub last_step_index: i64,
    pub content_hash: &'a str,
    pub include_tool_outputs: bool,
    pub generation: i64,
    pub status: CursorStatus,
    pub skip_reason: Option<&'a str>,
    pub imported_at: &'a str,
}

pub async fn upsert_cursor_in_txn(
    txn: &ConfigApplyTxn<'_>,
    expected_generation: Option<i64>,
    expected_offset: Option<i64>,
    write: CursorWrite<'_>,
) -> Result<String> {
    let existing = load_cursor_in_txn(txn, write.agent_doc_id, write.cursor_key).await?;
    if let Some(current) = &existing {
        if let Some(exp_gen) = expected_generation {
            anyhow::ensure!(
                current.generation == exp_gen,
                "concurrent external import updated cursor '{}' generation ({} != {exp_gen})",
                write.cursor_key,
                current.generation
            );
        }
        if let Some(exp_off) = expected_offset {
            anyhow::ensure!(
                current.last_byte_offset == exp_off,
                "concurrent external import advanced cursor '{}' offset ({} != {exp_off})",
                write.cursor_key,
                current.last_byte_offset
            );
        }
    }
    let mut input = serde_json::json!({
        "source": write.source,
        "source_path": write.source_path,
        "last_mtime_ms": write.last_mtime_ms,
        "last_byte_offset": write.last_byte_offset,
        "last_step_index": write.last_step_index,
        "content_hash": write.content_hash,
        "include_tool_outputs": write.include_tool_outputs,
        "generation": write.generation,
        "status": write.status.as_str(),
        "imported_at": write.imported_at,
    });
    if let Some(session_id) = write.session_id {
        input["session_id"] = serde_json::json!(session_id);
    }
    if let Some(skip_reason) = write.skip_reason {
        input["skip_reason"] = serde_json::json!(skip_reason);
    }
    if let Some(existing) = existing {
        let mutation = format!(
            "mutation($input: ExternalImportCursorMutationInputArg!) {{ update_ExternalImportCursor(docID: \"{}\", input: $input) {{ _docID }} }}",
            gents_store::graphql::escape_graphql_string(&existing.doc_id)
        );
        txn.execute_client_signed_update(
            &mutation,
            &serde_json::json!({ "input": input }),
            gents_protocol::schemas::EXTERNAL_IMPORT_CURSOR,
        )
        .await?;
        Ok(existing.doc_id)
    } else {
        input["_agentID"] = serde_json::json!(write.agent_doc_id);
        input["cursor_key"] = serde_json::json!(write.cursor_key);
        input["node_did"] = serde_json::json!(write.node_did);
        input["agent_did"] = serde_json::json!(write.agent_did);
        const CREATE_CURSOR_MUTATION: &str =
            "mutation($input: ExternalImportCursorMutationInputArg!) { create_ExternalImportCursor(input: $input) { _docID } }";
        let response = txn
            .execute_client_signed_create(
                CREATE_CURSOR_MUTATION,
                &serde_json::json!({ "input": input }),
                gents_protocol::schemas::EXTERNAL_IMPORT_CURSOR,
            )
            .await?;
        let doc_id = gents_store::graphql::created_doc_id(&response, "ExternalImportCursor")?;
        txn.add_resource_relationship(
            "ExternalImportCursor",
            &doc_id,
            "parent",
            "agents",
            write.agent_doc_id,
        )
        .await?;
        Ok(doc_id)
    }
}

pub(crate) async fn load_agent_doc_id(
    access: &ConfigAccess,
    node_did: &str,
    agent_did: &str,
) -> Result<String> {
    let rendered = Query::select(Selection::owned("_docID"))
        .filter(Filter::all([
            Filter::eq(agent::NODE_DID, node_did),
            Filter::eq(agent::AGENT_DID, agent_did),
        ]))
        .limit(1)
        .render();
    let response = access
        .transact_readonly("external_import.load_agent", |txn| {
            let rendered = rendered.clone();
            Box::pin(async move {
                txn.execute_with_variables(&rendered.document, &rendered.variables)
                    .await
            })
        })
        .await?;
    response
        .pointer("/data/Agent/0/_docID")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .with_context(|| format!("Agent document '{agent_did}' not found on node '{node_did}'"))
}

fn decode_cursor(row: &Value) -> Option<StoredCursor> {
    Some(StoredCursor {
        doc_id: row.get("_docID")?.as_str()?.to_owned(),
        agent_did: row
            .get("agent_did")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        cursor_key: row.get("cursor_key")?.as_str()?.to_owned(),
        source: row
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        source_path: row
            .get("source_path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        session_id: row
            .get("session_id")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
        last_mtime_ms: row
            .get("last_mtime_ms")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        last_byte_offset: row
            .get("last_byte_offset")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        last_step_index: row
            .get("last_step_index")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        content_hash: row
            .get("content_hash")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
        include_tool_outputs: row
            .get("include_tool_outputs")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        generation: row.get("generation").and_then(Value::as_i64).unwrap_or(0),
        status: CursorStatus::parse(row.get("status").and_then(Value::as_str).unwrap_or("")),
        skip_reason: row
            .get("skip_reason")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
        imported_at: row
            .get("imported_at")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_decision_matches_lean_model() {
        use gents_lean_vocab::families::tools_external_import_decide_sync as fam;
        fam::replay(
            |input: &fam::Input<CursorStatus, OffsetRelation, PrefixRelation>| {
                decide_sync(
                    input.status,
                    input.offset,
                    input.prefix_rel,
                    input.options_changed,
                    input.force,
                )
            },
        );
    }

    #[test]
    fn stat_may_skip_matches_lean_model() {
        use gents_lean_vocab::families::tools_external_import_stat_may_skip as fam;
        fam::replay(|input: &fam::Input<CursorStatus>| {
            stat_may_skip(
                input.status,
                input.mtime_same,
                input.byte_len_same,
                input.options_changed,
                input.force,
            )
        });
    }

    #[nuclei::test]
    async fn session_writer_participant_is_refused_external_import_cursor_creation() {
        use gents_session::test_support::AgentHome;
        use gents_store::config_client::TransactionFailure as _;
        use gents_store::identity::{GrantSet, NodeIdentity as _};

        let db = AgentHome::start("import-cursor-participant-isolation").await;
        let node_did = db.home.node_did().to_owned();
        let agent_did = db.agent_did().to_owned();
        let agent_doc_id = load_agent_doc_id(&db.home.user_access, &node_did, &agent_did)
            .await
            .unwrap();

        let participant = nuclei::task::spawn_blocking(|| {
            gents_store::test_support::test_identity("import-cursor-session-writer")
        })
        .await;
        let participant_did: identity::Did = participant.did().parse().unwrap();
        GrantSet::AgentBaseline
            .grant(&db.home.node_access(), &participant_did)
            .await
            .unwrap();
        db.home
            .user_access
            .add_actor_relationship("Agent", &agent_doc_id, "session_writer", &participant_did)
            .await
            .unwrap();
        let participant_access = db.home.client_access(&participant);

        let refused = participant_access
            .transact_write("test.participant_create_cursor", |txn| {
                let (node_did, agent_did, agent_doc_id) = (&node_did, &agent_did, &agent_doc_id);
                Box::pin(async move {
                    upsert_cursor_in_txn(
                        txn,
                        None,
                        None,
                        CursorWrite {
                            cursor_key: "claude:forged",
                            node_did,
                            agent_did,
                            agent_doc_id,
                            source: "claude",
                            source_path: "/tmp/forged.jsonl",
                            session_id: None,
                            last_mtime_ms: 1,
                            last_byte_offset: 10,
                            last_step_index: 1,
                            content_hash: "abc",
                            include_tool_outputs: false,
                            generation: 1,
                            status: CursorStatus::Imported,
                            skip_reason: None,
                            imported_at: "2026-01-01T00:00:00Z",
                        },
                    )
                    .await
                })
            })
            .await
            .expect_err("a session_writer participant must not create an ExternalImportCursor");
        assert!(
            refused
                .config_client_error()
                .is_some_and(|error| error.is_create_refused() || error.is_permission_denied()),
            "{refused:#}"
        );
    }
}
