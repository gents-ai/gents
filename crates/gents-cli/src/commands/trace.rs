use rapidhash::{HashMapExt, RapidHashMap, RapidHashSet};
use std::collections::BTreeSet;
use std::fs;

use anyhow::{Context, Result};
use gents_observe::observe::adapter_projection::{
    adapter_projection_eval_jsonl_record_schema, adapter_projection_eval_jsonl_records,
    adapter_projection_json_schema, adapter_projection_jsonl_record_schema,
    adapter_projection_jsonl_records, adapter_projection_native_json,
    adapter_projection_native_json_schema, build_adapter_projection,
    validate_adapter_projection_contract, ProjectionContext, ProjectionRedactionMode,
};
use gents_observe::observe::run_timeline::{
    build::build_run_timeline,
    rows::{RunTimelineRows, TimelineToolCallRow},
};
use gents_observe::observe::run_timeline_fetch::{
    load_run_timeline, load_settled_run_timeline_rows_in_session,
    load_settled_run_timeline_rows_of_document, load_timeline_request_by_id,
    RUN_TIMELINE_SETTLE_BOUND,
};
use gents_observe::observe::trace_export::{
    analyze_request_failure, analyze_tool_call_with_persisted_outcome, extract_raw_tool_call_json,
    latency_ms, raw_message_json, resolve_selected_tool, trace_tool_selection_query,
    AmyToolCallTraceRecord, TraceToolSelection,
};
use gents_protocol::adapter_projection_kind::AdapterProjectionKind;
use gents_protocol::document_query::{fields::agent_tool_call, Query, Rendered};
use gents_protocol::session::{filed_under_named_session, FILED_UNDER_SELECTION};
use gents_protocol::tool_call::ToolCallState;
use gents_store::graphql::{escape_graphql_string, graphql_string_list_literal};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::cli::args::{
    TraceCaptureArgs, TraceCommand, TraceExportArgs, TraceProjectArgs, TraceProjectSchemaArgs,
    TraceProjectionArg, TraceProjectionFormatArg, TraceProjectionRedactionArg, TraceTimelineArgs,
};
use crate::config_writes::ConfigAccess;
use crate::{print_json, write_json_output_file};

mod projection_acp;

pub(crate) async fn dispatch(command: TraceCommand) -> Result<()> {
    match command {
        TraceCommand::Export(args) => trace_export(args).await,
        TraceCommand::Timeline(args) => trace_timeline(args).await,
        TraceCommand::Project(args) => trace_project(args).await,
        TraceCommand::ProjectSchema(args) => trace_project_schema(args),
        TraceCommand::Capture(args) => trace_capture(args).await,
    }
}

async fn trace_capture(args: TraceCaptureArgs) -> Result<()> {
    let (access, _home_dir) = crate::resolve_config_access_for(
        args.home.as_deref(),
        args.graphql.as_deref(),
        Some("gents utils debug trace capture"),
    )
    .await?;

    let mut clauses = Vec::new();
    if let Some(capture_key) = args.capture_key.as_deref() {
        clauses.push(format!(
            r#"capture_key: {{ _eq: "{}" }}"#,
            escape_graphql_string(capture_key)
        ));
    }
    if let Some(request_id) = args.request_id.as_deref() {
        clauses.push(format!(
            r#"request_id: {{ _eq: "{}" }}"#,
            escape_graphql_string(request_id)
        ));
    }
    if clauses.is_empty() {
        anyhow::bail!("pass --capture-key or --request-id");
    }
    if let Some(scope) = args.scope.as_deref() {
        clauses.push(format!(
            r#"capture_scope: {{ _eq: "{}" }}"#,
            escape_graphql_string(scope)
        ));
    }
    if let Some(turn) = args.turn {
        clauses.push(format!("turn_index: {{ _eq: {turn} }}"));
    }
    if let Some(attempt) = args.attempt {
        clauses.push(format!("attempt: {{ _eq: {attempt} }}"));
    }

    let body_fields = if args.include_body {
        "\n                request_json"
    } else {
        ""
    };
    let query = format!(
        r#"{{
            RenderedRequest(
                filter: {{ {filter} }},
                order: {{ created_at: ASC }}
            ) {{
                _docID
                capture_key
                request_doc_id
                request_id
                {FILED_UNDER_SELECTION}
                capture_scope
                turn_index
                attempt
                capture_version
                model_name
                source
                provenance_json
                created_at{body_fields}
            }}
        }}"#,
        filter = clauses.join(", "),
    );
    let raw_rows: Vec<Value> =
        super::background::load_filed_rows(&access, "RenderedRequest", &query).await?;

    let mut entries = raw_rows
        .into_iter()
        .map(|raw| {
            let row: gents_observe::observe::run_timeline::rows::TimelineRenderedRequestRow =
                serde_json::from_value(raw.clone()).context("decoding RenderedRequest row")?;
            Ok((row, raw))
        })
        .collect::<Result<Vec<_>>>()?;
    if args.include_body {
        for (row, raw) in &mut entries {
            let version = row
                .capture_version
                .and_then(|value| u32::try_from(value).ok())
                .context("capture has no supported numeric capture_version")?;
            let stored = raw
                .get("request_json")
                .and_then(Value::as_str)
                .context("capture has no stored request_json")?
                .to_owned();
            let (request, payload) =
                gents_inference::rendered_request::decode_capture_pair(&access, version, &stored)
                    .await?;
            raw["request_json"] = json!(gents_inference::rendered_request::canonical_json_string(
                &request
            )?);
            raw["provenance_payload_json"] = json!(
                gents_inference::rendered_request::canonical_json_string(&payload)?
            );
        }
    }
    if entries.is_empty() {
        anyhow::bail!("no capture rows matched");
    }
    entries.sort_by(|(left, _), (right, _)| {
        let left_key = capture_order_padded(left);
        let right_key = capture_order_padded(right);
        left_key
            .cmp(&right_key)
            .then_with(|| left.capture_key.cmp(&right.capture_key))
    });
    if args.list {
        let captures = entries
            .iter()
            .map(|(row, raw)| capture_metadata_value(row, raw, args.include_body))
            .collect::<Vec<_>>();
        let value = json!({ "captures": captures });
        crate::close_offline_access(access).await;
        return write_or_print(args.output_file.as_deref(), &value);
    }

    if entries.len() > 1 {
        let keys = entries
            .iter()
            .map(|(row, _)| {
                format!(
                    "  {} ({} turn {} attempt {})",
                    row.capture_key,
                    row.capture_scope.as_deref().unwrap_or("?"),
                    row.turn_index.map_or("?".to_string(), |t| t.to_string()),
                    row.attempt.map_or("?".to_string(), |a| a.to_string()),
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        anyhow::bail!(
            "{count} capture rows matched; narrow with --scope/--turn/--attempt or pass --list:\n{keys}",
            count = entries.len(),
        );
    }

    let (row, raw) = &entries[0];
    let mut value = capture_metadata_value(row, raw, args.include_body);
    let commit = match row.doc_id.as_deref() {
        Some(doc_id) => {
            gents_inference::rendered_request::commits::request_json_commit(&access, doc_id)
                .await?
                .map(|commit| {
                    json!({
                        "cid": commit.cid,
                        "height": commit.height,
                    })
                })
        }
        None => None,
    };
    value["request_json_commit"] = commit.unwrap_or_else(|| json!("unavailable"));
    crate::close_offline_access(access).await;
    write_or_print(args.output_file.as_deref(), &value)
}

fn capture_metadata_value(
    row: &gents_observe::observe::run_timeline::rows::TimelineRenderedRequestRow,
    raw: &Value,
    include_body: bool,
) -> Value {
    let event = gents_observe::observe::run_timeline::rendered::rendered_request_event(row);
    let mut value = serde_json::to_value(&event).unwrap_or_else(|_| json!({}));
    value["doc_id"] = json!(row.doc_id);
    if include_body {
        value["request_json"] = raw.get("request_json").cloned().unwrap_or(Value::Null);
        value["provenance_json"] = json!(row.provenance_json);
        value["provenance_payload_json"] = raw
            .get("provenance_payload_json")
            .cloned()
            .unwrap_or(Value::Null);
    }
    value
}

fn capture_order_padded(
    row: &gents_observe::observe::run_timeline::rows::TimelineRenderedRequestRow,
) -> String {
    use gents_protocol::rendered_request::{CaptureOrderKey, CaptureScope};

    let scope = row
        .capture_scope
        .as_deref()
        .and_then(|scope| scope.parse::<CaptureScope>().ok());
    match (scope, row.turn_index, row.attempt) {
        (Some(scope), Some(turn_index), Some(attempt)) => CaptureOrderKey {
            scope,
            turn_index,
            attempt,
        }
        .padded(),
        _ => format!("~{}", row.capture_key),
    }
}

fn write_or_print(output_file: Option<&std::path::Path>, value: &Value) -> Result<()> {
    if let Some(path) = output_file {
        write_json_output_file(path, value)?;
    } else {
        print_json(value)?;
    }
    Ok(())
}

async fn trace_timeline(args: TraceTimelineArgs) -> Result<()> {
    let (access, _home_dir) = crate::resolve_config_access_for(
        args.home.as_deref(),
        args.graphql.as_deref(),
        Some("gents utils debug trace timeline"),
    )
    .await?;
    let timeline = load_run_timeline(&access, &args.request_id).await?;
    crate::close_offline_access(access).await;
    let value = serde_json::to_value(&timeline)?;
    if let Some(path) = args.output_file.as_deref() {
        write_json_output_file(path, &value)?;
    } else {
        print_json(&value)?;
    }
    Ok(())
}

async fn trace_project(args: TraceProjectArgs) -> Result<()> {
    let (access, _home_dir) = crate::resolve_config_access_for(
        args.home.as_deref(),
        args.graphql.as_deref(),
        Some("gents utils debug trace project"),
    )
    .await?;
    let actor_did = args.actor_did;
    let projection_kind = adapter_projection_kind(args.projection);
    let scope = projection_acp::ProjectionDocumentScope {
        node_did: optional_scope_arg("scope-node-did", args.scope_node_did)?,
        agent_did: optional_scope_arg("scope-agent-did", args.scope_agent_did)?,
        session_id: optional_scope_arg("scope-session-id", args.scope_session_id)?,
    };
    let rows = load_settled_run_timeline_rows_in_session(
        &access,
        &args.request_id,
        scope.session_id.as_deref(),
        RUN_TIMELINE_SETTLE_BOUND,
    )
    .await?;
    let acp_scope = projection_acp::projection_acp_read_scope(
        &access,
        args.acp_policy_id.as_deref(),
        actor_did.as_deref(),
        projection_kind,
        &rows.request,
    )
    .await?;
    let rows = match acp_scope.as_ref() {
        Some(acp_scope) => {
            projection_acp::apply_projection_acp_read_filter(rows, acp_scope).await?
        }
        None => rows,
    };
    crate::close_offline_access(access).await;
    let timeline =
        projection_acp::apply_projection_document_scope(build_run_timeline(rows), &scope)?;
    let context = ProjectionContext {
        actor_did,
        redaction_mode: projection_redaction_mode(args.redaction),
    };
    let projection = build_adapter_projection(projection_kind, &timeline, &context);
    validate_adapter_projection_contract(&projection)?;
    match args.format {
        TraceProjectionFormatArg::Json => {
            let value = serde_json::to_value(&projection)?;
            if let Some(path) = args.output_file.as_deref() {
                write_json_output_file(path, &value)?;
            } else {
                print_json(&value)?;
            }
        }
        TraceProjectionFormatArg::NativeJson => {
            let value = adapter_projection_native_json(&projection);
            if let Some(path) = args.output_file.as_deref() {
                write_json_output_file(path, &value)?;
            } else {
                print_json(&value)?;
            }
        }
        TraceProjectionFormatArg::Jsonl => {
            let records = adapter_projection_jsonl_records(&projection);
            write_jsonl(args.output_file.as_deref(), &records)?;
        }
        TraceProjectionFormatArg::EvalJsonl => {
            let records = adapter_projection_eval_jsonl_records(&projection);
            write_jsonl(args.output_file.as_deref(), &records)?;
        }
    }
    Ok(())
}

fn trace_project_schema(args: TraceProjectSchemaArgs) -> Result<()> {
    let kind = adapter_projection_kind(args.projection);
    let schema = match args.format {
        TraceProjectionFormatArg::Json => adapter_projection_json_schema(kind),
        TraceProjectionFormatArg::NativeJson => adapter_projection_native_json_schema(kind),
        TraceProjectionFormatArg::Jsonl => adapter_projection_jsonl_record_schema(kind),
        TraceProjectionFormatArg::EvalJsonl => adapter_projection_eval_jsonl_record_schema(kind),
    };
    if let Some(path) = args.output_file.as_deref() {
        write_json_output_file(path, &schema)?;
    } else {
        print_json(&schema)?;
    }
    Ok(())
}

fn optional_scope_arg(field: &str, value: Option<String>) -> Result<Option<String>> {
    value
        .map(|value| crate::require_non_empty(field, &value).map(ToOwned::to_owned))
        .transpose()
}

fn adapter_projection_kind(arg: TraceProjectionArg) -> AdapterProjectionKind {
    match arg {
        TraceProjectionArg::Atif => AdapterProjectionKind::AtifTrajectory,
        TraceProjectionArg::OpenaiCodex => AdapterProjectionKind::OpenAiCodexRunTrace,
        TraceProjectionArg::Langgraph => AdapterProjectionKind::LangGraphStateHistory,
        TraceProjectionArg::MultiAgent => AdapterProjectionKind::MultiAgentTask,
    }
}

pub(crate) fn projection_redaction_mode(
    arg: TraceProjectionRedactionArg,
) -> ProjectionRedactionMode {
    match arg {
        TraceProjectionRedactionArg::Full => ProjectionRedactionMode::Full,
        TraceProjectionRedactionArg::TrainingSafe => ProjectionRedactionMode::TrainingSafe,
        TraceProjectionRedactionArg::Public => ProjectionRedactionMode::Public,
    }
}

#[derive(Deserialize)]
struct FiledToolSelection {
    #[serde(flatten)]
    selection: TraceToolSelection,
    node_did: String,
    session_id: String,
}

/// The session a request document is filed under.
#[derive(Deserialize)]
struct TraceRequestSession {
    #[serde(rename = "_docID")]
    doc_id: String,
    node_did: String,
    session_id: String,
}

/// Keeps the calls whose request is filed under the call's own session.
async fn retain_calls_of_their_request(
    access: &ConfigAccess,
    calls: &mut Vec<FiledToolSelection>,
) -> Result<()> {
    let requests = calls
        .iter()
        .map(|call| call.selection.request_doc_id.as_str())
        .collect::<BTreeSet<_>>();
    if requests.is_empty() {
        return Ok(());
    }
    let query = format!(
        "{{AgentRequest(docIDs: {}) {{_docID {FILED_UNDER_SELECTION}}}}}",
        graphql_string_list_literal(requests)
    );
    let sessions =
        super::background::load_filed_rows::<TraceRequestSession>(access, "AgentRequest", &query)
            .await?
            .into_iter()
            .map(|request| (request.doc_id, (request.node_did, request.session_id)))
            .collect::<RapidHashMap<_, _>>();
    calls.retain(|call| {
        sessions
            .get(&call.selection.request_doc_id)
            .is_some_and(|(node, session)| *node == call.node_did && *session == call.session_id)
    });
    Ok(())
}
async fn trace_export(args: TraceExportArgs) -> Result<()> {
    let (access, _home_dir) = crate::resolve_config_access_for(
        args.home.as_deref(),
        args.graphql.as_deref(),
        Some("gents utils debug trace export"),
    )
    .await?;
    let result = export_records(&access, &args).await;
    crate::close_offline_access(access).await;
    let records = result?;
    write_jsonl(args.output_file.as_deref(), &records)
}

async fn export_records(
    access: &ConfigAccess,
    args: &TraceExportArgs,
) -> Result<Vec<AmyToolCallTraceRecord>> {
    let mut timelines = RapidHashMap::new();
    // Resolve only the request header before selecting `AgentToolCall` rows, so
    // each canonical timeline is loaded strictly after selection
    // (`tla/TraceExportReadOrder.tla`).
    let mut session_id = args.session_id.clone();
    let requested = if let Some(request_id) = args.request_id.as_deref() {
        let request =
            load_timeline_request_by_id(access, request_id, args.session_id.as_deref()).await?;
        if let Some(session_id) = args.session_id.as_deref() {
            anyhow::ensure!(
                request.session_id.as_deref() == Some(session_id),
                "--session-id does not match the selected request"
            );
        }
        session_id = request.session_id;
        let physical = request
            .doc_id
            .context("selected request has no physical document ID")?;
        Some(physical)
    } else {
        None
    };
    let query = trace_tool_selection_query(requested.as_deref(), session_id.as_deref());
    let calls = select_filed_calls(access, query, args.limit).await?;
    let mut records = Vec::with_capacity(calls.len());
    for call in calls {
        if !timelines.contains_key(&call.selection.request_doc_id) {
            timelines.insert(
                call.selection.request_doc_id.clone(),
                load_settled_run_timeline_rows_of_document(
                    access,
                    &call.selection.request_doc_id,
                    RUN_TIMELINE_SETTLE_BOUND,
                )
                .await?,
            );
        }
        let rows = &timelines[&call.selection.request_doc_id];
        let tool = resolve_selected_tool(&call.selection, rows)?;
        records.push(build_record(tool, Some(rows), args)?);
    }
    Ok(records)
}

fn build_record(
    tool_call: &TimelineToolCallRow,
    rows: Option<&RunTimelineRows>,
    args: &TraceExportArgs,
) -> Result<AmyToolCallTraceRecord> {
    let request = rows.map(|rows| &rows.request);
    if let Some(request) = request {
        anyhow::ensure!(
            tool_call.request_id.as_deref() == Some(request.request_id.as_str())
                && tool_call.request_doc_id.is_some()
                && tool_call.request_doc_id == request.doc_id
                && request.session_id.as_deref() == Some(tool_call.session_id.as_str()),
            "tool call {} does not belong to the selected physical request",
            tool_call.tool_call_id
        );
    }
    let mut failure_parts = Vec::new();
    if let Some(request) = request {
        push_nonempty(
            &mut failure_parts,
            request.lifecycle_state.map(|state| state.as_str()),
        );
        push_nonempty(&mut failure_parts, request.failure_reason.as_deref());
    }
    let request_failure = (!failure_parts.is_empty()).then(|| failure_parts.join("\n"));
    let request_failure_class = analyze_request_failure(request_failure.as_deref());
    let lifecycle_state_text = tool_call
        .lifecycle_state
        .as_deref()
        .context("tool call is missing lifecycle_state")?;
    let lifecycle_state = ToolCallState::from_persisted(lifecycle_state_text)
        .with_context(|| format!("invalid tool call lifecycle_state {lifecycle_state_text:?}"))?;
    let analysis = analyze_tool_call_with_persisted_outcome(
        &tool_call.tool_name,
        &tool_call.args,
        tool_call.result.as_deref().unwrap_or_default(),
        lifecycle_state,
        tool_call.tool_failure_class.as_deref(),
    );
    let message = rows.and_then(|rows| {
        tool_call.message_sequence.and_then(|sequence| {
            rows.messages.iter().find(|message| {
                message.sequence == sequence
                    && message.session_id == tool_call.session_id
                    && message.request_doc_id == rows.request.doc_id
            })
        })
    });
    let raw_assistant_message = match message {
        Some(message) => Some(raw_message_json(&message.message)?),
        None => None,
    };
    let raw_tool_call_json = message.and_then(|message| {
        extract_raw_tool_call_json(
            &message.message,
            &tool_call.tool_call_id,
            &tool_call.tool_name,
        )
    });
    let model_name = rows
        .map(|rows| build_run_timeline(rows.clone()))
        .as_ref()
        .and_then(gents_observe::observe::adapter_projection::root_observed_model);
    let backend_id = rows.and_then(|rows| {
        let mut observed = rows.inference_calls.iter().filter(|call| {
            call.request_doc_id == rows.request.doc_id && call.request_id == rows.request.request_id
        });
        let first = observed.next()?.backend_id.as_ref()?;
        observed
            .all(|call| call.backend_id.as_ref() == Some(first))
            .then(|| first.clone())
    });
    let canonical_terminal_status = request
        .and_then(|request| request.lifecycle_state)
        .map(|state| state.as_str().to_string());
    let canonical_terminal_error = request
        .and_then(|request| request.failure_reason.clone())
        .filter(|reason| !reason.trim().is_empty());
    Ok(AmyToolCallTraceRecord {
        run_id: args.stamp_run_id.clone(),
        case_id: args.case_id.clone(),
        prompt: request.and_then(|request| request.content.clone()),
        node_did: request.and_then(|request| request.node_did.clone()),
        agent_did: request.and_then(|request| request.agent_did.clone()),
        session_id: tool_call.session_id.clone(),
        request_id: request.map(|request| request.request_id.clone()),
        request_status: request
            .and_then(|request| request.lifecycle_state)
            .map(|state| state.as_str().to_string()),
        request_failure_reason: request.and_then(|request| request.failure_reason.clone()),
        response_status: canonical_terminal_status,
        response_error_message: canonical_terminal_error,
        request_failure_class,
        backend_id,
        model_name,
        inference_profile_id: None,
        raw_assistant_message,
        raw_tool_call_json,
        tool_call_id: tool_call.tool_call_id.clone(),
        native_or_meta_tool: tool_call.tool_name.clone(),
        selected_service_id: analysis.selected_service_id,
        selected_tool_name: analysis.selected_tool_name,
        raw_arguments: tool_call.args.clone(),
        argument_parse_result: analysis.argument_parse_result,
        schema_validation_result: analysis.schema_validation_result,
        validation_errors: analysis.validation_errors,
        repair_attempt: None,
        final_arguments_sent: analysis.final_arguments_sent,
        tool_result: tool_call.result.clone().unwrap_or_default(),
        native_tool_output: analysis.native_tool_output,
        tool_result_ok: analysis.tool_result_ok,
        tool_call_completed: lifecycle_state == ToolCallState::Completed,
        tool_status: lifecycle_state_text.to_string(),
        task_outcome: None,
        tool_failure_class: analysis.tool_failure_class,
        tool_error: analysis.tool_error,
        failure_class: analysis.tool_failure_class,
        started_at: tool_call.started_at.clone(),
        completed_at: tool_call.completed_at.clone(),
        latency_ms: latency_ms(
            tool_call.started_at.as_deref(),
            tool_call.completed_at.as_deref(),
        ),
        retry_count: request.and_then(|request| request.retry_count),
    })
}

async fn select_filed_calls(
    access: &ConfigAccess,
    query: Query<agent_tool_call::Doc>,
    limit: usize,
) -> Result<Vec<FiledToolSelection>> {
    const PAGE_SIZE: usize = 500;
    let page_size = limit.min(PAGE_SIZE);
    let mut offset = 0;
    let mut seen = RapidHashSet::default();
    let mut calls = Vec::new();
    while calls.len() < limit {
        let rendered = query
            .clone()
            .limit(page_size as u64)
            .offset(offset)
            .render();
        let mut rows = load_strict_rows(access, "AgentToolCall", &rendered).await?;
        let exhausted = rows.len() < page_size;
        offset += rows.len() as u64;
        rows.retain(filed_under_named_session);
        let mut page: Vec<FiledToolSelection> = rows
            .into_iter()
            .map(serde_json::from_value)
            .collect::<std::result::Result<Vec<_>, _>>()
            .context("decoding AgentToolCall rows")?;
        page.retain(|call| seen.insert(call.selection.doc_id.clone()));
        retain_calls_of_their_request(access, &mut page).await?;
        calls.extend(page);
        if exhausted {
            break;
        }
    }
    calls.truncate(limit);
    Ok(calls)
}

async fn load_strict_rows(
    access: &ConfigAccess,
    collection: &str,
    rendered: &Rendered,
) -> Result<Vec<Value>> {
    let response = match access.read(rendered).await {
        Ok(response) => response,
        Err(error) => {
            let error: anyhow::Error = error.into();
            if crate::graphql_access::is_collection_missing_error(collection, &error) {
                return Ok(Vec::new());
            }
            return Err(error);
        }
    };
    decode_strict_rows(&response, collection)
}

fn decode_strict_rows<T>(response: &Value, collection: &str) -> Result<Vec<T>>
where
    T: DeserializeOwned,
{
    if response
        .get("errors")
        .is_some_and(|errors| !errors.is_null() && !errors.as_array().is_some_and(Vec::is_empty))
    {
        anyhow::bail!("{collection} query returned GraphQL errors: {response}");
    }
    let rows = response
        .get("data")
        .and_then(|data| data.get(collection))
        .and_then(Value::as_array)
        .with_context(|| {
            format!("{collection} query returned malformed GraphQL envelope: {response}")
        })?;
    anyhow::ensure!(
        rows.iter().all(Value::is_object),
        "{collection} query returned non-object row in GraphQL envelope: {response}"
    );
    rows.iter()
        .cloned()
        .map(serde_json::from_value)
        .collect::<std::result::Result<Vec<_>, _>>()
        .with_context(|| format!("decoding {collection} rows"))
}
fn push_nonempty(parts: &mut Vec<String>, value: Option<&str>) {
    if let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) {
        parts.push(value.to_owned());
    }
}

fn write_jsonl<T>(path: Option<&std::path::Path>, records: &[T]) -> Result<()>
where
    T: Serialize,
{
    let mut output = String::new();
    for record in records {
        output.push_str(&serde_json::to_string(record)?);
        output.push('\n');
    }

    if let Some(path) = path {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("creating output directory {}", parent.display()))?;
        }
        fs::write(path, output).with_context(|| format!("writing JSONL {}", path.display()))?;
    } else {
        print!("{output}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_observe::observe::trace_export::{
        selected_tool_lookup_error, SelectedToolLookupError,
    };

    #[test]
    fn decode_strict_rows_rejects_malformed_envelopes() {
        for envelope in [
            json!({}),
            json!({"data": {}}),
            json!({"data": {"AgentToolCall": null}}),
            json!({"data": {"AgentToolCall": {"not": "an array"}}}),
            json!({"data": {"AgentToolCall": [["doc-1", "req-1", "req-doc-1"]]}}),
            json!({"data": {"AgentToolCall": []}, "errors": [{"message": "boom"}]}),
        ] {
            assert!(
                decode_strict_rows::<TraceToolSelection>(&envelope, "AgentToolCall").is_err(),
                "malformed envelope must fail: {envelope}"
            );
        }
    }

    #[nuclei::test(threads = 4)]
    async fn trace_export_succeeds_when_tool_call_starts_between_reads() -> Result<()> {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        use gents::runtime::agent::DocumentRuntimeOptions;
        use gents::test_support::running_runtime::{AgentRuntimeHome, BootedRuntime};
        use gents_host::test_support::{ForwardingProxy, ProxyDecision};
        use gents_inference::test_support::scripted_backend::{
            ScriptedBackend, StreamChunk, StreamPlan, StreamResponse,
        };
        use gents_protocol::document_query::{
            fields::agent_tool_call as tool_fields, Create, Direction, Filter, Input, Query,
            Selection,
        };
        use gents_protocol::graphql::extract_mutation_doc_id;
        use gents_store::test_support::read_when_changed;

        let prompt_marker = "trace-export-interleave";
        let plan = StreamPlan::new(
            prompt_marker,
            vec![
                StreamResponse::streams(
                    prompt_marker,
                    vec![StreamChunk::tool_call("call-early", "read", "{}")],
                ),
                StreamResponse::streams(
                    "call-early",
                    vec![StreamChunk::tool_call("call-late", "read", "{}")],
                ),
                StreamResponse::completes("call-late", ["done"]),
            ],
        );
        let backend = ScriptedBackend::start_with_plans("default", vec![plan])?;
        let hold_second_turn = backend.hold("call-early");
        let hold_third_turn = backend.hold("call-late");

        let home = AgentRuntimeHome::start_with_wire_api(
            "trace-export-race",
            None,
            backend.endpoint(),
            1,
            gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
            Some(gents_loop::openai_wire::OpenAiWireApi::Responses),
        )
        .await;
        let runtime = BootedRuntime::boot(&home, DocumentRuntimeOptions::default()).await;

        let request_id = "req-trace-interleave";
        let session_id = "session-trace-interleave";
        let request_doc_id = home
            .submit_request(
                &home.binding.agent_did,
                request_id,
                session_id,
                prompt_marker,
            )
            .await;

        hold_second_turn.entered().await;
        let agent_access = home.agent_access();
        let tool_query = Query::select(
            Selection::doc_id()
                .field(tool_fields::TOOL_CALL_ID)
                .field(tool_fields::LIFECYCLE_STATE),
        )
        .filter(Filter::eq(tool_fields::REQUEST_DOC_ID, &request_doc_id))
        .order_by(tool_fields::STARTED_AT, Direction::Asc)
        .render();
        let initial_ids: Vec<String> = read_when_changed(
            home.home.node.as_ref(),
            "AgentToolCall",
            "first tool call persisted",
            || async {
                let response = agent_access
                    .read(&tool_query)
                    .await
                    .map_err(|err| format!("{err:#}"))?;
                let rows = response["data"]["AgentToolCall"]
                    .as_array()
                    .ok_or_else(|| format!("missing AgentToolCall rows: {response}"))?;
                if rows.len() == 1 {
                    let ids = rows
                        .iter()
                        .filter_map(|row| row["tool_call_id"].as_str().map(ToOwned::to_owned))
                        .collect::<Vec<_>>();
                    Ok(ids)
                } else {
                    Err(format!("expected 1 tool call, saw {}", rows.len()))
                }
            },
        )
        .await;
        let first_call_id = initial_ids[0].clone();

        let trigger_late = Arc::new(nuclei::sync::Notify::new());
        let late_persisted = Arc::new(nuclei::sync::Notify::new());
        let triggered = Arc::new(AtomicBool::new(false));
        let hook = Arc::new({
            let triggered = Arc::clone(&triggered);
            let trigger_late = Arc::clone(&trigger_late);
            let late_persisted = Arc::clone(&late_persisted);
            move |path: String, body: axum::body::Bytes| {
                let triggered = Arc::clone(&triggered);
                let trigger_late = Arc::clone(&trigger_late);
                let late_persisted = Arc::clone(&late_persisted);
                Box::pin(async move {
                    let is_selection = path.starts_with("/api/v0/graphql")
                        && std::str::from_utf8(&body).is_ok_and(|text| {
                            text.contains("AgentToolCall(") && text.contains("DESC")
                        });
                    if is_selection && !triggered.swap(true, Ordering::SeqCst) {
                        trigger_late.notify_one();
                        late_persisted.notified().await;
                    }
                    ProxyDecision::Forward
                }) as futures_util::future::BoxFuture<'static, ProxyDecision>
            }
        });
        let proxy = ForwardingProxy::spawn(home.home.graphql_endpoint(), hook).await;
        let proxy_access = ConfigAccess::Graphql(gents_host::test_support::user_endpoint(
            &proxy.graphql,
            &home.home.user,
        ));

        let args = TraceExportArgs {
            home: None,
            graphql: None,
            request_id: Some(request_id.to_owned()),
            session_id: None,
            stamp_run_id: None,
            case_id: None,
            limit: 100,
            output_file: None,
        };

        let mut export_fut = std::pin::pin!(export_records(&proxy_access, &args));
        let (records, all_call_ids) = nuclei::select! {
            result = &mut export_fut => (result?, Vec::new()),
            () = trigger_late.notified() => {
                hold_second_turn.release();
                let ids: Vec<String> = read_when_changed(
                    home.home.node.as_ref(),
                    "AgentToolCall",
                    "second tool call persisted",
                    || async {
                        let response = agent_access
                            .read(&tool_query)
                            .await
                            .map_err(|err| format!("{err:#}"))?;
                        let rows = response["data"]["AgentToolCall"]
                            .as_array()
                            .ok_or_else(|| format!("missing AgentToolCall rows: {response}"))?;
                        if rows.len() == 2 {
                            let ids = rows
                                .iter()
                                .filter_map(|row| {
                                    row["tool_call_id"].as_str().map(ToOwned::to_owned)
                                })
                                .collect::<Vec<_>>();
                            Ok(ids)
                        } else {
                            Err(format!("expected 2 tool calls, saw {}", rows.len()))
                        }
                    },
                )
                .await;
                late_persisted.notify_one();
                (export_fut.await?, ids)
            }
        };
        assert!(
            triggered.load(Ordering::SeqCst),
            "proxy must have interleaved the second tool call before forwarding selection"
        );
        let second_call_id = all_call_ids
            .iter()
            .find(|id| *id != &first_call_id)
            .cloned()
            .context("second tool_call_id")?;
        assert_eq!(
            records.len(),
            2,
            "export must include both calls under selection-first ordering: {records:?}"
        );
        let exported_ids: Vec<&str> = records
            .iter()
            .map(|record| record.tool_call_id.as_str())
            .collect();
        assert!(
            exported_ids.contains(&first_call_id.as_str())
                && exported_ids.contains(&second_call_id.as_str()),
            "expected both {first_call_id} and {second_call_id} in {exported_ids:?}"
        );
        assert!(records
            .iter()
            .all(|record| record.request_id.as_deref() == Some(request_id)));

        let session_query = Query::select(Selection::doc_id())
            .filter(
                Filter::eq(
                    gents_protocol::document_query::fields::agent_session::NODE_DID,
                    home.home.node_did(),
                )
                .and(Filter::eq(
                    gents_protocol::document_query::fields::agent_session::SESSION_ID,
                    session_id,
                )),
            )
            .render();
        let session_doc = agent_access.read(&session_query).await?["data"]["AgentSession"][0]
            ["_docID"]
            .as_str()
            .context("session _docID")?
            .to_owned();
        let orphan_create = Create::new(
            Input::new()
                .set(tool_fields::TOOL_CALL_KEY, "orphan-scope-call")
                .set(tool_fields::NODE_DID, home.home.node_did())
                .set(tool_fields::AGENT_DID, &home.binding.agent_did)
                .set(tool_fields::CREATOR_DID, &home.binding.agent_did)
                .set(tool_fields::REQUESTER_DID, "did:key:foreign-requester")
                .set(tool_fields::REQUEST_ID, request_id)
                .set(tool_fields::REQUEST_DOC_ID, &request_doc_id)
                .set(tool_fields::SESSION_ID, session_id)
                .set(tool_fields::FILED_UNDER_ID, &session_doc)
                .set(tool_fields::MESSAGE_SEQUENCE, 99i64)
                .set(tool_fields::TOOL_NAME, "read")
                .set(tool_fields::TOOL_CALL_ID, "call-orphan")
                .set(tool_fields::STATUS, "completed")
                .set(tool_fields::LIFECYCLE_STATE, "completed")
                .set(tool_fields::STARTED_AT, "2099-01-01T00:00:00Z"),
        )
        .returning(Selection::doc_id())
        .render();
        let orphan_response = agent_access
            .write_rendered("test.orphan_tool_call", &orphan_create)
            .await?;
        let orphan_doc_id = extract_mutation_doc_id(&orphan_response, "AgentToolCall")?;
        let orphan_err = export_records(&agent_access, &args).await.expect_err(
            "a call absent from the canonical timeline for a non-race reason must still fail",
        );
        assert!(
            matches!(
                selected_tool_lookup_error(orphan_err.as_ref()),
                Some(SelectedToolLookupError::AbsentFromTimeline(doc_id)) if doc_id == &orphan_doc_id
            ),
            "{orphan_err:#}"
        );

        hold_third_turn.release();
        drop(proxy);
        runtime.shutdown().await?;
        backend.shutdown().await;
        Ok(())
    }
}
