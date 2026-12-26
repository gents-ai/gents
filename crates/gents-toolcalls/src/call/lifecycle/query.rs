mod accepted;
#[cfg(test)]
use gents_session::tool_call::query::result::load_tool_call_read_in_txn;
pub use gents_session::tool_call::query::result::{
    load_tool_call_arguments, load_tool_call_file_changes, load_tool_call_presentation,
    load_tool_call_result, load_tool_file_change_observation, render_tool_result,
    CanonicalToolCallPresentation, ToolFileChangeRead,
};

use std::sync::Arc;

use anyhow::{anyhow, Result};
use defra_node::Node as EmbeddedNode;
use serde::Deserialize;

use gents_store::config_client::{ConfigAccess, ConfigApplyTxn};
use gents_store::graphql::escape_graphql_string;

use super::{AwaitMode, FailureClass, SelectedToolIdentity, ToolCallLifecycle};
use gents_protocol::tool_call::{CancelCause, ToolCallState};

fn decode_selected_tool_identity(
    service_id: Option<String>,
    tool_name: Option<String>,
) -> Result<Option<SelectedToolIdentity>> {
    match (service_id, tool_name) {
        (None, None) => Ok(None),
        (Some(service_id), Some(tool_name))
            if !service_id.trim().is_empty() && !tool_name.trim().is_empty() =>
        {
            Ok(Some(SelectedToolIdentity {
                service_id,
                tool_name,
            }))
        }
        _ => anyhow::bail!(
            "AgentToolCall selected tool identity must contain both non-empty \
             selected_service_id and selected_tool_name"
        ),
    }
}

#[derive(Debug, Deserialize)]
struct ToolCallRow {
    #[serde(rename = "_docID")]
    doc_id: String,
    session_id: String,
    tool_call_id: String,
    #[serde(default)]
    request_id: Option<String>,
    #[serde(default)]
    request_doc_id: Option<String>,
    #[serde(default)]
    node_did: Option<String>,
    #[serde(default)]
    requester_did: Option<String>,
    message_sequence: u32,
    tool_name: String,
    lifecycle_state: Option<String>,
    started_at: Option<String>,
    #[serde(default)]
    completed_at: Option<String>,
    #[serde(default)]
    deadline_at: Option<String>,
    tool_failure_class: Option<String>,
    cancel_cause: Option<String>,
    selected_service_id: Option<String>,
    selected_tool_name: Option<String>,
    await_mode: Option<String>,
    #[serde(default)]
    spawned_by_tool_call_doc_id: Option<String>,
    plugin_parent_tool_call_doc_id: Option<String>,
    plugin_effect_ordinal: Option<u32>,
    #[serde(default)]
    job_pin: Option<gents_protocol::job::JobPin>,
}

impl ToolCallLifecycle {
    /// Reads without an actor. Agent-owned rows (the tool call, its request
    /// and session) are invisible to it, so it exists only for fixtures;
    /// runtime readers load as the owning Agent through `load_as`.
    #[cfg(test)]
    pub async fn load(
        node: Arc<EmbeddedNode>,
        session_id: &str,
        tool_call_id: &str,
    ) -> Result<Option<Self>> {
        let escaped_session_id = escape_graphql_string(session_id);
        let escaped_tool_call_id = escape_graphql_string(tool_call_id);
        Self::load_filtered(node, format!("session_id:{{_eq:\"{escaped_session_id}\"}},tool_call_id:{{_eq:\"{escaped_tool_call_id}\"}}")).await
    }

    pub async fn load_as(
        node: Arc<EmbeddedNode>,
        actor: identity::Did,
        session_id: &str,
        tool_call_id: &str,
    ) -> Result<Option<Self>> {
        let session = escape_graphql_string(session_id);
        let tool = escape_graphql_string(tool_call_id);
        let filter = format!("session_id:{{_eq:\"{session}\"}},tool_call_id:{{_eq:\"{tool}\"}}");
        ConfigAccess::transact_local_readonly(&node, Some(actor), "tool_call.load_as", |txn| {
            let node = node.clone();
            let filter = &filter;
            Box::pin(async move { Self::load_filtered_in_txn(txn, node, filter).await })
        })
        .await
    }

    pub async fn load_by_doc_id_as(
        node: Arc<EmbeddedNode>,
        actor: identity::Did,
        doc_id: &str,
        node_did: &str,
        session_id: &str,
        requester_did: Option<&str>,
    ) -> Result<Option<Self>> {
        ConfigAccess::transact_local_readonly(
            &node,
            Some(actor),
            "tool_call.load_by_doc_id_as",
            |txn| {
                let node = node.clone();
                Box::pin(async move {
                    Self::load_by_doc_id_in_txn(
                        txn,
                        node,
                        doc_id,
                        node_did,
                        session_id,
                        requester_did,
                    )
                    .await
                })
            },
        )
        .await
    }

    /// Reads without an actor; see [`Self::load`]. Runtime readers use
    /// `load_by_doc_id_as` or `load_by_doc_id_in_txn` with the owning Agent.
    #[cfg(test)]
    pub async fn load_by_doc_id(
        node: Arc<EmbeddedNode>,
        doc_id: &str,
        node_did: &str,
        session_id: &str,
        requester_did: Option<&str>,
    ) -> Result<Option<Self>> {
        ConfigAccess::transact_local_readonly(&node, None, "tool_call.load_by_doc_id", |txn| {
            let node = node.clone();
            Box::pin(async move {
                Self::load_by_doc_id_in_txn(txn, node, doc_id, node_did, session_id, requester_did)
                    .await
            })
        })
        .await
    }

    pub async fn load_by_doc_id_in_txn(
        txn: &ConfigApplyTxn<'_>,
        node: Arc<EmbeddedNode>,
        doc_id: &str,
        node_did: &str,
        session_id: &str,
        requester_did: Option<&str>,
    ) -> Result<Option<Self>> {
        let physical = escape_graphql_string(doc_id);
        let scope = gents_protocol::session::filed_session_scope_filter(
            node_did,
            session_id,
            requester_did,
        );
        Self::load_filtered_in_txn(txn, node, &format!("{scope},_docID:{{_eq:\"{physical}\"}}"))
            .await
    }

    #[cfg(test)]
    async fn load_filtered(node: Arc<EmbeddedNode>, filter: String) -> Result<Option<Self>> {
        ConfigAccess::transact_local_readonly(&node, None, "tool_call.load", |txn| {
            let node = node.clone();
            let filter = &filter;
            Box::pin(async move { Self::load_filtered_in_txn(txn, node, filter).await })
        })
        .await
    }

    async fn load_filtered_in_txn(
        txn: &ConfigApplyTxn<'_>,
        node: Arc<EmbeddedNode>,
        filter: &str,
    ) -> Result<Option<Self>> {
        let query = format!(
            r#"{{AgentToolCall(filter:{{{filter}}},limit:2){{
                    _docID
                    session_id
                    tool_call_id
                    request_id
                    request_doc_id
                    node_did
                    requester_did
                    message_sequence
                    tool_name
                    lifecycle_state
                    started_at
                    completed_at
                    deadline_at
                    tool_failure_class
                    cancel_cause
                    selected_service_id
                    selected_tool_name
                    await_mode
                    spawned_by_tool_call_doc_id
                    plugin_parent_tool_call_doc_id
                    plugin_effect_ordinal
                    job_pin
        }}}}"#
        );

        let resp = txn.execute_local_response(&query).await?;
        if resp.has_errors() {
            return Err(anyhow!(
                "load AgentToolCall query failed: {:?}",
                resp.errors
            ));
        }

        anyhow::ensure!(
            resp.data
                .as_ref()
                .and_then(|data| data.get("AgentToolCall"))
                .is_some(),
            "lifecycle query omitted AgentToolCall rows"
        );
        let mut rows: Vec<ToolCallRow> = gents_store::graphql::rows(&resp, "AgentToolCall")?;
        anyhow::ensure!(rows.len() <= 1, "ambiguous tool-call lifecycle identity");
        let Some(row) = rows.pop() else {
            return Ok(None);
        };

        let owner = row
            .node_did
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| anyhow!("AgentToolCall is missing node_did"))?;
        let spawned_by_tool_call_doc_id = row
            .spawned_by_tool_call_doc_id
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .map(str::to_owned);
        let plugin_effect =
            gents_session::session::plugin_effect_rows::PluginEffectBinding::decode(
                row.plugin_parent_tool_call_doc_id.as_deref(),
                row.plugin_effect_ordinal,
                spawned_by_tool_call_doc_id.is_some(),
                &row.tool_call_id,
            )?;
        let admission_doc_id = plugin_effect
            .as_ref()
            .map(|effect| effect.parent_tool_call_doc_id.as_str())
            .or(spawned_by_tool_call_doc_id.as_deref())
            .unwrap_or(&row.doc_id);
        let accepted = Self::load_accepted_binding_in_txn(
            txn,
            admission_doc_id,
            owner,
            &row.session_id,
            row.requester_did.as_deref(),
            false,
        )
        .await?;

        if let Some(effect) = plugin_effect.as_ref() {
            anyhow::ensure!(
                effect.parent_tool_call_doc_id != row.doc_id
                    && row.request_doc_id.as_deref() == Some(accepted.request_doc_id.as_str())
                    && row.message_sequence == accepted.message_sequence,
                "plugin effect has incoherent accepted-parent provenance"
            );
        } else if let Some(parent_doc_id) = spawned_by_tool_call_doc_id.as_deref() {
            anyhow::ensure!(
                parent_doc_id != row.doc_id
                    && row.request_doc_id.as_deref() == Some(accepted.request_doc_id.as_str())
                    && row.message_sequence == accepted.message_sequence
                    && accepted.tool_name == gents_protocol::tool_names::PROCESS_TOOL_NAME,
                "spawned lifecycle has incoherent accepted-parent provenance"
            );
        } else {
            anyhow::ensure!(
                row.request_doc_id.as_deref() == Some(accepted.request_doc_id.as_str())
                    && row.message_sequence == accepted.message_sequence
                    && row.tool_call_id == accepted.id
                    && row.tool_name == accepted.tool_name,
                "tool lifecycle changed while resolving its publication; retry the scoped read"
            );
        }

        let state = row
            .lifecycle_state
            .as_deref()
            .and_then(ToolCallState::from_persisted)
            .ok_or_else(|| anyhow!("AgentToolCall is missing a valid lifecycle_state"))?;

        let started_at = row
            .started_at
            .as_deref()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&chrono::Utc));

        let completed_at = row
            .completed_at
            .as_deref()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&chrono::Utc));

        let deadline_at = row
            .deadline_at
            .as_deref()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&chrono::Utc))
            .ok_or_else(|| anyhow!("AgentToolCall is missing a valid deadline_at"))?;

        let failure_class = row
            .tool_failure_class
            .as_deref()
            .and_then(FailureClass::from_persisted);

        let cancel_cause = row
            .cancel_cause
            .as_deref()
            .and_then(CancelCause::from_persisted);

        let await_mode = row
            .await_mode
            .as_deref()
            .and_then(AwaitMode::from_persisted)
            .ok_or_else(|| anyhow!("AgentToolCall is missing a valid await_mode"))?;

        if spawned_by_tool_call_doc_id.is_some() {
            anyhow::ensure!(
                await_mode == AwaitMode::Background,
                "spawned lifecycle must be background work"
            );
        }
        let arguments = if let Some(effect) = &plugin_effect {
            let binding = super::delivery::ToolOutputBinding {
                actor: accepted.actor.clone(),
                agent_signer: accepted.agent_signer.clone(),
                node: node.clone(),
                tool_call_doc_id: row.doc_id.clone(),
                request_doc_id: accepted.request_doc_id.clone(),
                session_id: row.session_id.clone(),
                node_did: owner.to_owned(),
                requester_did: row.requester_did.clone(),
            };
            let mut parent_binding = binding.clone();
            parent_binding.tool_call_doc_id = effect.parent_tool_call_doc_id.clone();
            super::plugin_effect::validate_parent(
                txn,
                &parent_binding,
                &accepted.accepted_header_doc_id,
                &accepted.execution_generation,
                row.message_sequence,
                deadline_at,
                false,
            )
            .await?;
            Some(
                super::plugin_effect::arguments_in_txn(
                    txn,
                    &binding,
                    &row.doc_id,
                    &accepted.execution_generation,
                    &row.tool_call_id,
                    &row.tool_name,
                )
                .await?
                .0,
            )
        } else if spawned_by_tool_call_doc_id.is_none() {
            Some(accepted.arguments.clone())
        } else {
            None
        };
        let selected_tool_identity =
            decode_selected_tool_identity(row.selected_service_id, row.selected_tool_name)?;

        let request_response = {
            use gents_protocol::document_query::{
                fields::agent_request as fields, session_scope, Filter, Query, Selection,
            };
            let rendered = Query::select(Selection::new().field(fields::REQUEST_ID))
                .filter(session_scope(
                    owner,
                    &row.session_id,
                    row.requester_did.as_deref(),
                ))
                .filter(Filter::eq(fields::DOC_ID, &accepted.request_doc_id))
                .limit(2)
                .render();
            txn.run_local_response(&rendered).await?
        };
        anyhow::ensure!(
            !request_response.has_errors(),
            "tool owner request lookup failed: {:?}",
            request_response.errors
        );
        let requests = request_response
            .data
            .as_ref()
            .and_then(|data| data.get("AgentRequest"))
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| anyhow!("tool owner request lookup omitted rows"))?;
        anyhow::ensure!(
            requests.len() == 1,
            "tool owner request is missing or ambiguous"
        );
        let request_id = requests[0]["request_id"]
            .as_str()
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| anyhow!("tool owner request is missing logical request_id"))?
            .to_owned();
        anyhow::ensure!(
            row.request_id.as_deref().is_none_or(|id| id == request_id),
            "tool logical request ID conflicts with physical owner"
        );
        let node_did = row
            .node_did
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| anyhow!("AgentToolCall is missing node_did"))?;

        Ok(Some(Self {
            actor: accepted.actor.clone(),
            agent_signer: accepted.agent_signer.clone(),
            node,
            request_id,
            request_doc_id: row.request_doc_id.filter(|value| !value.trim().is_empty()),
            session_id: row.session_id,
            node_did,
            requester_did: row.requester_did,
            tool_call_id: row.tool_call_id,
            call_id: if spawned_by_tool_call_doc_id.is_none() && plugin_effect.is_none() {
                accepted.call_id.clone()
            } else {
                None
            },
            message_sequence: row.message_sequence,
            kind: super::ToolRowKind::of_row(&row.tool_name, await_mode, row.job_pin.is_some()),
            tool_name: row.tool_name,
            accepted_header_doc_id: Some(accepted.accepted_header_doc_id),
            arguments,
            execution_generation: Some(accepted.execution_generation),
            plugin_receipt: None,
            plugin_writes: None,
            plugin_writes_refusal: None,
            file_capture: None,
            spawned_by_tool_call_doc_id,
            plugin_effect,
            doc_id: Some(row.doc_id),
            deadline_at,
            state,
            started_at,
            completed_at,
            failure_class,
            cancel_cause,
            selected_tool_identity,
            await_mode,
            background_limit: Default::default(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[nuclei::test]
    async fn accepted_tool_reads_retain_the_callers_snapshot_through_terminal_commit() {
        use crate::call::lifecycle::admission_fixture::{
            published_admission_with_owner, PublishedAdmissionOptions,
        };
        let (fixture, _request) = published_admission_with_owner(PublishedAdmissionOptions {
            name: "inventory-accepted-snapshot".into(),
            real_identity: true,
            ..Default::default()
        })
        .await
        .unwrap();
        let node = fixture.node;
        let tool = fixture.tool;
        let doc_id = tool.doc_id.clone().unwrap();
        let session_id = tool.session_id.clone();
        let did = fixture.node_did;
        let requester = tool.requester_did.clone();
        let actor = tool.actor().clone();
        let tool = Arc::new(nuclei::sync::Mutex::new(tool));
        ConfigAccess::transact_local_readonly(
            &node,
            Some(actor.clone()),
            "test.tool.accepted_snapshot",
            |txn| {
                let node = node.clone();
                let tool = tool.clone();
                let (doc_id, session_id, did, requester) = (&doc_id, &session_id, &did, &requester);
                Box::pin(async move {
                    let before = ToolCallLifecycle::load_by_doc_id_in_txn(
                        txn,
                        node.clone(),
                        doc_id,
                        did,
                        session_id,
                        requester.as_deref(),
                    )
                    .await?
                    .expect("accepted physical tool");
                    assert_eq!(before.state, ToolCallState::Running);
                    nuclei::spawn(async move { tool.lock().await.complete("finished").await })
                        .await?;
                    let after = ToolCallLifecycle::load_by_doc_id_in_txn(
                        txn,
                        node,
                        doc_id,
                        did,
                        session_id,
                        requester.as_deref(),
                    )
                    .await?
                    .expect("same accepted physical tool");
                    assert_eq!(after.state, ToolCallState::Running);
                    assert_eq!(after.accepted_header_doc_id, before.accepted_header_doc_id);
                    assert_eq!(after.execution_generation, before.execution_generation);
                    assert_eq!(after.arguments, before.arguments);
                    Ok::<_, anyhow::Error>(())
                })
            },
        )
        .await
        .unwrap();
        let fresh = ToolCallLifecycle::load_by_doc_id_as(
            node.clone(),
            actor,
            &doc_id,
            &did,
            &session_id,
            requester.as_deref(),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(fresh.state, ToolCallState::Completed);
        node.shutdown().await.expect("shut down test node");
        nuclei::fs::remove_dir_all(fixture.path).await.unwrap();
    }

    #[nuclei::test]
    async fn load_preserves_requester_route_and_selected_tool_identity() {
        use crate::call::lifecycle::admission_fixture::{
            publish_accepted_on_claimed_request, published_admission_with_owner,
            AcceptedFixtureCall, PublishedAdmissionOptions,
        };
        // The request is client-admitted for its User and claimed by its
        // selected Agent; the requester route is the User, not the Agent.
        let (fixture, mut request) = published_admission_with_owner(PublishedAdmissionOptions {
            name: "tool-call-query-route".into(),
            real_identity: true,
            ..Default::default()
        })
        .await
        .expect("published admission");
        let node = fixture.node.clone();
        let requester = fixture.requester_identity.did().to_owned();
        let mut spawn = fixture.tool;
        spawn
            .complete("spawned")
            .await
            .expect("settle the first call");
        let arguments = serde_json::json!({
            "service_id": "metrics-prod",
            "tool_name": "query_metrics",
            "arguments": {},
        });
        let selected = gents_tools::mcp::meta::selected_tool_identity(
            "call_tool",
            &serde_json::to_string(&arguments).expect("arguments text"),
        )
        .expect("call_tool carries a selected tool identity");
        let mut lifecycle = publish_accepted_on_claimed_request(
            node.clone(),
            &mut request,
            &fixture.node_did,
            AcceptedFixtureCall {
                turn: 1,
                tool_name: "call_tool",
                tool_call_id: "tool-call-routed",
                arguments,
                await_mode: AwaitMode::Foreground,
                start_running: false,
            },
        )
        .await
        .expect("canonical publication accepted call_tool")
        .with_selected_tool_identity(Some(selected));
        lifecycle.start_running().await.expect("dispatch tool call");

        let actor = lifecycle.actor().clone();
        let session_id = lifecycle.session_id().to_owned();
        let loaded =
            ToolCallLifecycle::load_as(node.clone(), actor, &session_id, "tool-call-routed")
                .await
                .expect("load tool call")
                .expect("persisted tool call");

        assert_eq!(loaded.requester_did.as_deref(), Some(requester.as_str()));
        assert_ne!(loaded.requester_did.as_deref(), Some(loaded.actor.as_str()));
        let selected = loaded.selected_tool_identity.expect("selected identity");
        assert_eq!(selected.service_id, "metrics-prod");
        assert_eq!(selected.tool_name, "query_metrics");
        node.shutdown().await.expect("shut down test node");
        let _ = std::fs::remove_dir_all(&fixture.path);
    }

    #[nuclei::test]
    async fn transaction_reader_selects_invocation_replies_as_the_lean_model_says() {
        use crate::call::lifecycle::admission_fixture::published_spawn_parent;
        use gents_lean_vocab::families::invocation_reply_selection::ReplyObserved;
        use gents_protocol::output::{
            MessagePublication, MessageRole, PayloadPresentation, PresentationPart,
        };
        use gents_session::tool_call::query::result::{
            is_invocation_reply, scoped_canonical_headers, ReadSource,
        };

        let raw = r#"{"ok":false,"error":{"reason":"wait_timeout"}}"#;
        let bounded = "[bounded presentation]";
        let source = |text: &str| {
            if text == bounded {
                "presentation".to_owned()
            } else if text == raw {
                "raw".to_owned()
            } else {
                panic!("read returned neither the presentation nor the raw output: {text}")
            }
        };
        for (index, case) in
            gents_lean_vocab::families::invocation_reply_selection::cases::<String, String>()
                .into_iter()
                .enumerate()
        {
            let (node, path, mut tool) =
                published_spawn_parent(&format!("txn-reply-read-{index}")).await;
            if case.input.completed {
                tool.complete_raw_with_presentation(
                    raw,
                    bounded,
                    PayloadPresentation::Composed {
                        parts: vec![PresentationPart::Literal {
                            text: bounded.to_owned(),
                        }],
                    },
                )
                .await
                .unwrap();
            }
            let doc_id = tool.doc_id().unwrap().to_owned();
            let node_did = tool.node_did().to_owned();
            let session_id = tool.session_id().to_owned();
            let requester = tool.requester_did().map(str::to_owned);
            let request_doc_id = tool.request_doc_id().unwrap().to_owned();
            let input = &case.input;
            let read = tool
                .access()
                .unwrap()
                .transact_write("tool_result.reply_read", |txn| {
                    Box::pin(async {
                        let headers = scoped_canonical_headers(
                            ReadSource::Txn(txn),
                            &node_did,
                            &session_id,
                            requester.as_deref(),
                        )
                        .await?;
                        let next = headers
                            .iter()
                            .map(|row| row.message.sequence)
                            .max()
                            .unwrap_or_default();
                        let mut added = Vec::new();
                        if input.duplicate_reply {
                            let mut duplicate = headers
                                .iter()
                                .find(|row| is_invocation_reply(&row.message, &doc_id))
                                .expect("fixture completed invocation reply")
                                .message
                                .clone();
                            duplicate.message_key.push_str(":duplicate");
                            duplicate.sequence = next + 1;
                            added.push(duplicate);
                        }
                        if input.foreign_delivery {
                            let mut malformed = headers
                                .iter()
                                .find(|row| row.message.role == MessageRole::Assistant)
                                .expect("fixture accepted assistant header")
                                .message
                                .clone();
                            malformed.message_key.push_str(":malformed-delivery");
                            malformed.sequence = next + 2;
                            malformed.publication = MessagePublication::ToolDelivery {
                                tool_call_doc_id: doc_id.clone(),
                            };
                            added.push(malformed);
                        }
                        for message in &added {
                            txn.execute_with_variables(
                                gents_protocol::output::rows::CREATE_AGENT_MESSAGE_MUTATION,
                                &gents_store::test_support::filed_variables_in_txn(
                                    txn,
                                    "AgentMessage",
                                    gents_protocol::output::rows::transcript_message_create_variables(
                                        message,
                                    )?,
                                )
                                .await,
                            )
                            .await?;
                        }
                        Ok::<_, anyhow::Error>(
                            load_tool_call_read_in_txn(
                                txn,
                                &doc_id,
                                &node_did,
                                &session_id,
                                requester.as_deref(),
                            )
                            .await,
                        )
                    })
                })
                .await
                .unwrap();
            case.check(match read {
                Ok(read) => ReplyObserved {
                    read: if read.result.is_some() {
                        "reply"
                    } else {
                        "absent"
                    }
                    .to_owned(),
                    lifecycle_state: Some(read.lifecycle_state.as_str().to_owned()),
                    bound_to_call: read.request_doc_id == request_doc_id
                        && read.tool_name == gents_protocol::tool_names::PROCESS_TOOL_NAME
                        && !read.arguments.is_empty(),
                    result: read
                        .result
                        .as_ref()
                        .map(|message| source(&render_tool_result(message).unwrap())),
                    raw_result: read.raw_result.as_deref().map(source),
                },
                Err(error) => {
                    let text = format!("{error:#}");
                    ReplyObserved {
                        read: if text.contains("ambiguous invocation reply") {
                            "ambiguous"
                        } else if text.contains("carries no native tool-result invocation reply") {
                            "delivery_without_reply"
                        } else if text.contains("must not fabricate a native ToolResult") {
                            "spawned_fabricated"
                        } else {
                            panic!("unclassified invocation reply refusal: {text}")
                        }
                        .to_owned(),
                        lifecycle_state: None,
                        bound_to_call: false,
                        result: None,
                        raw_result: None,
                    }
                }
            });
            node.shutdown().await.expect("shut down test node");
            std::fs::remove_dir_all(path).unwrap();
        }
    }
}
