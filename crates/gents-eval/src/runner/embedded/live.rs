use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use anyhow::Result;
use serde_json::Value;

use crate::runner::embedded::executor::capture::{
    capture_documents_with_access, documents_capture_query,
};
use crate::runner::embedded::executor::scope::{TrialScope, TrialScopeHandle};
use crate::runner::embedded::executor::usage::{trial_charge, trial_rows, ToolRow, TrialRows};
use crate::runner::embedded::live_context::{session_contexts, ContextEventRow};
use crate::runner::executor::{Capture, StageSpec};
use crate::runner::progress::{LastToolCall, LiveSnapshot, ToolTally};
use gents_protocol::document_query::{fields, Filter, Query, QuerySet, Selection};
use gents_protocol::request_admission::RequestPurpose;
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;

const CONFIGURATION: [Collection; 11] = [
    Collection::Agent,
    Collection::AgentContext,
    Collection::Tools,
    Collection::InferenceProfile,
    Collection::InferenceExecution,
    Collection::AgentTarget,
    Collection::DatastoreToolSurface,
    Collection::EventSource,
    Collection::Trigger,
    Collection::Task,
    Collection::Schedule,
];

pub(super) struct LiveObserver<'a> {
    access: &'a ConfigAccess,
    trial_did: &'a str,
    scope: &'a TrialScopeHandle,
    installed: BTreeSet<String>,
    started: Instant,
    captures: Vec<(&'a str, &'a str, &'a Value)>,
}

impl<'a> LiveObserver<'a> {
    pub(super) async fn new(
        access: &'a ConfigAccess,
        trial_did: &'a str,
        scope: &'a TrialScopeHandle,
        stages: &'a [StageSpec],
    ) -> Self {
        let installed = access.collection_names().await.unwrap_or_default();
        let mut captures: Vec<(&str, &str, &Value)> = Vec::new();
        for capture in stages.iter().flat_map(|stage| &stage.captures) {
            if let Capture::Documents {
                name,
                collection,
                filter,
                ..
            } = capture
            {
                captures.retain(|(named, ..)| named != name);
                captures.push((name, collection, filter));
            }
        }
        Self {
            access,
            trial_did,
            scope,
            installed,
            started: Instant::now(),
            captures,
        }
    }

    pub(super) async fn snapshot(&self) -> Result<LiveSnapshot> {
        let registered = self.access.collection_names().await?;
        let schemas: Vec<String> = registered.difference(&self.installed).cloned().collect();
        let current = self.scope.snapshot();
        let (mut snapshot, trial_rows) = activity_with_rows(self.access, &current).await?;
        snapshot.observed_at =
            chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        snapshot.elapsed_secs = self.started.elapsed().as_secs();

        let counted: BTreeSet<&str> = CONFIGURATION
            .iter()
            .map(|collection| collection.graphql_type())
            .chain(self.captures.iter().map(|(_, collection, _)| *collection))
            .chain(schemas.iter().map(String::as_str))
            .filter(|collection| capture_collection_registered(&registered, collection))
            .collect();
        for collection in counted {
            let rows = if collection == Collection::Agent.graphql_type() {
                Some(trial_rows.existing_agent_docs as u64)
            } else if collection == Collection::Trigger.graphql_type() {
                Some(trial_rows.existing_trigger_docs as u64)
            } else if collection == gents_protocol::schemas::INFERENCE_BACKEND_NAME {
                capture_documents_with_access(
                    self.access,
                    collection,
                    &serde_json::json!({}),
                    &[],
                    self.trial_did,
                )
                .await
                .ok()
                .map(|rows| rows.len() as u64)
            } else {
                let query = format!("{{ {collection} {{ _docID }} }}");
                count(self.access, &query, collection).await
            };
            if let Some(rows) = rows {
                snapshot.documents.insert(collection.to_owned(), rows);
            }
        }
        for (name, collection, filter) in &self.captures {
            if !capture_collection_registered(&registered, collection) {
                continue;
            }
            let rows = if *collection == gents_protocol::schemas::INFERENCE_BACKEND_NAME {
                capture_documents_with_access(self.access, collection, filter, &[], self.trial_did)
                    .await
                    .ok()
                    .map(|rows| rows.len() as u64)
            } else {
                let Ok(query) = documents_capture_query(collection, filter, &[], self.trial_did)
                else {
                    continue;
                };
                count(self.access, &query, collection).await
            };
            if let Some(rows) = rows {
                snapshot.captures.insert((*name).to_owned(), rows);
            }
        }
        snapshot.schemas = schemas;
        Ok(snapshot)
    }
}

fn capture_collection_registered(registered: &BTreeSet<String>, collection: &str) -> bool {
    registered.contains(collection)
        || (collection == gents_protocol::schemas::INFERENCE_BACKEND_NAME
            && registered.contains(gents_protocol::schemas::INFERENCE_BACKEND_METADATA_NAME))
}

#[cfg(test)]
pub(super) async fn activity(access: &ConfigAccess, scope: &TrialScope) -> Result<LiveSnapshot> {
    activity_with_rows(access, scope)
        .await
        .map(|(snapshot, _)| snapshot)
}

async fn activity_with_rows(
    access: &ConfigAccess,
    scope: &TrialScope,
) -> Result<(LiveSnapshot, TrialRows)> {
    let rows = trial_rows(access, scope).await?;
    let charged = trial_charge(&rows);
    let last_tool = last_tool_call(access, &rows.tools).await;
    let (compactions, reductions) = load_context_events(access, &scope.node_did).await?;

    let mut tools: BTreeMap<String, ToolTally> = BTreeMap::new();
    let mut failed_tool_calls = 0;
    for call in &rows.tools {
        let failed = matches!(call.lifecycle_state.as_deref(), Some("failed" | "timedOut"));
        let tally = tools.entry(call.tool_name.clone()).or_default();
        tally.calls += 1;
        if failed {
            tally.failed += 1;
            failed_tool_calls += 1;
        }
    }
    let requests = rows
        .requests
        .iter()
        .filter(|request| request.purpose.as_deref() == Some(RequestPurpose::PUBLIC.as_str()))
        .count() as u64;
    let contexts = session_contexts(&rows, &compactions, &reductions);
    let snapshot = LiveSnapshot {
        requests,
        model_turns: charged.calls,
        input_tokens: charged.usage.input_tokens,
        output_tokens: charged.usage.output_tokens,
        session_contexts: Some(contexts),
        reported_input_tokens: Some(charged.reported_input_tokens),
        reported_output_tokens: Some(charged.reported_output_tokens),
        tool_calls: rows.tools.len() as u64,
        failed_tool_calls,
        tools,
        last_tool,
        ..LiveSnapshot::default()
    };
    Ok((snapshot, rows))
}

async fn load_context_events(
    access: &ConfigAccess,
    node_did: &str,
) -> Result<(Vec<ContextEventRow>, Vec<ContextEventRow>)> {
    use fields::{compaction_entry as compaction, provider_context_reduction as reduction};
    let read = QuerySet::new()
        .plain(
            &Query::select(
                Selection::new()
                    .field(compaction::NODE_DID)
                    .field(compaction::SESSION_ID)
                    .field(compaction::REQUESTER_DID),
            )
            .filter(Filter::eq(compaction::NODE_DID, node_did)),
        )
        .plain(
            &Query::select(
                Selection::new()
                    .field(reduction::NODE_DID)
                    .field(reduction::SESSION_ID)
                    .field(reduction::REQUESTER_DID),
            )
            .filter(Filter::eq(reduction::NODE_DID, node_did)),
        )
        .render();
    let response = access.read(&read).await?;
    let decode = |collection: &str| -> Vec<ContextEventRow> {
        response
            .get("data")
            .and_then(|data| data.get(collection))
            .filter(|rows| rows.is_array())
            .and_then(|rows| serde_json::from_value(rows.clone()).ok())
            .unwrap_or_default()
    };
    Ok((
        decode("CompactionEntry"),
        decode("ProviderContextReduction"),
    ))
}

fn started_key(row: &ToolRow) -> (Option<chrono::DateTime<chrono::Utc>>, &str, &str) {
    let parsed = row
        .started_at
        .as_deref()
        .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
        .map(|dt| dt.with_timezone(&chrono::Utc));
    (
        parsed,
        row.started_at.as_deref().unwrap_or_default(),
        row.doc_id.as_deref().unwrap_or_default(),
    )
}

async fn last_tool_call(access: &ConfigAccess, tools: &[ToolRow]) -> Option<LastToolCall> {
    let row = tools
        .iter()
        .max_by(|left, right| started_key(left).cmp(&started_key(right)))?;
    let result = match (
        row.doc_id.as_deref(),
        row.node_did.as_deref(),
        row.session_id.as_deref(),
    ) {
        (Some(doc_id), Some(node_did), Some(session_id)) => {
            gents_session::tool_call::query::result::load_tool_call_presentation(
                access,
                doc_id,
                node_did,
                session_id,
                row.requester_did.as_deref(),
            )
            .await
            .map_err(|error| {
                tracing::debug!(error = %format!("{error:#}"), "eval last tool presentation was not read");
            })
            .ok()
            .and_then(|read| read.result)
        }
        _ => None,
    };
    Some(LastToolCall {
        tool_name: row.tool_name.clone(),
        state: row.lifecycle_state.clone(),
        result: result.map(|result| one_line(&result, LastToolCall::RESULT_CHARS)),
    })
}

fn one_line(text: &str, max: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match collapsed.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &collapsed[..at]),
        None => collapsed,
    }
}

async fn count(access: &ConfigAccess, query: &str, collection: &str) -> Option<u64> {
    match access.execute(query).await {
        Ok(response) => Some(
            response
                .get("data")
                .and_then(|data| data.get(collection))
                .and_then(Value::as_array)
                .map_or(0, |rows| rows.len() as u64),
        ),
        Err(error) => {
            tracing::debug!(
                error = %format!("{error:#}"),
                collection,
                "eval trial live count was not read"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_store::graphql::{created_doc_id, escape_graphql_string};

    #[nuclei::test]
    async fn pending_usage_keeps_reported_tokens_visible_without_claiming_an_exact_total() {
        let home = super::super::home::EmbeddedHome::create_temp("live-partial-usage")
            .await
            .unwrap();
        let node_did = escape_graphql_string(home.did());
        let trial_req = ConfigAccess::write_local(
            &home.node,
            "eval.test.live_request", &gents_store::test_support::filed_rows(&home.node, &format!(
                r#"mutation {{ create_AgentRequest(input: {{ request_id: "trial-req", purpose: "normal", node_did: "{node_did}", requester_did: "{node_did}", agent_did: "trial-agent", session_id: "trial-session", content: "x", execution_origin: "interactive", lifecycle_state: "processing", created_at: "2026-01-01T00:00:00Z" }}) {{ _docID }} }}"#
            )).await,
        )
        .await
        .unwrap();
        let trial_req_doc = created_doc_id(&trial_req, "AgentRequest").unwrap();
        let foreign_req = ConfigAccess::write_local(
            &home.node,
            "eval.test.foreign_request", &gents_store::test_support::filed_rows(&home.node, &format!(
                r#"mutation {{ create_AgentRequest(input: {{ request_id: "foreign-req", purpose: "normal", node_did: "{node_did}", requester_did: "did:key:foreign", agent_did: "foreign-agent", session_id: "foreign-session", content: "y", execution_origin: "interactive", lifecycle_state: "processing", created_at: "2026-01-01T00:00:00Z" }}) {{ _docID }} }}"#
            )).await,
        )
        .await
        .unwrap();
        let foreign_req_doc = created_doc_id(&foreign_req, "AgentRequest").unwrap();

        for mutation in [
            format!(
                r#"mutation {{ create_InferenceCall(input: {{ call_id: "done", request_id: "trial-req", request_doc_id: "{trial_req_doc}", node_did: "{node_did}", call_seq: 0, call_state: "completed", prompt_tokens: 112, completion_tokens: 20 }}) {{ _docID }} }}"#
            ),
            format!(
                r#"mutation {{ create_InferenceCall(input: {{ call_id: "pending", request_id: "trial-req", request_doc_id: "{trial_req_doc}", node_did: "{node_did}", call_seq: 1, call_state: "running" }}) {{ _docID }} }}"#
            ),
            format!(
                r#"mutation {{ create_InferenceCall(input: {{ call_id: "foreign", request_id: "foreign-req", request_doc_id: "{foreign_req_doc}", node_did: "{node_did}", call_seq: 0, call_state: "completed", prompt_tokens: 9999, completion_tokens: 8888 }}) {{ _docID }} }}"#
            ),
        ] {
            let mutation = gents_store::test_support::filed_rows(&home.node, &mutation).await;
            ConfigAccess::write_local(&home.node, "eval.test.live_usage", &mutation)
                .await
                .unwrap();
        }
        let scope = TrialScope::new(home.did(), "trial-session");
        let live = activity(&ConfigAccess::local(home.node.clone()), &scope)
            .await
            .unwrap();
        assert_eq!(live.requests, 1);
        assert_eq!(live.model_turns, 2);
        assert_eq!(live.input_tokens, None);
        assert_eq!(live.output_tokens, None);
        assert_eq!(live.reported_input_tokens, Some(112));
        assert_eq!(live.reported_output_tokens, Some(20));

        ConfigAccess::write_local(
            &home.node,
            "eval.test.live_usage_complete",
            r#"mutation { update_InferenceCall(filter: {call_id: {_eq: "pending"}}, input: {call_state: "completed", prompt_tokens: 8, completion_tokens: 3}) { _docID } }"#,
        )
        .await
        .unwrap();
        let live = activity(&ConfigAccess::local(home.node.clone()), &scope)
            .await
            .unwrap();
        assert_eq!(live.input_tokens, Some(120));
        assert_eq!(live.output_tokens, Some(23));
        assert_eq!(live.reported_input_tokens, live.input_tokens);
        assert_eq!(live.reported_output_tokens, live.output_tokens);
        home.node.shutdown().await.expect("shutdown node");
    }

    #[nuclei::test]
    async fn last_tool_reads_canonical_delivery_and_keeps_running_calls_visible() {
        let fixture = gents_toolcalls::call::lifecycle::admission_fixture::published_admission(
            gents_toolcalls::call::lifecycle::admission_fixture::PublishedAdmissionOptions {
                name: "eval-last-tool".to_owned(),
                composition: gents_observe::lifecycle_hooks::composition(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let gents_toolcalls::call::lifecycle::admission_fixture::PublishedAdmission {
            node,
            path,
            mut tool,
            node_did,
            client,
            ..
        } = fixture;
        let session_id = client
            .execute("{ AgentRequest { session_id } }")
            .await
            .unwrap()["data"]["AgentRequest"][0]["session_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let scope = TrialScope::new(&node_did, &session_id);
        let running = activity(&client, &scope)
            .await
            .unwrap()
            .last_tool
            .expect("running tool");
        assert_eq!(running.state.as_deref(), Some("running"));
        assert_eq!(running.result, None);
        tool.complete("saved\n  the record").await.unwrap();
        let finished = activity(&client, &scope)
            .await
            .unwrap()
            .last_tool
            .expect("completed tool");
        assert_eq!(finished.state.as_deref(), Some("completed"));
        assert_eq!(finished.result.as_deref(), Some("saved the record"));
        node.shutdown().await.expect("shutdown node");
        std::fs::remove_dir_all(path).unwrap();
    }
}
