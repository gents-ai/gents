use anyhow::{anyhow, Context, Result};
use gents_protocol::message::{AssistantContent, Message, ToolResultContent, UserContent};
use gents_protocol::output::{
    MessageBlock, MessagePublication, MessageRole, OutputOutcome, OutputSource, PresentedPayload,
    StreamPayload, ToolResultPart, TranscriptMessage,
};
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn};
use serde::Deserialize;
use serde_json::Value;

use gents_protocol::tool_call::ToolCallState;

use crate::session::plugin_effect_rows::PluginCompositionAncestry;

#[derive(Clone, Copy)]
pub enum ReadSource<'a, 'txn> {
    Access(&'a ConfigAccess),
    Txn(&'a ConfigApplyTxn<'txn>),
}

impl ReadSource<'_, '_> {
    async fn collection_version(self, collection: &str) -> Result<Option<Value>> {
        match self {
            Self::Access(access) => Ok(access.collection_version(collection).await?),
            Self::Txn(txn) => Ok(txn.collection_version(collection).await?),
        }
    }

    async fn execute(self, query: &str) -> Result<Value> {
        match self {
            Self::Access(access) => Ok(access.execute(query).await?),
            Self::Txn(txn) => Ok(txn.execute(query).await?),
        }
    }

    async fn run(self, rendered: &gents_protocol::document_query::Rendered) -> Result<Value> {
        match self {
            Self::Access(access) => Ok(access.read(rendered).await?),
            Self::Txn(txn) => Ok(txn.run(rendered).await?),
        }
    }

    async fn canonical_payload(
        self,
        request: gents_protocol::output::rows::RequestOutputScope<'_>,
        requester_did: Option<&str>,
        payload: &PresentedPayload,
        tool_call_doc_id: &str,
    ) -> Result<gents_protocol::output::reconstruction::ReconstructedStream> {
        let expected_source = OutputSource::ToolCall {
            tool_call_doc_id: tool_call_doc_id.to_owned(),
        };
        anyhow::ensure!(
            payload.output.stream == 0,
            "plugin terminal output must select stream zero"
        );
        match self {
            Self::Access(access) => {
                crate::session::load_canonical_payload_with_access(
                    access,
                    request,
                    requester_did,
                    &payload.output,
                    &expected_source,
                )
                .await
            }
            Self::Txn(txn) => {
                crate::session::load_canonical_payload_in_txn(
                    txn,
                    request,
                    requester_did,
                    &payload.output,
                    &expected_source,
                )
                .await
            }
        }
    }

    async fn canonical_message(
        self,
        header_doc_id: &str,
        node_did: &str,
        requester_did: Option<&str>,
    ) -> Result<(TranscriptMessage, Message)> {
        match self {
            Self::Access(access) => {
                crate::session::load_canonical_message(
                    access,
                    header_doc_id,
                    node_did,
                    requester_did,
                )
                .await
            }
            Self::Txn(txn) => {
                crate::session::load_canonical_message_in_txn(
                    txn,
                    header_doc_id,
                    node_did,
                    requester_did,
                )
                .await
            }
        }
    }
}

#[derive(Debug)]
pub struct CanonicalToolCallRead {
    pub accepted_header_doc_id: String,
    pub execution_generation: String,
    pub request_doc_id: String,
    pub tool_name: String,
    pub lifecycle_state: ToolCallState,
    pub arguments: String,
    pub result: Option<Message>,
    pub raw_result: Option<String>,
}

#[derive(Debug)]
pub enum ToolFileChangeRead {
    Pending,
    Unsupported,
    Missing,
    Retained {
        document_id: String,
        changes: gents_protocol::file_changes::ToolFileChanges,
        /// File documents holding the retained versions; empty for rows that
        /// still carry their images inline.
        contents: Vec<crate::file_contents::ContentDocument>,
    },
}

/// Resolves the physical admission and exact request scope before fetching
/// retained file bytes. Ordinary tool-result reads do not load these images.
pub async fn load_tool_call_file_changes(
    access: &ConfigAccess,
    tool_call_doc_id: &str,
    request_doc_id: &str,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<Option<gents_protocol::file_changes::ToolFileChanges>> {
    Ok(
        match load_tool_file_change_observation(
            access,
            tool_call_doc_id,
            request_doc_id,
            node_did,
            session_id,
            requester_did,
        )
        .await?
        {
            ToolFileChangeRead::Retained { changes, .. } => Some(changes),
            ToolFileChangeRead::Pending
            | ToolFileChangeRead::Unsupported
            | ToolFileChangeRead::Missing => None,
        },
    )
}

/// Returns the identity of the same immutable record whose bytes and accepted
/// tool binding were verified. Delivery must not rediscover another record
/// after validation.
pub async fn load_tool_file_change_observation(
    access: &ConfigAccess,
    tool_call_doc_id: &str,
    request_doc_id: &str,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<ToolFileChangeRead> {
    load_tool_file_change_observation_source(
        ReadSource::Access(access),
        tool_call_doc_id,
        request_doc_id,
        node_did,
        session_id,
        requester_did,
    )
    .await
}

async fn load_tool_file_change_observation_source(
    source: ReadSource<'_, '_>,
    tool_call_doc_id: &str,
    request_doc_id: &str,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<ToolFileChangeRead> {
    let (call, _, _, _, _) = load_accepted_tool_call(
        source,
        tool_call_doc_id,
        node_did,
        session_id,
        requester_did,
    )
    .await?;
    anyhow::ensure!(
        call.request_doc_id.as_deref() == Some(request_doc_id),
        "file changes crossed the selected request scope"
    );
    let state = ToolCallState::from_persisted(&call.lifecycle_state)
        .context("file changes have an invalid tool lifecycle state")?;
    if !state.is_terminal() {
        return Ok(ToolFileChangeRead::Pending);
    }
    if source
        .collection_version(gents_protocol::schemas::TOOL_FILE_CHANGE_NAME)
        .await?
        .is_none()
    {
        return Ok(ToolFileChangeRead::Unsupported);
    }
    let rendered = {
        use gents_protocol::document_query::{
            fields::tool_file_change as fields, Filter, Query, Selection,
        };
        Query::select(
            Selection::doc_id()
                .field(fields::REQUEST_DOC_ID)
                .field(fields::NODE_DID)
                .field(fields::SESSION_ID)
                .field(fields::REQUESTER_DID)
                .field(fields::FILE_CHANGES),
        )
        .filter(Filter::eq(fields::TOOL_CALL_DOC_ID, tool_call_doc_id))
        .render()
    };
    let scope = gents_protocol::session::SessionScope {
        node_did: node_did.to_owned(),
        session_id: session_id.to_owned(),
        requester_did: requester_did.map(str::to_owned),
    };
    let reader = match source {
        ReadSource::Access(access) => crate::file_contents::ContentReader::Access(access),
        ReadSource::Txn(txn) => crate::file_contents::ContentReader::Transaction(txn),
    };
    let response = reader
        .retain_captured_rows(
            &scope,
            source.run(&rendered).await?,
            gents_protocol::schemas::TOOL_FILE_CHANGE_NAME,
        )
        .await?;
    let rows = response["data"]["ToolFileChange"]
        .as_array()
        .context("file change lookup omitted observations")?;
    if rows.is_empty() {
        return Ok(ToolFileChangeRead::Missing);
    }
    anyhow::ensure!(rows.len() == 1, "file changes have ambiguous observations");
    let row = &rows[0];
    anyhow::ensure!(
        row["request_doc_id"].as_str() == Some(request_doc_id)
            && row["node_did"].as_str() == Some(node_did)
            && row["session_id"].as_str() == Some(session_id)
            && row["requester_did"].as_str() == requester_did,
        "file changes crossed their physical tool scope"
    );
    let document_id = row["_docID"]
        .as_str()
        .filter(|id| !id.is_empty())
        .context("file image observation has no physical identity")?
        .to_owned();
    let (changes, contents) = crate::file_contents::decode_observation(
        reader,
        &scope,
        tool_call_doc_id,
        row["file_changes"].clone(),
    )
    .await?;
    Ok(ToolFileChangeRead::Retained {
        document_id,
        changes,
        contents,
    })
}

pub async fn load_tool_call_result(
    access: &ConfigAccess,
    tool_call_doc_id: &str,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<Message> {
    load_tool_call_read(
        access,
        tool_call_doc_id,
        node_did,
        session_id,
        requester_did,
    )
    .await?
    .result
    .ok_or_else(|| {
        anyhow!(
            "no invocation reply delivered for tool_call_doc_id={tool_call_doc_id}; the tool result has not been delivered"
        )
    })
}

pub async fn load_tool_call_read(
    access: &ConfigAccess,
    tool_call_doc_id: &str,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<CanonicalToolCallRead> {
    load_tool_call_read_source(
        ReadSource::Access(access),
        tool_call_doc_id,
        node_did,
        session_id,
        requester_did,
    )
    .await
}

/// Each variant keeps the store error on its `source()` chain, so a conflict
/// still reaches `TransactionFailure`.
#[derive(Debug, thiserror::Error)]
pub enum ReadFailure {
    #[error("the database could not answer the tool call read")]
    QueryFailed(#[source] anyhow::Error),
    #[error("the tool call's result or receipt could not be read")]
    Unreadable(#[source] anyhow::Error),
}

impl ReadFailure {
    fn of(error: anyhow::Error) -> Self {
        match StoreRead::of(&error) {
            StoreRead::QueryFailed => Self::QueryFailed(error),
            StoreRead::Denied | StoreRead::NotStore => Self::Unreadable(error),
        }
    }
}

/// A permission denial is permanent, so it is a row the reader cannot read,
/// never a retry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StoreRead {
    QueryFailed,
    Denied,
    NotStore,
}

impl StoreRead {
    fn of(error: &anyhow::Error) -> Self {
        use gents_store::config_client::TransactionFailure;
        if error.permission_denied() {
            Self::Denied
        } else if error.config_client_error().is_some() {
            Self::QueryFailed
        } else {
            Self::NotStore
        }
    }
}

pub(crate) async fn load_accepted_call(
    access: &ConfigAccess,
    tool_call_doc_id: &str,
    scope: ToolCallScope<'_>,
) -> std::result::Result<AcceptedToolCall, ToolCallLoadError> {
    load_accepted_tool_call_walk(
        ReadSource::Access(access),
        tool_call_doc_id,
        scope,
        &mut ToolCallAncestry::default(),
    )
    .await
}

impl AcceptedToolCall {
    pub(crate) fn plugin_effect_request(&self) -> Option<&str> {
        let call = &self.parts.0;
        call.plugin_parent_tool_call_doc_id
            .as_ref()
            .and(call.request_doc_id.as_deref())
    }
}

pub(crate) async fn read_accepted_call(
    access: &ConfigAccess,
    accepted: AcceptedToolCall,
    tool_call_doc_id: &str,
    scope: ToolCallScope<'_>,
) -> std::result::Result<CanonicalToolCallRead, ReadFailure> {
    finish_tool_call_read(
        ReadSource::Access(access),
        accepted.parts,
        tool_call_doc_id,
        scope.node_did,
        scope.session_id,
        scope.requester_did,
    )
    .await
    .map_err(ReadFailure::of)
}

/// A plugin effect's immutable acceptance receipt, queried by its source as
/// the in-flight read does, whatever the effect's terminal presentation.
pub(crate) async fn read_effect_acceptance_receipt(
    access: &ConfigAccess,
    request_doc_id: &str,
    tool_call_doc_id: &str,
    scope: ToolCallScope<'_>,
) -> std::result::Result<Option<String>, ReadFailure> {
    let receipt_source =
        crate::session::plugin_effect_rows::receipt_source(scope.session_id, tool_call_doc_id);
    let query = gents_protocol::output::rows::source_output_segments_query(
        gents_protocol::output::rows::RequestOutputScope {
            node_did: scope.node_did,
            session_id: scope.session_id,
            request_doc_id,
        },
        &receipt_source,
    )
    .map_err(|error| ReadFailure::Unreadable(error.into()))?;
    let response = access
        .execute(&query)
        .await
        .map_err(|error| ReadFailure::of(error.into()))?;
    let rows = response["data"]["AgentOutputSegment"]
        .as_array()
        .context("plugin receipt read omitted segments")
        .map_err(ReadFailure::Unreadable)?;
    crate::session::plugin_effect_rows::receipt_from_rows(
        rows,
        scope.node_did,
        scope.session_id,
        scope.requester_did,
        request_doc_id,
        tool_call_doc_id,
    )
    .map_err(ReadFailure::Unreadable)
}

pub async fn load_tool_call_arguments_in_txn(
    txn: &ConfigApplyTxn<'_>,
    tool_call_doc_id: &str,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<String> {
    let (_, _, _, arguments, _) = load_accepted_tool_call(
        ReadSource::Txn(txn),
        tool_call_doc_id,
        node_did,
        session_id,
        requester_did,
    )
    .await?;
    Ok(arguments)
}

pub async fn load_tool_call_read_in_txn(
    txn: &ConfigApplyTxn<'_>,
    tool_call_doc_id: &str,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<CanonicalToolCallRead> {
    load_tool_call_read_source(
        ReadSource::Txn(txn),
        tool_call_doc_id,
        node_did,
        session_id,
        requester_did,
    )
    .await
}

async fn load_tool_call_read_source(
    source: ReadSource<'_, '_>,
    tool_call_doc_id: &str,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<CanonicalToolCallRead> {
    let accepted = load_accepted_tool_call(
        source,
        tool_call_doc_id,
        node_did,
        session_id,
        requester_did,
    )
    .await?;
    finish_tool_call_read(
        source,
        accepted,
        tool_call_doc_id,
        node_did,
        session_id,
        requester_did,
    )
    .await
}

async fn background_output(
    source: ReadSource<'_, '_>,
    tool_call_doc_id: &str,
    request_doc_id: &str,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<Option<String>> {
    let response = source
        .execute(&gents_protocol::output::rows::source_output_segments_query(
            gents_protocol::output::rows::RequestOutputScope {
                node_did,
                session_id,
                request_doc_id,
            },
            &OutputSource::ToolCall {
                tool_call_doc_id: tool_call_doc_id.to_owned(),
            },
        )?)
        .await?;
    let values = response
        .pointer("/data/AgentOutputSegment")
        .and_then(Value::as_array)
        .context("canonical tool output query omitted segments")?;
    let rows = gents_protocol::output::rows::decode_scoped_request_output_segments(
        values,
        node_did,
        Some(session_id),
        requester_did,
    )?;
    Ok(
        match crate::session::tool_output_rows::canonical_tool_output_from_rows(
            rows,
            tool_call_doc_id,
            request_doc_id,
        )? {
            crate::session::tool_output_rows::CanonicalToolOutputObservation::Closed(text) => {
                Some(text)
            }
            crate::session::tool_output_rows::CanonicalToolOutputObservation::Open(_) => None,
        },
    )
}

async fn finish_tool_call_read(
    source: ReadSource<'_, '_>,
    accepted: AcceptedParts,
    tool_call_doc_id: &str,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<CanonicalToolCallRead> {
    let (call, headers, accepted_call_id, accepted_arguments, accepted_header) = accepted;
    let accepted_header_doc_id = accepted_header.doc_id;
    let MessagePublication::RequestExecution {
        execution_generation,
    } = accepted_header.message.publication
    else {
        anyhow::bail!("accepted tool header has no execution generation");
    };
    let lifecycle_state =
        ToolCallState::from_persisted(&call.lifecycle_state).ok_or_else(|| {
            anyhow!(
                "AgentToolCall tool_call_doc_id={tool_call_doc_id} has invalid lifecycle state {}",
                call.lifecycle_state
            )
        })?;
    let delivery_rows: Vec<&gents_protocol::output::rows::TranscriptMessageRow> = headers
        .iter()
        .filter(|row| {
            matches!(
                &row.message.publication,
                MessagePublication::ToolDelivery { tool_call_doc_id: named }
                    if named == tool_call_doc_id
            )
        })
        .collect();
    if call.plugin_parent_tool_call_doc_id.is_some() {
        let request_doc_id = call
            .request_doc_id
            .clone()
            .context("plugin effect lacks request identity")?;
        let (result, raw_result) = if let Some(payload) = &call.terminal_output {
            anyhow::ensure!(
                lifecycle_state.is_terminal(),
                "nonterminal plugin effect carries terminal output"
            );
            let output = source
                .canonical_payload(
                    gents_protocol::output::rows::RequestOutputScope {
                        node_did,
                        session_id,
                        request_doc_id: &request_doc_id,
                    },
                    requester_did,
                    payload,
                    tool_call_doc_id,
                )
                .await?;
            anyhow::ensure!(
                matches!(output.declaration.payload, StreamPayload::ToolOutput),
                "plugin terminal output selects a non-tool-output stream"
            );
            let presented = crate::session::tool_presentation::render_presentation(
                &output.text,
                &payload.presentation,
            )?;
            validate_plugin_effect_deliveries(
                &delivery_rows,
                tool_call_doc_id,
                call.await_mode.as_deref(),
                lifecycle_state,
                Some((payload, output.text.as_str())),
            )?;
            validate_plugin_effect_notification_request_binding(
                source,
                &delivery_rows,
                &request_doc_id,
                node_did,
                session_id,
                requester_did,
            )
            .await?;
            (
                Some(Message::User {
                    content: vec![UserContent::tool_result(
                        call.tool_call_id.clone(),
                        vec![ToolResultContent::text(presented)],
                    )],
                }),
                Some(output.text),
            )
        } else {
            validate_plugin_effect_deliveries(
                &delivery_rows,
                tool_call_doc_id,
                call.await_mode.as_deref(),
                lifecycle_state,
                None,
            )?;
            if call.await_mode.as_deref() == Some("background") && !lifecycle_state.is_terminal() {
                let receipt_source = crate::session::plugin_effect_rows::receipt_source(
                    session_id,
                    tool_call_doc_id,
                );
                let query = gents_protocol::output::rows::source_output_segments_query(
                    gents_protocol::output::rows::RequestOutputScope {
                        node_did,
                        session_id,
                        request_doc_id: &request_doc_id,
                    },
                    &receipt_source,
                )?;
                let response = source.execute(&query).await?;
                let rows = response["data"]["AgentOutputSegment"]
                    .as_array()
                    .context("plugin receipt read omitted segments")?;
                let receipt = crate::session::plugin_effect_rows::receipt_from_rows(
                    rows,
                    node_did,
                    session_id,
                    requester_did,
                    &request_doc_id,
                    tool_call_doc_id,
                )?;
                let result = receipt.as_ref().map(|text| Message::User {
                    content: vec![UserContent::tool_result(
                        call.tool_call_id.clone(),
                        vec![ToolResultContent::text(text.clone())],
                    )],
                });
                (result, receipt)
            } else {
                anyhow::ensure!(
                    !lifecycle_state.is_terminal()
                        || (lifecycle_state == ToolCallState::Cancelled
                            && call.started_at.is_none()),
                    "terminal plugin effect is missing its canonical presentation"
                );
                (None, None)
            }
        };
        return Ok(CanonicalToolCallRead {
            accepted_header_doc_id,
            execution_generation,
            request_doc_id,
            tool_name: call.tool_name,
            lifecycle_state,
            arguments: accepted_arguments,
            result,
            raw_result,
        });
    }
    let background = call.await_mode.as_deref() == Some("background");
    let native_call_id = call.tool_call_id;
    let expected_request_doc_id = call.request_doc_id.ok_or_else(|| {
        anyhow!(
            "AgentToolCall tool_call_doc_id={tool_call_doc_id} carries no request \
             document; a tool delivery cannot be bound to it"
        )
    })?;

    let replies: Vec<&gents_protocol::output::rows::TranscriptMessageRow> = delivery_rows
        .iter()
        .copied()
        .filter(|row| is_invocation_reply(&row.message, tool_call_doc_id))
        .collect();
    anyhow::ensure!(
        replies.len() <= 1,
        "ambiguous invocation reply header for tool_call_doc_id={tool_call_doc_id}: \
         {} eligible replies in session_id={session_id}",
        replies.len()
    );
    let spawned = call.spawned_by_tool_call_doc_id.is_some();
    if spawned {
        anyhow::ensure!(
            replies.is_empty() && delivery_rows.len() <= 1,
            "spawned process must not fabricate a native ToolResult delivery or duplicate its notification"
        );
    }
    let Some(row) = replies.into_iter().next() else {
        anyhow::ensure!(
            spawned || delivery_rows.is_empty(),
            "a ToolDelivery publication exists for tool_call_doc_id={tool_call_doc_id} but carries no native tool-result invocation reply"
        );
        let raw_result = if spawned
            && background
            && lifecycle_state.is_terminal()
            && matches!(source, ReadSource::Txn(_))
        {
            background_output(
                source,
                tool_call_doc_id,
                &expected_request_doc_id,
                node_did,
                session_id,
                requester_did,
            )
            .await?
        } else {
            None
        };
        return Ok(CanonicalToolCallRead {
            accepted_header_doc_id,
            execution_generation,
            request_doc_id: expected_request_doc_id,
            tool_name: call.tool_name,
            lifecycle_state,
            arguments: accepted_arguments,
            result: None,
            raw_result,
        });
    };
    let header = &row.message;
    anyhow::ensure!(
        crate::request::lifecycle::is_exact_invocation_reply(
            header,
            &expected_request_doc_id,
            session_id,
            tool_call_doc_id,
            &native_call_id,
            &accepted_call_id,
        ),
        "tool invocation reply conflicts with its accepted native binding"
    );

    anyhow::ensure!(
        header.node_did == node_did
            && header.session_id == session_id
            && header.requester_did.as_deref() == requester_did,
        "invocation reply for tool_call_doc_id={tool_call_doc_id} crossed the \
         requested agent/session/requester scope"
    );
    anyhow::ensure!(
        header.request_doc_id.as_deref() == Some(expected_request_doc_id.as_str()),
        "invocation reply for tool_call_doc_id={tool_call_doc_id} is bound to \
         request {:?} but the call expects request {expected_request_doc_id}",
        header.request_doc_id
    );

    let MessageBlock::ToolResult {
        id: block_id,
        call_id: block_call_id,
        parts,
        ..
    } = header.blocks.first().ok_or_else(|| {
        anyhow!(
            "invocation reply for tool_call_doc_id={tool_call_doc_id} carries no \
                 blocks"
        )
    })?
    else {
        anyhow::bail!(
            "invocation reply for tool_call_doc_id={tool_call_doc_id} carries no \
             native ToolResult block"
        );
    };
    anyhow::ensure!(
        block_id == &native_call_id,
        "invocation reply for tool_call_doc_id={tool_call_doc_id} names native id \
         {block_id} but the call is {native_call_id}"
    );

    let (_header, message) = source
        .canonical_message(&row.doc_id, node_did, requester_did)
        .await?;
    verify_exact_call_identity(
        &message,
        &native_call_id,
        block_call_id.as_deref(),
        tool_call_doc_id,
    )?;
    let raw_result = if background && matches!(source, ReadSource::Txn(_)) {
        // A background call's ToolResult reply is its acceptance receipt, an
        // authored payload; its output lives on the call's tool_call segment.
        background_output(
            source,
            tool_call_doc_id,
            &expected_request_doc_id,
            node_did,
            session_id,
            requester_did,
        )
        .await?
    } else if let (ReadSource::Txn(txn), [ToolResultPart::Text { text }]) =
        (source, parts.as_slice())
    {
        let stream = crate::session::load_canonical_payload_in_txn(
            txn,
            gents_protocol::output::rows::RequestOutputScope {
                node_did,
                session_id,
                request_doc_id: &expected_request_doc_id,
            },
            requester_did,
            &text.output,
            &OutputSource::ToolCall {
                tool_call_doc_id: tool_call_doc_id.to_owned(),
            },
        )
        .await?;
        anyhow::ensure!(
            matches!(stream.declaration.payload, StreamPayload::ToolOutput),
            "invocation reply for tool_call_doc_id={tool_call_doc_id} references another output source"
        );
        Some(stream.text)
    } else {
        None
    };
    Ok(CanonicalToolCallRead {
        accepted_header_doc_id,
        execution_generation,
        request_doc_id: expected_request_doc_id,
        tool_name: call.tool_name,
        lifecycle_state,
        arguments: accepted_arguments,
        result: Some(message),
        raw_result,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanonicalToolCallPresentation {
    pub arguments: String,
    pub result: Option<String>,
    pub live_output: Option<String>,
}

pub async fn load_tool_call_presentation(
    access: &ConfigAccess,
    tool_call_doc_id: &str,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<CanonicalToolCallPresentation> {
    let read = load_tool_call_read(
        access,
        tool_call_doc_id,
        node_did,
        session_id,
        requester_did,
    )
    .await?;
    let mut result = read.result.as_ref().map(render_tool_result).transpose()?;
    let mut live_output = None;
    let call = load_tool_call_identity(
        ReadSource::Access(access),
        tool_call_doc_id,
        node_did,
        session_id,
        requester_did,
    )
    .await?;
    if call.spawned_by_tool_call_doc_id.is_some() || call.plugin_parent_tool_call_doc_id.is_some() {
        anyhow::ensure!(
            call.plugin_parent_tool_call_doc_id.is_some() || result.is_none(),
            "spawned process must not fabricate a native ToolResult delivery"
        );
        let request_doc_id = call
            .request_doc_id
            .as_deref()
            .context("spawned process is missing request document identity")?;
        let output = crate::session::tool_output_rows::observe_canonical_tool_output_with_access(
            access,
            tool_call_doc_id,
            request_doc_id,
            session_id,
            node_did,
            requester_did,
        )
        .await?;
        match output {
            crate::session::tool_output_rows::CanonicalToolOutputObservation::Closed(output) => {
                if call.plugin_parent_tool_call_doc_id.is_none() {
                    result = Some(output);
                }
            }
            crate::session::tool_output_rows::CanonicalToolOutputObservation::Open(output)
                if !output.is_empty() =>
            {
                live_output = Some(output);
            }
            crate::session::tool_output_rows::CanonicalToolOutputObservation::Open(_) => {}
        }
    }
    Ok(CanonicalToolCallPresentation {
        arguments: read.arguments,
        result,
        live_output,
    })
}

pub async fn load_tool_call_arguments(
    access: &ConfigAccess,
    tool_call_doc_id: &str,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<String> {
    let read = load_tool_call_read(
        access,
        tool_call_doc_id,
        node_did,
        session_id,
        requester_did,
    )
    .await?;
    Ok(read.arguments)
}

type AcceptedParts = (
    ToolCallIdentityRow,
    Vec<gents_protocol::output::rows::TranscriptMessageRow>,
    Option<String>,
    String,
    gents_protocol::output::rows::TranscriptMessageRow,
);

pub(crate) struct AcceptedToolCall {
    parts: AcceptedParts,
    composition: PluginCompositionAncestry,
}

#[derive(Clone, Copy)]
pub(crate) struct ToolCallScope<'a> {
    pub node_did: &'a str,
    pub session_id: &'a str,
    pub requester_did: Option<&'a str>,
}

#[derive(Default)]
struct ToolCallAncestry(rapidhash::RapidHashSet<String>);

#[derive(Debug, thiserror::Error)]
pub enum ToolCallLoadError {
    #[error("no AgentToolCall document {0} in the caller scope")]
    Missing(String),
    #[error("the database could not answer a tool call query")]
    QueryFailed(#[source] anyhow::Error),
    #[error("the tool call row could not be read")]
    Unreadable(#[source] anyhow::Error),
    #[error("the tool call's identity, ancestry or admission is invalid")]
    Invalid(#[source] anyhow::Error),
    #[error(transparent)]
    Parent(Box<ParentLoadError>),
}

#[derive(Debug, thiserror::Error)]
#[error("loading parent tool call {doc_id}")]
pub struct ParentLoadError {
    pub doc_id: String,
    #[source]
    pub error: ToolCallLoadError,
}

impl ToolCallLoadError {
    fn of_step(error: anyhow::Error) -> Self {
        match StoreRead::of(&error) {
            StoreRead::QueryFailed => Self::QueryFailed(error),
            StoreRead::Denied => Self::Unreadable(error),
            StoreRead::NotStore => Self::Invalid(error),
        }
    }

    /// A failed read of the tool call row itself: a store refusal is a row
    /// the reader cannot read; any other failure is a query the database
    /// could not answer.
    pub fn of_row_read(error: anyhow::Error) -> Self {
        match StoreRead::of(&error) {
            StoreRead::Denied => Self::Unreadable(error),
            StoreRead::QueryFailed | StoreRead::NotStore => Self::QueryFailed(error),
        }
    }

    pub fn query_failed(&self) -> bool {
        match self {
            Self::QueryFailed(_) => true,
            Self::Parent(parent) => parent.error.query_failed(),
            Self::Missing(_) | Self::Unreadable(_) | Self::Invalid(_) => false,
        }
    }
}

async fn load_accepted_tool_call(
    source: ReadSource<'_, '_>,
    tool_call_doc_id: &str,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> std::result::Result<AcceptedParts, ToolCallLoadError> {
    let scope = ToolCallScope {
        node_did,
        session_id,
        requester_did,
    };
    load_accepted_tool_call_walk(
        source,
        tool_call_doc_id,
        scope,
        &mut ToolCallAncestry::default(),
    )
    .await
    .map(|accepted| accepted.parts)
}

async fn load_accepted_tool_call_walk(
    source: ReadSource<'_, '_>,
    tool_call_doc_id: &str,
    scope: ToolCallScope<'_>,
    ancestry: &mut ToolCallAncestry,
) -> std::result::Result<AcceptedToolCall, ToolCallLoadError> {
    let ToolCallScope {
        node_did,
        session_id,
        requester_did,
    } = scope;
    if !ancestry.0.insert(tool_call_doc_id.to_owned()) {
        return Err(ToolCallLoadError::Invalid(anyhow!(
            "cyclic tool invocation ancestry"
        )));
    }
    let call = load_tool_call_identity(
        source,
        tool_call_doc_id,
        node_did,
        session_id,
        requester_did,
    )
    .await?;
    let effect = crate::session::plugin_effect_rows::PluginEffectBinding::decode(
        call.plugin_parent_tool_call_doc_id.as_deref(),
        call.plugin_effect_ordinal,
        call.spawned_by_tool_call_doc_id.is_some(),
        &call.tool_call_id,
    )
    .map_err(ToolCallLoadError::of_step)?;
    let parent_doc = effect
        .as_ref()
        .map(|effect| effect.parent_tool_call_doc_id.clone())
        .or_else(|| call.spawned_by_tool_call_doc_id.clone());
    if let Some(parent_doc) = parent_doc {
        let parent = Box::pin(load_accepted_tool_call_walk(
            source,
            &parent_doc,
            scope,
            ancestry,
        ))
        .await
        .map_err(|error| {
            ToolCallLoadError::Parent(Box::new(ParentLoadError {
                doc_id: parent_doc.clone(),
                error,
            }))
        })?;
        let (args, composition) = accept_derived(source, &call, effect.is_some(), &parent, scope)
            .await
            .map_err(ToolCallLoadError::of_step)?;
        let (_, headers, _, _, accepted) = parent.parts;
        return Ok(AcceptedToolCall {
            parts: (call, headers, None, args, accepted),
            composition,
        });
    }
    accept_root(source, call, tool_call_doc_id, scope)
        .await
        .map(|parts| AcceptedToolCall {
            parts,
            composition: PluginCompositionAncestry::root(),
        })
        .map_err(ToolCallLoadError::of_step)
}

/// A derived call's admission: its parent's request and sequence, and the
/// effect's exact accepted arguments or the spawn owner's admitted target.
async fn accept_derived(
    source: ReadSource<'_, '_>,
    call: &ToolCallIdentityRow,
    is_effect: bool,
    parent: &AcceptedToolCall,
    scope: ToolCallScope<'_>,
) -> Result<(String, PluginCompositionAncestry)> {
    let ToolCallScope {
        node_did,
        session_id,
        requester_did,
    } = scope;
    let (parent_call, _, _, parent_args, accepted) = &parent.parts;
    anyhow::ensure!(
        call.request_doc_id == parent_call.request_doc_id
            && call.message_sequence == parent_call.message_sequence,
        "derived tool changed its parent request or sequence"
    );
    if is_effect {
        let composition = if parent_call
            .started_at
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty())
            && parent_call.lifecycle_state != "pending"
            && call.tool_call_key.as_deref() == Some(call.tool_call_id.as_str())
            && accepted.message.outcome == OutputOutcome::Complete
        {
            parent.composition.into_plugin_effect()
        } else {
            None
        }
        .ok_or_else(|| anyhow!("plugin effect lacks exact accepted provenance"))?;
        let MessagePublication::RequestExecution {
            execution_generation,
        } = &accepted.message.publication
        else {
            unreachable!()
        };
        let request = call
            .request_doc_id
            .as_deref()
            .context("plugin effect lacks request")?;
        let response = source
            .execute(&gents_protocol::output::rows::source_output_segments_query(
                gents_protocol::output::rows::RequestOutputScope {
                    node_did,
                    session_id,
                    request_doc_id: request,
                },
                &OutputSource::ToolEffectArguments {
                    tool_call_doc_id: call.doc_id.clone(),
                },
            )?)
            .await?;
        let rows = response["data"]["AgentOutputSegment"]
            .as_array()
            .context("plugin arguments omitted segments")?;
        let args = crate::session::plugin_effect_rows::arguments_from_rows(
            rows,
            node_did,
            session_id,
            requester_did,
            request,
            crate::session::plugin_effect_rows::PluginEffectCall {
                tool_call_doc_id: &call.doc_id,
                tool_call_id: &call.tool_call_id,
                tool_name: &call.tool_name,
                execution_generation,
            },
        )?
        .1;
        Ok((args, composition))
    } else {
        let expected_id =
            crate::session::tool_output_rows::spawned_tool_call_id(&parent_call.doc_id);
        let expected_key =
            crate::session::tool_output_rows::spawned_tool_call_key(&parent_call.doc_id);
        anyhow::ensure!(
            parent_call.tool_name == gents_protocol::tool_names::PROCESS_TOOL_NAME
                && parent_call.spawned_by_tool_call_doc_id.is_none()
                && call.await_mode.as_deref() == Some("background")
                && call.tool_call_id == expected_id
                && call.tool_call_key.as_deref() == Some(expected_key.as_str())
                && accepted.message.outcome == OutputOutcome::Complete,
            "spawned tool lacks its process spawn owner"
        );
        let input = crate::session::tool_output_rows::parse_process_spawn_args(parent_args)?;
        anyhow::ensure!(
            input.tool_name == call.tool_name,
            "spawned tool differs from admitted target"
        );
        Ok((
            serde_json::to_string(&input.args)?,
            parent.composition.into_spawned_background(),
        ))
    }
}

/// A coordinator-admitted call's admission: the unique assistant header of its
/// request and sequence that binds it, and its accepted native arguments.
async fn accept_root(
    source: ReadSource<'_, '_>,
    call: ToolCallIdentityRow,
    tool_call_doc_id: &str,
    scope: ToolCallScope<'_>,
) -> Result<AcceptedParts> {
    let ToolCallScope {
        node_did,
        session_id,
        requester_did,
    } = scope;
    let admission = &call;
    let expected_request_doc_id = call.request_doc_id.as_deref().ok_or_else(|| {
        anyhow!("AgentToolCall tool_call_doc_id={tool_call_doc_id} carries no request document")
    })?;
    let headers = scoped_canonical_headers(source, node_did, session_id, requester_did).await?;
    let accepted = headers
        .iter()
        .filter(|row| {
            row.message.sequence == admission.message_sequence
                && row.message.request_doc_id.as_deref() == Some(expected_request_doc_id)
                && row.message.role == MessageRole::Assistant
                && matches!(
                    row.message.publication,
                    MessagePublication::RequestExecution { .. }
                )
        })
        .collect::<Vec<_>>();
    anyhow::ensure!(
        accepted.len() == 1,
        "tool call lacks a unique coordinator admission header"
    );
    let (_, accepted_message) = source
        .canonical_message(&accepted[0].doc_id, node_did, requester_did)
        .await?;
    let bindings = accepted[0]
        .message
        .blocks
        .iter()
        .filter_map(|block| match block {
            MessageBlock::ToolCall {
                tool_call_doc_id: id,
                id: native_id,
                call_id,
                name,
                ..
            } if id == &admission.doc_id
                && native_id == &admission.tool_call_id
                && name == &admission.tool_name =>
            {
                Some(call_id.clone())
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    anyhow::ensure!(
        bindings.len() == 1,
        "admission header does not uniquely bind the physical tool"
    );
    let call_id = bindings.into_iter().next().expect("one binding checked");
    let Message::Assistant { content, .. } = accepted_message else {
        anyhow::bail!("accepted tool publication is not an assistant message");
    };
    let arguments = content
        .iter()
        .filter_map(|item| match item {
            AssistantContent::ToolCall(tool)
                if tool.id == admission.tool_call_id
                    && tool.function.name == admission.tool_name =>
            {
                Some(&tool.function.arguments)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    anyhow::ensure!(
        arguments.len() == 1,
        "accepted native message does not uniquely bind tool arguments"
    );
    let arguments = serde_json::to_string(arguments[0])
        .context("serializing accepted native tool arguments")?;
    let accepted_header = accepted[0].clone();
    Ok((call, headers, call_id, arguments, accepted_header))
}

pub fn is_invocation_reply(header: &TranscriptMessage, tool_call_doc_id: &str) -> bool {
    let named = match &header.publication {
        MessagePublication::ToolDelivery { tool_call_doc_id } => tool_call_doc_id.as_str(),
        _ => return false,
    };
    header.role == MessageRole::User
        && named == tool_call_doc_id
        && matches!(
            header.blocks.as_slice(),
            [MessageBlock::ToolResult {
                tool_call_doc_id: block_doc_id,
                ..
            }] if block_doc_id == tool_call_doc_id
        )
}

fn is_background_completion_notification(
    header: &TranscriptMessage,
    tool_call_doc_id: &str,
    terminal_output: &PresentedPayload,
    terminal_text: &str,
) -> Result<()> {
    let Some(notice) = header.completion_notice() else {
        anyhow::bail!("plugin effect must not publish a transcript invocation reply");
    };
    let [MessageBlock::Text { text }] = header.blocks.as_slice() else {
        anyhow::bail!("plugin effect must not publish a transcript invocation reply");
    };
    anyhow::ensure!(
        notice.tool_call_doc_id == tool_call_doc_id
            && header.outcome == OutputOutcome::Complete
            && header.request_doc_id.is_some()
            && text.output == terminal_output.output,
        "plugin effect must not publish a transcript invocation reply"
    );
    crate::session::tool_presentation::render_presentation(terminal_text, &text.presentation)?;
    Ok(())
}

pub(crate) fn validate_plugin_effect_deliveries(
    delivery_rows: &[&gents_protocol::output::rows::TranscriptMessageRow],
    tool_call_doc_id: &str,
    await_mode: Option<&str>,
    lifecycle_state: ToolCallState,
    terminal_output: Option<(&PresentedPayload, &str)>,
) -> Result<()> {
    if delivery_rows.is_empty() {
        return Ok(());
    }
    anyhow::ensure!(
        await_mode == Some("background"),
        "plugin effect must not publish a transcript invocation reply"
    );
    anyhow::ensure!(
        lifecycle_state.is_terminal(),
        "nonterminal plugin effect must not publish a background completion notification"
    );
    let (terminal_output, terminal_text) = terminal_output.ok_or_else(|| {
        anyhow!("plugin effect without terminal output must not publish a completion notification")
    })?;
    anyhow::ensure!(
        delivery_rows.len() <= 1,
        "background plugin effect must not duplicate its completion notification"
    );
    is_background_completion_notification(
        &delivery_rows[0].message,
        tool_call_doc_id,
        terminal_output,
        terminal_text,
    )
}

pub(crate) async fn validate_plugin_effect_notification_request_binding(
    source: ReadSource<'_, '_>,
    delivery_rows: &[&gents_protocol::output::rows::TranscriptMessageRow],
    parent_request_doc_id: &str,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<()> {
    let Some(notice) = delivery_rows.first() else {
        return Ok(());
    };
    let notice_request_doc_id = notice
        .message
        .request_doc_id
        .as_deref()
        .context("background plugin effect completion notification lacks request binding")?;
    if notice_request_doc_id == parent_request_doc_id {
        return Ok(());
    }
    let rendered = {
        use gents_protocol::document_query::{
            fields::agent_request as fields, session_scope, Filter, Query, Selection,
        };
        Query::select(Selection::doc_id().field(fields::INPUT))
            .filter(Filter::eq(fields::DOC_ID, notice_request_doc_id))
            .filter(session_scope(node_did, session_id, requester_did))
            .limit(2)
            .render()
    };
    let response = source.run(&rendered).await?;
    let rows = response["data"]["AgentRequest"]
        .as_array()
        .context("background plugin effect wake request lookup omitted rows")?;
    anyhow::ensure!(
        rows.len() == 1,
        "background plugin effect completion notification names an unknown request"
    );
    let input: Option<gents_protocol::request_input::RequestInput> =
        serde_json::from_value(rows[0]["input"].clone())?;
    let expected_key =
        gents_protocol::request_input::QueueSource::BackgroundCompletion.queue_key(session_id);
    anyhow::ensure!(
        input
            .as_ref()
            .and_then(|input| input.queue.as_ref())
            .is_some_and(|queue| {
                queue.source == gents_protocol::request_input::QueueSource::BackgroundCompletion
                    && queue.policy == gents_protocol::request_input::QueuePolicy::Coalesce
                    && queue
                        .key
                        .as_deref()
                        .is_some_and(|candidate| candidate.trim() == expected_key)
            }),
        "background plugin effect completion notification request is not a background completion wake"
    );
    Ok(())
}

pub async fn scoped_canonical_headers(
    source: ReadSource<'_, '_>,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<Vec<gents_protocol::output::rows::TranscriptMessageRow>> {
    let rendered = {
        use gents_protocol::document_query::{
            fields::agent_message as fields, session_scope, Direction, Query, Selection,
        };
        Query::select(Selection::owned(
            gents_protocol::output::rows::AGENT_MESSAGE_FIELDS,
        ))
        .filter(session_scope(node_did, session_id, requester_did))
        .order_by(fields::SEQUENCE, Direction::Asc)
        .render()
    };

    let resp = source.run(&rendered).await?;
    if resp
        .get("errors")
        .is_some_and(|errors| !errors.is_null() && !errors.as_array().is_some_and(Vec::is_empty))
    {
        anyhow::bail!("loading scoped canonical headers for session_id={session_id}: {resp}");
    }
    let rows: Vec<serde_json::Value> = resp
        .get("data")
        .and_then(|data| data.get("AgentMessage"))
        .and_then(serde_json::Value::as_array)
        .cloned()
        .context("canonical header query omitted AgentMessage rows")?;
    rows.iter()
        .map(gents_protocol::output::rows::decode_transcript_message_row)
        .collect::<Result<Vec<_>, _>>()
        .map_err(Into::into)
}

#[derive(Debug, Deserialize)]
struct ToolCallIdentityRow {
    #[serde(rename = "_docID")]
    doc_id: String,
    node_did: String,
    requester_did: Option<String>,
    session_id: String,
    tool_call_id: String,
    #[serde(default)]
    tool_call_key: Option<String>,
    tool_name: String,
    message_sequence: u32,
    request_doc_id: Option<String>,
    spawned_by_tool_call_doc_id: Option<String>,
    #[serde(default)]
    plugin_parent_tool_call_doc_id: Option<String>,
    #[serde(default)]
    plugin_effect_ordinal: Option<u32>,
    #[serde(default)]
    await_mode: Option<String>,
    #[serde(default)]
    terminal_output: Option<PresentedPayload>,
    #[serde(default)]
    started_at: Option<String>,
    lifecycle_state: String,
}

async fn load_tool_call_identity(
    source: ReadSource<'_, '_>,
    tool_call_doc_id: &str,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> std::result::Result<ToolCallIdentityRow, ToolCallLoadError> {
    let rendered = {
        use gents_protocol::document_query::{
            fields::agent_tool_call as fields, session_scope, Filter, Query, Selection,
        };
        Query::select(Selection::owned(
            "_docID node_did requester_did session_id tool_call_id tool_call_key tool_name message_sequence request_doc_id spawned_by_tool_call_doc_id plugin_parent_tool_call_doc_id plugin_effect_ordinal await_mode terminal_output started_at lifecycle_state",
        ))
        .filter(
            session_scope(node_did, session_id, requester_did)
                .and(Filter::eq(fields::DOC_ID, tool_call_doc_id)),
        )
        .limit(2)
        .render()
    };

    let resp = source
        .run(&rendered)
        .await
        .map_err(ToolCallLoadError::of_row_read)?;
    if resp
        .get("errors")
        .is_some_and(|errors| !errors.is_null() && !errors.as_array().is_some_and(Vec::is_empty))
    {
        return Err(ToolCallLoadError::QueryFailed(anyhow!(
            "loading AgentToolCall tool_call_doc_id={tool_call_doc_id}: {resp}"
        )));
    }
    identity_row(resp, tool_call_doc_id, node_did, session_id, requester_did)
}

fn identity_row(
    resp: Value,
    tool_call_doc_id: &str,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> std::result::Result<ToolCallIdentityRow, ToolCallLoadError> {
    let rows: Vec<ToolCallIdentityRow> = serde_json::from_value(
        resp.get("data")
            .and_then(|data| data.get("AgentToolCall"))
            .cloned()
            .unwrap_or_default(),
    )
    .map_err(|error| {
        ToolCallLoadError::Unreadable(anyhow!(
            "AgentToolCall query omitted readable rows: {error}"
        ))
    })?;
    if rows.len() > 1 {
        return Err(ToolCallLoadError::Invalid(anyhow!(
            "ambiguous AgentToolCall document tool_call_doc_id={tool_call_doc_id}"
        )));
    }
    let row = rows
        .into_iter()
        .next()
        .ok_or_else(|| ToolCallLoadError::Missing(tool_call_doc_id.to_owned()))?;
    verify_identity_row(row, tool_call_doc_id, node_did, session_id, requester_did)
        .map_err(ToolCallLoadError::Invalid)
}

fn verify_identity_row(
    row: ToolCallIdentityRow,
    tool_call_doc_id: &str,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<ToolCallIdentityRow> {
    anyhow::ensure!(
        row.doc_id == tool_call_doc_id
            && row.node_did == node_did
            && row.requester_did.as_deref() == requester_did
            && row.session_id == session_id,
        "AgentToolCall {tool_call_doc_id} belongs to session {}",
        row.session_id
    );
    anyhow::ensure!(
        !row.tool_call_id.trim().is_empty(),
        "AgentToolCall {tool_call_doc_id} is missing its native tool_call_id"
    );
    Ok(row)
}

pub fn render_tool_result(message: &Message) -> Result<String> {
    let Message::User { content } = message else {
        anyhow::bail!("tool result delivery is not a user message");
    };
    let mut texts = Vec::new();
    for item in content {
        let UserContent::ToolResult(tool_result) = item else {
            anyhow::bail!("tool result delivery contains non-tool-result content");
        };
        for part in &tool_result.content {
            let ToolResultContent::Text(text) = part else {
                anyhow::bail!("cannot narrow a media tool result to text");
            };
            texts.push(text.text.as_str());
        }
    }
    Ok(texts.join("\n"))
}

fn verify_exact_call_identity(
    result: &Message,
    native_call_id: &str,
    expected_call_id: Option<&str>,
    doc_id: &str,
) -> Result<()> {
    let Message::User { content } = result else {
        anyhow::bail!("tool result delivery for {doc_id} is not a user message");
    };
    let [UserContent::ToolResult(tool_result)] = content.as_slice() else {
        anyhow::bail!("tool result delivery for {doc_id} is not a single tool result");
    };
    anyhow::ensure!(
        tool_result.id == native_call_id,
        "tool result for tool_call_doc_id={doc_id} names native id {} but the call is {native_call_id}",
        tool_result.id
    );
    anyhow::ensure!(
        tool_result.call_id.as_deref() == expected_call_id,
        "tool result for tool_call_doc_id={doc_id} carries call_id {:?} but the delivery header bound {expected_call_id:?}",
        tool_result.call_id
    );
    Ok(())
}

#[cfg(test)]
mod missing_parent_test {
    use gents_store::identity::NodeIdentity;

    #[nuclei::test]
    async fn missing_parent_document_fails_closed() {
        let signed_home = gents_documents::test_support::SignedHome::start(
            "missing-effect-parent",
            crate::test_support::no_lifecycle_plugins(),
        )
        .await;
        let _agent = gents_inference::test_support::default_agent(&signed_home).await;
        let (db, user, access) = signed_home.into_parts();
        let missing = "bae-00000000-0000-5000-8000-000000000000";
        let error = super::load_accepted_tool_call(
            super::ReadSource::Access(&access),
            missing,
            db.node_identity.did(),
            "missing-parent-session",
            Some(user.did()),
        )
        .await
        .expect_err("a missing effect parent must not be accepted");
        assert!(
            matches!(&error, super::ToolCallLoadError::Missing(doc) if doc == missing),
            "{error:#}"
        );
        db.node.shutdown().await.unwrap();
    }
}

#[cfg(test)]
mod failure_class_test {
    use super::{ParentLoadError, ReadFailure, ToolCallLoadError};

    fn store_failure() -> anyhow::Error {
        anyhow::Error::new(gents_store::config_client::ConfigClientError::BearerRequired)
            .context("reading the session's canonical headers")
    }

    /// A failure the store owns is a query the database could not answer, at
    /// any depth of the ancestry walk; any other failure is a row that was
    /// read and is corrupt or invalid. Neither is told apart by its text.
    #[test]
    fn a_store_failure_is_a_failed_query_and_anything_else_a_bad_row() {
        assert!(matches!(
            ToolCallLoadError::of_step(store_failure()),
            ToolCallLoadError::QueryFailed(_)
        ));
        assert!(matches!(
            ToolCallLoadError::of_step(anyhow::anyhow!("tool call lacks a unique header")),
            ToolCallLoadError::Invalid(_)
        ));
        assert!(matches!(
            ReadFailure::of(store_failure()),
            ReadFailure::QueryFailed(_)
        ));
        assert!(matches!(
            ReadFailure::of(anyhow::anyhow!("plugin receipt has invalid ownership")),
            ReadFailure::Unreadable(_)
        ));
        // The converted error keeps the store error on its `source()` chain,
        // with no `.context` to carry it.
        let bare =
            || anyhow::Error::new(gents_store::config_client::ConfigClientError::BearerRequired);
        for converted in [
            anyhow::Error::new(ToolCallLoadError::of_step(bare())),
            anyhow::Error::new(ToolCallLoadError::of_row_read(bare())),
            anyhow::Error::new(ReadFailure::of(bare())),
        ] {
            use gents_store::config_client::TransactionFailure;
            assert!(converted.config_client_error().is_some(), "{converted:#}");
        }
        let nested = |error| {
            ToolCallLoadError::Parent(Box::new(ParentLoadError {
                doc_id: "grandparent".into(),
                error: ToolCallLoadError::Parent(Box::new(ParentLoadError {
                    doc_id: "parent".into(),
                    error,
                })),
            }))
        };
        assert!(nested(ToolCallLoadError::of_step(store_failure())).query_failed());
        assert!(!nested(ToolCallLoadError::Missing("parent".into())).query_failed());
    }

    /// A permission denial is permanent, so it is a row the reader cannot
    /// read, never a failed query to retry, at every read.
    #[test]
    fn a_permission_denial_is_unreadable_not_a_retry() {
        let denied = || {
            anyhow::Error::new(gents_store::config_client::ConfigClientError::Query(
                Box::new(query::error::QueryError::PermissionDenied(
                    "not the reader's".into(),
                )),
            ))
        };
        assert!(matches!(
            ToolCallLoadError::of_row_read(denied()),
            ToolCallLoadError::Unreadable(_)
        ));
        assert!(matches!(
            ToolCallLoadError::of_step(denied()),
            ToolCallLoadError::Unreadable(_)
        ));
        assert!(matches!(
            ReadFailure::of(denied()),
            ReadFailure::Unreadable(_)
        ));
        assert!(!ToolCallLoadError::of_row_read(denied()).query_failed());
    }
}

#[cfg(test)]
mod plugin_effect_delivery_tests {
    use super::validate_plugin_effect_deliveries;
    use gents_protocol::background_completion::background_completion_notification_message_key;
    use gents_protocol::output::rows::TranscriptMessageRow;
    use gents_protocol::output::{
        MessageBlock, MessagePublication, MessageRole, OutputOutcome, PayloadPresentation,
        PayloadRef, PresentedPayload, ToolResultPart, TranscriptMessage,
    };
    use gents_protocol::rendering::{tool_completion_presentation, NOTIFICATION_SUMMARY_BYTES};
    use gents_protocol::tool_call::ToolCallState;

    fn sample_payload(close_doc_id: &str) -> PresentedPayload {
        PresentedPayload {
            output: PayloadRef {
                close_doc_id: close_doc_id.into(),
                stream: 0,
            },
            presentation: PayloadPresentation::Full,
        }
    }

    fn framed_notification_payload(close_doc_id: &str) -> PresentedPayload {
        let (_, parts) = tool_completion_presentation(
            "plugin-effect:parent:1",
            "workflow",
            "completed",
            "full calibration workflow output",
            None,
            NOTIFICATION_SUMMARY_BYTES,
        );
        PresentedPayload {
            output: PayloadRef {
                close_doc_id: close_doc_id.into(),
                stream: 0,
            },
            presentation: PayloadPresentation::Composed { parts },
        }
    }

    fn delivery_row(
        tool_call_doc_id: &str,
        message_key: String,
        blocks: Vec<MessageBlock>,
    ) -> TranscriptMessageRow {
        TranscriptMessageRow {
            doc_id: "msg-1".into(),
            message: TranscriptMessage {
                native_request_id: None,
                message_key,
                session_id: "session".into(),
                node_did: "did:key:agent".into(),
                requester_did: None,
                request_doc_id: Some("wake-req-1".into()),
                publication: MessagePublication::ToolDelivery {
                    tool_call_doc_id: tool_call_doc_id.into(),
                },
                outcome: OutputOutcome::Complete,
                sequence: 3,
                role: MessageRole::User,
                native_id: None,
                blocks,
                created_at: "2026-01-01T00:00:00Z".into(),
            },
        }
    }

    #[test]
    fn background_plugin_effect_allows_single_terminal_text_notification_only() {
        let doc = "effect-doc-1";
        let terminal_text = "full calibration workflow output";
        let terminal_output = sample_payload("seg-1");
        let canonical_key = background_completion_notification_message_key(doc, "tool");
        let notification = delivery_row(
            doc,
            canonical_key.clone(),
            vec![MessageBlock::Text {
                text: framed_notification_payload("seg-1"),
            }],
        );
        let mut partial_outcome = notification.clone();
        partial_outcome.message.outcome = OutputOutcome::Partial;
        let mut missing_request = notification.clone();
        missing_request.message.request_doc_id = None;
        let wrong_segment = delivery_row(
            doc,
            canonical_key.clone(),
            vec![MessageBlock::Text {
                text: framed_notification_payload("seg-other"),
            }],
        );
        let other_doc_notice = delivery_row(
            "effect-doc-other",
            background_completion_notification_message_key("effect-doc-other", "tool"),
            vec![MessageBlock::Text {
                text: framed_notification_payload("seg-1"),
            }],
        );
        let unframed_text = delivery_row(
            doc,
            canonical_key.clone(),
            vec![MessageBlock::Text {
                text: sample_payload("seg-1"),
            }],
        );
        let wrong_key_text = delivery_row(
            doc,
            format!("session:unrelated:{doc}"),
            vec![MessageBlock::Text {
                text: framed_notification_payload("seg-1"),
            }],
        );
        let invocation_reply = delivery_row(
            doc,
            canonical_key,
            vec![MessageBlock::ToolResult {
                tool_call_doc_id: doc.into(),
                id: "plugin-effect:parent:1".into(),
                call_id: None,
                parts: vec![ToolResultPart::Text {
                    text: sample_payload("seg-1"),
                }],
            }],
        );

        validate_plugin_effect_deliveries(
            &[],
            doc,
            Some("foreground"),
            ToolCallState::Completed,
            Some((&terminal_output, terminal_text)),
        )
        .unwrap();
        validate_plugin_effect_deliveries(
            &[],
            doc,
            Some("background"),
            ToolCallState::Running,
            None,
        )
        .unwrap();

        validate_plugin_effect_deliveries(
            &[&notification],
            doc,
            Some("background"),
            ToolCallState::Completed,
            Some((&terminal_output, terminal_text)),
        )
        .unwrap();

        for bad in [
            &partial_outcome,
            &missing_request,
            &wrong_segment,
            &other_doc_notice,
            &unframed_text,
            &wrong_key_text,
            &invocation_reply,
        ] {
            let err = validate_plugin_effect_deliveries(
                &[bad],
                doc,
                Some("background"),
                ToolCallState::Completed,
                Some((&terminal_output, terminal_text)),
            )
            .unwrap_err();
            assert!(
                err.to_string()
                    .contains("plugin effect must not publish a transcript invocation reply"),
                "{err:#}"
            );
        }

        let err = validate_plugin_effect_deliveries(
            &[&notification],
            doc,
            Some("background"),
            ToolCallState::Completed,
            Some((&terminal_output, "short")),
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("tool presentation range is not a UTF-8 source boundary"),
            "{err:#}"
        );

        let multibyte_source = "café";
        let (_, mut multibyte_parts) = tool_completion_presentation(
            "plugin-effect:parent:1",
            "workflow",
            "completed",
            multibyte_source,
            None,
            NOTIFICATION_SUMMARY_BYTES,
        );
        for part in &mut multibyte_parts {
            if let gents_protocol::output::PresentationPart::OutputRange { end_byte, .. } = part {
                *end_byte = 4;
            }
        }
        let mid_utf8 = delivery_row(
            doc,
            background_completion_notification_message_key(doc, "tool"),
            vec![MessageBlock::Text {
                text: PresentedPayload {
                    output: PayloadRef {
                        close_doc_id: "seg-1".into(),
                        stream: 0,
                    },
                    presentation: PayloadPresentation::Composed {
                        parts: multibyte_parts,
                    },
                },
            }],
        );
        let err = validate_plugin_effect_deliveries(
            &[&mid_utf8],
            doc,
            Some("background"),
            ToolCallState::Completed,
            Some((&terminal_output, multibyte_source)),
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("tool presentation range is not a UTF-8 source boundary"),
            "{err:#}"
        );

        let err = validate_plugin_effect_deliveries(
            &[&notification],
            doc,
            Some("background"),
            ToolCallState::Cancelled,
            None,
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("without terminal output must not publish"),
            "{err:#}"
        );

        let err = validate_plugin_effect_deliveries(
            &[&notification],
            doc,
            Some("foreground"),
            ToolCallState::Completed,
            Some((&terminal_output, terminal_text)),
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("plugin effect must not publish a transcript invocation reply"),
            "{err:#}"
        );

        let err = validate_plugin_effect_deliveries(
            &[&notification],
            doc,
            Some("background"),
            ToolCallState::Running,
            None,
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("nonterminal plugin effect must not publish"),
            "{err:#}"
        );

        let err = validate_plugin_effect_deliveries(
            &[&notification, &notification],
            doc,
            Some("background"),
            ToolCallState::Completed,
            Some((&terminal_output, terminal_text)),
        )
        .unwrap_err();
        assert!(err.to_string().contains("must not duplicate"), "{err:#}");
    }
}
