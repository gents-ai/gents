use std::collections::BTreeMap;
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::{
    extract::{Path as AxumPath, State},
    http::{HeaderMap, StatusCode},
    response::{
        sse::{Event, Sse},
        IntoResponse, Response,
    },
    Json,
};
use defra_http::ExtractIdentity;
use futures_util::{stream, StreamExt};
use gents::eval::{load_run, load_trials, load_verdicts, ProviderReason, RunRecord};
use gents_documents::{EvalCase, EvalDefinition, EvalReducer, EvalSplit, EvalTier};
use gents_eval::checks::verdict_detail;
use gents_eval::report::{
    load_report, load_report_among, load_runs, run_header, EvalReport, SlotClass, SlotReport,
};
use gents_eval::runner::divergence::{read_divergences, Divergence, Severity};
use gents_eval::runner::embedded::{
    export_retained_transcript, TranscriptCalls, TranscriptOptions, POOLED_TRANSCRIPT_FILE,
};
use gents_eval::runner::{
    classify_case, read_evidence_record, read_progress, read_run_view, run_dir, run_view,
    running_elsewhere, slots_owed, validate_directory_name, EligibilityContext,
    EligibilityDecision, TrialLocator, CANCEL_MARKER,
};
use gents_eval::subject::{build_subject_for_definition, SubjectCommandExecution};
use gents_inference::auth::credential::{list_stored_accounts, StoredAccount};
use gents_observe::client_inference::{load_inference_setup_state, InferenceBackendView};
use gents_observe::observe::adapter_projection::ProjectionRedactionMode;
use gents_protocol::operations::eval::{
    EvalBatchLaunchRequest, EvalCancelRequest, EvalCaseCheckDetail, EvalCaseContinuationDetail,
    EvalCaseDetailResponse, EvalCaseSeedDetail, EvalCaseStageDetail, EvalCatalogCasePreview,
    EvalCatalogDefinitionSummary, EvalCatalogResponse, EvalDivergenceWire, EvalErrorBody,
    EvalExecutionClass, EvalLaunchRequest, EvalOperationError, EvalProfileOption,
    EvalRunCellSummary, EvalRunDetailResponse, EvalRunListItem, EvalRunStatus,
    EvalRunsListResponse, EvalSlotCountsWire, EvalSplitCount, EvalStagePreview,
    EvalTrialDetailResponse, EvalTrialVerdictWire,
};
use gents_store::collection::Collection;
use gents_store::config_client::{ConfigAccess, GraphqlEndpoint};
use gents_store::graphql::escape_graphql_string;
use gents_store::identity::NodeIdentity;

use crate::eval_supervisor::{
    definition_cluster_nodes, eval_host_action_decision, load_definition, EvalHostActionDecision,
    EvalRunSupervisor, RunRuntimeState,
};
use crate::http::private_reader::{authorize_private_reader, private};
use crate::http::router::RuntimeHttpState;
use crate::http::shutdown_streams::bearer_remaining_ttl;

const EVAL_STREAM_LIFETIME: Duration = Duration::from_secs(300);
const EVAL_STREAM_POLL_INTERVAL: Duration = Duration::from_millis(500);
const EVAL_STREAM_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
const STAGE_PREVIEW_MAX_CHARS: usize = 160;

struct AuthorizedAction {
    runtime: gents::Gents,
    caller_did: String,
    reader_endpoint: GraphqlEndpoint,
}

struct AuthorizedReader {
    reader_access: ConfigAccess,
    caller_did: String,
    reader_endpoint: GraphqlEndpoint,
}

async fn authorize_eval_action(
    state: &RuntimeHttpState,
    identity: &ExtractIdentity,
    headers: &HeaderMap,
    requested_node_did: Option<&str>,
    allow_host_bash: bool,
) -> Result<AuthorizedAction, Box<Response>> {
    let reader_auth = authorize_private_reader(state, identity, headers).await;
    let caller_is_owner_or_admin = reader_auth.is_ok();
    let node_matches = requested_node_did.is_none_or(|did| did == state.node_did);
    let runtime = state.activation_runtime.get().cloned();
    match eval_host_action_decision(
        caller_is_owner_or_admin,
        node_matches,
        runtime.is_some(),
        allow_host_bash,
    ) {
        EvalHostActionDecision::Allow => {}
        EvalHostActionDecision::RefuseUnauthorized => {
            let status = reader_auth
                .err()
                .map(|response| response.status())
                .unwrap_or(StatusCode::FORBIDDEN);
            return Err(Box::new(unauthorized_response(status)));
        }
        EvalHostActionDecision::RefuseNodeMismatch => {
            return Err(Box::new(error_response(EvalOperationError::NodeMismatch {
                expected: state.node_did.clone(),
                actual: requested_node_did.unwrap_or_default().to_owned(),
            })));
        }
        EvalHostActionDecision::RefuseRuntimeNotReady => {
            return Err(Box::new(error_response(
                EvalOperationError::RuntimeNotReady("Runtime is not ready.".to_owned()),
            )));
        }
        EvalHostActionDecision::RefuseHostBash => {
            return Err(Box::new(error_response(
                EvalOperationError::HostBashRefused,
            )));
        }
    }
    let runtime = runtime.expect("runtime_ready was verified by eval_host_action_decision");
    let reader_endpoint =
        reader_auth.expect("caller_is_owner_or_admin was verified by eval_host_action_decision");
    let caller_did = identity
        .did()
        .map(|did| did.as_ref().to_owned())
        .ok_or_else(|| Box::new(unauthorized_response(StatusCode::UNAUTHORIZED)))?;
    Ok(AuthorizedAction {
        runtime,
        caller_did,
        reader_endpoint,
    })
}

async fn authorize_eval_reader(
    state: &RuntimeHttpState,
    identity: &ExtractIdentity,
    headers: &HeaderMap,
    requested_node_did: Option<&str>,
) -> Result<AuthorizedReader, Box<Response>> {
    let action = authorize_eval_action(state, identity, headers, requested_node_did, false).await?;
    let member = identity
        .did()
        .ok_or_else(|| Box::new(unauthorized_response(StatusCode::UNAUTHORIZED)))?;
    let authorization =
        gents_store::config_client::client_authentication::ClientAuthorization::from_http(
            identity, headers,
        )
        .map_err(|_| Box::new(unauthorized_response(StatusCode::FORBIDDEN)))?;
    let reader_access =
        ConfigAccess::local_as(action.runtime.observation_node().clone(), member.clone())
            .with_client_authorization(authorization)
            .map_err(|_| Box::new(unauthorized_response(StatusCode::FORBIDDEN)))?;
    Ok(AuthorizedReader {
        reader_access,
        caller_did: action.caller_did,
        reader_endpoint: action.reader_endpoint,
    })
}

fn unauthorized_response(status: StatusCode) -> Response {
    let status = if status == StatusCode::UNAUTHORIZED {
        StatusCode::UNAUTHORIZED
    } else {
        StatusCode::FORBIDDEN
    };
    let error = if status == StatusCode::UNAUTHORIZED {
        "Runtime operator authorization is required."
    } else {
        "This identity does not own the runtime."
    };
    private(
        (
            status,
            Json(EvalErrorBody {
                code: "unauthorized".to_owned(),
                error: error.to_owned(),
            }),
        )
            .into_response(),
    )
}

fn node_local_access(
    state: &RuntimeHttpState,
    runtime: &gents::Gents,
) -> Result<(ConfigAccess, Arc<dyn NodeIdentity>), EvalOperationError> {
    let node_identity = state.node_identity.clone().ok_or_else(|| {
        EvalOperationError::RuntimeNotReady("Runtime node identity is unavailable.".to_owned())
    })?;
    let access = ConfigAccess::local_runtime(
        runtime.observation_node().clone(),
        node_identity.clone(),
    )
    .map_err(|error| {
        tracing::warn!(error = %format!("{error:#}"), "building local runtime access failed");
        EvalOperationError::Internal("runtime store access is unavailable".to_owned())
    })?;
    Ok((access, node_identity))
}

fn error_response(error: EvalOperationError) -> Response {
    let status = match &error {
        EvalOperationError::Unauthorized(_) => StatusCode::FORBIDDEN,
        EvalOperationError::NodeMismatch { .. }
        | EvalOperationError::InvalidRequest(_)
        | EvalOperationError::FreezeRefused(_) => StatusCode::BAD_REQUEST,
        EvalOperationError::HostBashRefused
        | EvalOperationError::NodeOAuthRefused(_)
        | EvalOperationError::HeldOutRefused { .. } => StatusCode::FORBIDDEN,
        EvalOperationError::DuplicateRunId { .. } => StatusCode::CONFLICT,
        EvalOperationError::CapacityExceeded { .. } => StatusCode::TOO_MANY_REQUESTS,
        EvalOperationError::NotFound(_) => StatusCode::NOT_FOUND,
        EvalOperationError::RuntimeNotReady(_) => StatusCode::SERVICE_UNAVAILABLE,
        EvalOperationError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    private((status, Json(error.body())).into_response())
}

pub async fn catalog_handler(
    State(state): State<RuntimeHttpState>,
    identity: ExtractIdentity,
    headers: HeaderMap,
) -> Response {
    let ctx = match authorize_eval_reader(&state, &identity, &headers, None).await {
        Ok(ctx) => ctx,
        Err(refused) => return *refused,
    };
    match build_catalog(&ctx.reader_access, &state.node_did).await {
        Ok(catalog) => private(Json(catalog).into_response()),
        Err(error) => error_response(error),
    }
}

pub async fn case_detail_handler(
    State(state): State<RuntimeHttpState>,
    identity: ExtractIdentity,
    headers: HeaderMap,
    AxumPath((definition_id, case_id)): AxumPath<(String, String)>,
) -> Response {
    let ctx = match authorize_eval_reader(&state, &identity, &headers, None).await {
        Ok(ctx) => ctx,
        Err(refused) => return *refused,
    };
    match load_case_detail(
        &ctx.reader_access,
        &state.node_did,
        &definition_id,
        &case_id,
    )
    .await
    {
        Ok(detail) => private(Json(detail).into_response()),
        Err(error) => error_response(error),
    }
}

pub async fn launch_handler(
    State(state): State<RuntimeHttpState>,
    identity: ExtractIdentity,
    headers: HeaderMap,
    Json(request): Json<EvalLaunchRequest>,
) -> Response {
    let action = match authorize_eval_action(
        &state,
        &identity,
        &headers,
        Some(request.node_did.as_str()),
        request.allow_host_bash,
    )
    .await
    {
        Ok(action) => action,
        Err(refused) => return *refused,
    };
    if state.is_in_recovery_mode() {
        return error_response(EvalOperationError::RuntimeNotReady(
            "Runtime is in fenced Recovery Mode; eval launches are disabled.".to_owned(),
        ));
    }
    let (node_access, node_identity) = match node_local_access(&state, &action.runtime) {
        Ok(pair) => pair,
        Err(error) => return error_response(error),
    };
    match state
        .eval_supervisor
        .launch(node_access, &state.node_did, node_identity, request)
        .await
    {
        Ok(receipt) => private(Json(receipt).into_response()),
        Err(error) => error_response(error),
    }
}

pub async fn launch_batch_handler(
    State(state): State<RuntimeHttpState>,
    identity: ExtractIdentity,
    headers: HeaderMap,
    Json(request): Json<EvalBatchLaunchRequest>,
) -> Response {
    let any_host_bash = request.runs.iter().any(|run| run.allow_host_bash);
    let mismatched_node = request
        .runs
        .iter()
        .find(|run| run.node_did != state.node_did)
        .map(|run| run.node_did.as_str());
    let action =
        match authorize_eval_action(&state, &identity, &headers, mismatched_node, any_host_bash)
            .await
        {
            Ok(action) => action,
            Err(refused) => return *refused,
        };
    if state.is_in_recovery_mode() {
        return error_response(EvalOperationError::RuntimeNotReady(
            "Runtime is in fenced Recovery Mode; eval launches are disabled.".to_owned(),
        ));
    }
    let (node_access, node_identity) = match node_local_access(&state, &action.runtime) {
        Ok(pair) => pair,
        Err(error) => return error_response(error),
    };
    match state
        .eval_supervisor
        .launch_batch(node_access, &state.node_did, node_identity, request)
        .await
    {
        Ok(receipt) => private(Json(receipt).into_response()),
        Err(error) => error_response(error),
    }
}

pub async fn cancel_handler(
    State(state): State<RuntimeHttpState>,
    identity: ExtractIdentity,
    headers: HeaderMap,
    Json(request): Json<EvalCancelRequest>,
) -> Response {
    let ctx =
        match authorize_eval_reader(&state, &identity, &headers, Some(request.node_did.as_str()))
            .await
        {
            Ok(ctx) => ctx,
            Err(refused) => return *refused,
        };
    match state
        .eval_supervisor
        .cancel_run(&ctx.reader_access, &state.node_did, &request)
        .await
    {
        Ok(receipt) => private(Json(receipt).into_response()),
        Err(error) => error_response(error),
    }
}

pub async fn runs_list_handler(
    State(state): State<RuntimeHttpState>,
    identity: ExtractIdentity,
    headers: HeaderMap,
) -> Response {
    let ctx = match authorize_eval_reader(&state, &identity, &headers, None).await {
        Ok(ctx) => ctx,
        Err(refused) => return *refused,
    };
    let runs_dir = match state.eval_supervisor.runs_dir() {
        Ok(dir) => dir,
        Err(error) => return error_response(error),
    };
    match build_runs_list(
        &ctx.reader_access,
        &state.node_did,
        runs_dir,
        &state.eval_supervisor,
    )
    .await
    {
        Ok(list) => private(Json(list).into_response()),
        Err(error) => error_response(error),
    }
}

pub async fn run_detail_handler(
    State(state): State<RuntimeHttpState>,
    identity: ExtractIdentity,
    headers: HeaderMap,
    AxumPath(run_id): AxumPath<String>,
) -> Response {
    let ctx = match authorize_eval_reader(&state, &identity, &headers, None).await {
        Ok(ctx) => ctx,
        Err(refused) => return *refused,
    };
    let runs_dir = match state.eval_supervisor.runs_dir() {
        Ok(dir) => dir,
        Err(error) => return error_response(error),
    };
    match load_run_detail(
        &ctx.reader_access,
        &state.node_did,
        runs_dir,
        &state.eval_supervisor,
        &run_id,
    )
    .await
    {
        Ok(detail) => private(Json(detail).into_response()),
        Err(error) => error_response(error),
    }
}

struct StreamState {
    reader_access: ConfigAccess,
    reader_endpoint: GraphqlEndpoint,
    caller_did: String,
    node_did: String,
    runs_dir: PathBuf,
    supervisor: Arc<EvalRunSupervisor>,
    run_id: String,
    subscriber: Option<nuclei::sync::watch::Receiver<u64>>,
    _permit: nuclei::sync::OwnedSemaphorePermit,
    last_dedup_key: String,
    completed_once: bool,
    finished: bool,
    deadline: std::time::Instant,
    last_emit: std::time::Instant,
    bearer_bounded: bool,
}

pub async fn run_stream_handler(
    State(state): State<RuntimeHttpState>,
    identity: ExtractIdentity,
    headers: HeaderMap,
    AxumPath(run_id): AxumPath<String>,
) -> Response {
    let ctx = match authorize_eval_reader(&state, &identity, &headers, None).await {
        Ok(ctx) => ctx,
        Err(refused) => return *refused,
    };
    let permit = match state.eval_supervisor.acquire_stream_permit() {
        Ok(permit) => permit,
        Err(error) => return error_response(error),
    };
    let runs_dir = match state.eval_supervisor.runs_dir() {
        Ok(dir) => dir.to_path_buf(),
        Err(error) => return error_response(error),
    };
    let initial = match load_run_detail(
        &ctx.reader_access,
        &state.node_did,
        &runs_dir,
        &state.eval_supervisor,
        &run_id,
    )
    .await
    {
        Ok(detail) => detail,
        Err(error) => return error_response(error),
    };

    let initial_active = initial.active;
    let initial_dedup_key = snapshot_dedup_key(&initial);
    let initial_json = match serde_json::to_string(&initial) {
        Ok(json) => json,
        Err(error) => {
            tracing::warn!(%error, "encoding initial eval stream snapshot failed");
            return error_response(EvalOperationError::Internal(
                "failed to encode eval stream snapshot".to_owned(),
            ));
        }
    };
    let bearer_ttl = bearer_remaining_ttl(&headers);
    let (lifetime, bearer_bounded) = match bearer_ttl {
        Some(ttl) if ttl < EVAL_STREAM_LIFETIME => (ttl, true),
        _ => (EVAL_STREAM_LIFETIME, false),
    };
    let stream_state = StreamState {
        reader_access: ctx.reader_access,
        reader_endpoint: ctx.reader_endpoint,
        caller_did: ctx.caller_did,
        node_did: state.node_did.clone(),
        runs_dir,
        supervisor: Arc::clone(&state.eval_supervisor),
        run_id: run_id.clone(),
        subscriber: state.eval_supervisor.subscribe(&run_id),
        _permit: permit,
        last_dedup_key: initial_dedup_key,
        completed_once: !initial_active,
        finished: false,
        deadline: std::time::Instant::now() + lifetime,
        last_emit: std::time::Instant::now(),
        bearer_bounded,
    };

    let updates = stream::unfold(stream_state, |mut st| async move {
        if st.finished {
            return None;
        }
        if st.completed_once {
            st.finished = true;
            return Some((
                Ok::<_, Infallible>(Event::default().event("complete").data("{}")),
                st,
            ));
        }
        loop {
            let now = std::time::Instant::now();
            if now >= st.deadline {
                st.finished = true;
                let (event_name, reason) = if st.bearer_bounded {
                    ("expired", r#"{"reason":"bearer_expired"}"#)
                } else {
                    ("timeout", r#"{"reason":"stream_lifetime_expired"}"#)
                };
                return Some((
                    Ok::<_, Infallible>(Event::default().event(event_name).data(reason)),
                    st,
                ));
            }
            let wait = EVAL_STREAM_POLL_INTERVAL.min(st.deadline.saturating_duration_since(now));
            match &mut st.subscriber {
                Some(rx) => {
                    let _ = nuclei::time::timeout(wait, rx.changed()).await;
                }
                None => {
                    nuclei::time::sleep(wait).await;
                }
            }
            if let Some(auth_end) =
                recheck_stream_operator(&st.caller_did, &st.node_did, &st.reader_endpoint).await
            {
                st.finished = true;
                return Some((Ok::<_, Infallible>(auth_end), st));
            }

            let runtime_state = st.supervisor.run_state(&st.run_id);
            let snapshot = if runtime_state.active {
                load_active_stream_snapshot(&st.node_did, &st.runs_dir, &st.run_id, &runtime_state)
                    .await
            } else {
                load_run_detail(
                    &st.reader_access,
                    &st.node_did,
                    &st.runs_dir,
                    &st.supervisor,
                    &st.run_id,
                )
                .await
            };
            match snapshot {
                Ok(detail) => {
                    let still_active = detail.active;
                    let dedup_key = snapshot_dedup_key(&detail);
                    let payload = serde_json::to_string(&detail).unwrap_or_else(|_| "{}".into());
                    if !still_active {
                        st.completed_once = true;
                        st.last_dedup_key = dedup_key;
                        return Some((
                            Ok::<_, Infallible>(Event::default().event("snapshot").data(payload)),
                            st,
                        ));
                    }
                    if dedup_key != st.last_dedup_key {
                        st.last_dedup_key = dedup_key;
                        st.last_emit = std::time::Instant::now();
                        return Some((
                            Ok::<_, Infallible>(Event::default().event("snapshot").data(payload)),
                            st,
                        ));
                    }
                    if std::time::Instant::now().saturating_duration_since(st.last_emit)
                        >= EVAL_STREAM_KEEPALIVE_INTERVAL
                    {
                        st.last_emit = std::time::Instant::now();
                        return Some((
                            Ok::<_, Infallible>(Event::default().comment("keep-alive")),
                            st,
                        ));
                    }
                }
                Err(error) => {
                    st.finished = true;
                    let payload =
                        serde_json::to_string(&error.body()).unwrap_or_else(|_| "{}".into());
                    return Some((
                        Ok::<_, Infallible>(Event::default().event("error").data(payload)),
                        st,
                    ));
                }
            }
        }
    });

    let stream = stream::once(async move {
        Ok::<_, Infallible>(Event::default().event("snapshot").data(initial_json))
    })
    .chain(updates);

    private(Sse::new(stream).into_response())
}

async fn recheck_stream_operator(
    caller_did: &str,
    node_did: &str,
    reader_endpoint: &GraphqlEndpoint,
) -> Option<Event> {
    if caller_did == node_did {
        return None;
    }
    match ConfigAccess::Graphql(reader_endpoint.clone())
        .actor_is_native_admin()
        .await
    {
        Ok(true) => None,
        Ok(false) => Some(
            Event::default()
                .event("revoked")
                .data(r#"{"reason":"operator_authority_revoked"}"#),
        ),
        Err(_) => Some(
            Event::default()
                .event("expired")
                .data(r#"{"reason":"operator_authority_unreadable"}"#),
        ),
    }
}

async fn load_active_stream_snapshot(
    node_did: &str,
    runs_dir: &Path,
    run_id: &str,
    runtime_state: &RunRuntimeState,
) -> Result<EvalRunDetailResponse, EvalOperationError> {
    let dir = run_dir(runs_dir, run_id)
        .map_err(|error| EvalOperationError::InvalidRequest(format!("{error:#}")))?;
    let (progress, view) = nuclei::task::spawn_blocking(move || {
        let progress = read_progress(&dir);
        let view = read_run_view(&dir);
        (progress, view)
    })
    .await;
    let view_json = view
        .as_ref()
        .map(serde_json::to_value)
        .transpose()
        .map_err(|error| {
            tracing::warn!(%error, run_id, "encoding RunView failed");
            EvalOperationError::Internal("failed to encode eval run view".to_owned())
        })?;
    let progress_json = progress
        .as_ref()
        .map(serde_json::to_value)
        .transpose()
        .map_err(|error| {
            tracing::warn!(%error, run_id, "encoding Progress failed");
            EvalOperationError::Internal("failed to encode eval progress".to_owned())
        })?;
    Ok(EvalRunDetailResponse {
        run_id: run_id.to_owned(),
        node_did: node_did.to_owned(),
        status: EvalRunStatus::Running,
        active: true,
        view: view_json,
        progress: progress_json,
        error: runtime_state.error.clone(),
    })
}

fn snapshot_dedup_key(detail: &EvalRunDetailResponse) -> String {
    let mut normalized = serde_json::to_value(detail).unwrap_or(serde_json::Value::Null);
    strip_volatile_timestamps(&mut normalized);
    normalized.to_string()
}

fn strip_volatile_timestamps(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            map.remove("written_at");
            for child in map.values_mut() {
                strip_volatile_timestamps(child);
            }
        }
        serde_json::Value::Array(items) => {
            for child in items {
                strip_volatile_timestamps(child);
            }
        }
        _ => {}
    }
}

pub async fn trial_detail_handler(
    State(state): State<RuntimeHttpState>,
    identity: ExtractIdentity,
    headers: HeaderMap,
    AxumPath((run_id, trial_id)): AxumPath<(String, String)>,
) -> Response {
    let ctx = match authorize_eval_reader(&state, &identity, &headers, None).await {
        Ok(ctx) => ctx,
        Err(refused) => return *refused,
    };
    let runs_dir = match state.eval_supervisor.runs_dir() {
        Ok(dir) => dir,
        Err(error) => return error_response(error),
    };
    let edge = match state.eval_supervisor.edge() {
        Ok(edge) => edge,
        Err(error) => return error_response(error),
    };
    let Some(node_identity) = state.node_identity.as_ref() else {
        return error_response(EvalOperationError::RuntimeNotReady(
            "Runtime node identity is unavailable.".to_owned(),
        ));
    };
    match load_trial_detail(
        &ctx.reader_access,
        &state.node_did,
        runs_dir,
        &edge,
        node_identity.as_ref(),
        &run_id,
        &trial_id,
    )
    .await
    {
        Ok(detail) => private(Json(detail).into_response()),
        Err(error) => error_response(error),
    }
}

async fn list_definitions(
    access: &ConfigAccess,
    node_did: &str,
) -> Result<Vec<EvalDefinition>, EvalOperationError> {
    let (fields, _) = gents_documents::config_projection(Collection::EvalDefinition, None)
        .map_err(|error| {
            tracing::warn!(error = %format!("{error:#}"), "projecting EvalDefinition fields failed");
            EvalOperationError::Internal("failed to query eval definitions".to_owned())
        })?;
    let query = format!(
        r#"{{ EvalDefinition(filter: {{ node_did: {{ _eq: "{owner}" }} }}) {{ {fields} }} }}"#,
        owner = escape_graphql_string(node_did),
        fields = fields.join(" "),
    );
    let response = access
        .transact_readonly("eval.http.list_definitions", |txn| {
            let query = &query;
            Box::pin(async move { txn.execute(query).await })
        })
        .await
        .map_err(|error| {
            tracing::warn!(error = %format!("{error:#}"), "listing eval definitions failed");
            EvalOperationError::Internal("failed to list eval definitions".to_owned())
        })?;
    let rows = response["data"]["EvalDefinition"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut definitions = Vec::with_capacity(rows.len());
    for row in rows {
        match serde_json::from_value::<EvalDefinition>(row) {
            Ok(definition) if definition.node_did == node_did => definitions.push(definition),
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(%error, "skipping undecodable EvalDefinition in catalog");
            }
        }
    }
    definitions.sort_by(|left, right| left.definition_id.cmp(&right.definition_id));
    Ok(definitions)
}

async fn build_catalog(
    access: &ConfigAccess,
    node_did: &str,
) -> Result<EvalCatalogResponse, EvalOperationError> {
    let definitions = list_definitions(access, node_did).await?;
    let summaries = definitions.iter().map(summarize_definition).collect();

    let setup = load_inference_setup_state(access, node_did)
        .await
        .map_err(|error| {
            tracing::warn!(error = %format!("{error:#}"), "loading inference setup state failed");
            EvalOperationError::Internal("failed to load inference settings".to_owned())
        })?;
    let accounts = list_stored_accounts(access, node_did)
        .await
        .unwrap_or_default();

    let backends_by_id: BTreeMap<&str, &InferenceBackendView> = setup
        .inference_backends
        .iter()
        .map(|backend| (backend.backend_id.as_str(), backend))
        .collect();

    let mut profiles: Vec<EvalProfileOption> = setup
        .inference_profiles
        .iter()
        .map(|profile| {
            let backend = backends_by_id.get(profile.backend_id.as_str()).copied();
            let auth_kind = backend.and_then(|b| b.auth_kind.clone());
            let uses_node_oauth =
                matches!(auth_kind.as_deref(), Some("node_oauth" | "node_oauth_pool"));
            let oauth_accounts_ready = if uses_node_oauth {
                count_ready_oauth_accounts(backend, &accounts)
            } else {
                0
            };
            EvalProfileOption {
                profile_id: profile.profile_id.clone(),
                display_name: profile.display_name.clone(),
                backend_id: profile.backend_id.clone(),
                backend_name: backend.and_then(|b| b.name.clone()),
                provider_kind: backend.and_then(|b| b.provider_kind.clone()),
                model_name: profile.model_name.clone(),
                auth_kind,
                uses_node_oauth,
                oauth_accounts_ready,
                enabled: backend.and_then(|b| b.enabled).unwrap_or(true),
                tags: profile.tags.clone(),
            }
        })
        .collect();
    profiles.sort_by(|left, right| left.profile_id.cmp(&right.profile_id));

    Ok(EvalCatalogResponse {
        node_did: node_did.to_owned(),
        definitions: summaries,
        profiles,
    })
}

fn count_ready_oauth_accounts(
    backend: Option<&InferenceBackendView>,
    accounts: &[StoredAccount],
) -> u32 {
    use gents_inference::backends::provider::{BackendProviderKind, BackendProviderOauthExt as _};

    let Some(backend) = backend else {
        return 0;
    };
    let provider_filter = backend.provider_kind.as_deref().and_then(|kind| {
        serde_json::from_value::<BackendProviderKind>(serde_json::Value::String(kind.to_owned()))
            .ok()
            .and_then(BackendProviderKind::oauth_provider)
    });
    let single_account = backend.auth_kind.as_deref() == Some("node_oauth");
    accounts
        .iter()
        .filter(|account| {
            account.enabled
                && provider_filter.is_some_and(|provider| account.provider == provider)
                && (!single_account || account.account_ref == backend.account_ref)
        })
        .count() as u32
}

fn definition_eligibility_context(definition: &EvalDefinition) -> EligibilityContext {
    match build_subject_for_definition(definition, SubjectCommandExecution::Off) {
        Ok(files) => EligibilityContext::from_subject_files(&files, definition.subject.host_bash),
        Err(error) => {
            let mut ctx = EligibilityContext {
                tools_unrestricted_bash: definition.subject.host_bash,
                ..EligibilityContext::default()
            };
            ctx.subject_tenant_ceiling_blockers
                .push(format!("subject build failed: {error:#}"));
            ctx
        }
    }
}

fn summarize_definition(definition: &EvalDefinition) -> EvalCatalogDefinitionSummary {
    let mut split_counts: BTreeMap<&'static str, u32> = BTreeMap::new();
    let mut visible_cases = Vec::new();
    let mut held_out_case_count = 0u32;
    let mut any_isolated = false;
    let eligibility_ctx = definition_eligibility_context(definition);

    for case in &definition.cases {
        let split_name = split_name(case.split);
        *split_counts.entry(split_name).or_insert(0) += 1;
        if case.split == EvalSplit::HeldOut {
            held_out_case_count += 1;
            continue;
        }
        let (execution_class, execution_class_reason) =
            classify_case_execution(definition, case, &eligibility_ctx);
        if matches!(execution_class, EvalExecutionClass::Isolated) {
            any_isolated = true;
        }
        let mut acceptance_check_count = 0u32;
        let mut development_check_count = 0u32;
        let mut stage_previews = Vec::with_capacity(case.stages.len());
        for stage in &case.stages {
            let mut stage_acceptance = 0u32;
            let mut stage_development = 0u32;
            for check in &stage.checks {
                match check.tier {
                    EvalTier::Acceptance => stage_acceptance += 1,
                    EvalTier::Development => stage_development += 1,
                }
            }
            acceptance_check_count += stage_acceptance;
            development_check_count += stage_development;
            let (kind, preview) = if let Some(seed) = &stage.seed {
                ("seed".to_owned(), format!("seed {}", seed.collection))
            } else {
                ("prompt".to_owned(), truncate_preview(&stage.prompt))
            };
            stage_previews.push(EvalStagePreview {
                stage_id: stage.stage_id.clone(),
                kind,
                preview,
                acceptance_check_count: stage_acceptance,
                development_check_count: stage_development,
            });
        }
        visible_cases.push(EvalCatalogCasePreview {
            case_id: case.case_id.clone(),
            split: split_name.to_owned(),
            execution_class,
            execution_class_reason,
            stage_count: case.stages.len() as u32,
            stage_previews,
            acceptance_check_count,
            development_check_count,
        });
    }

    let execution_class = if let Some(nodes) = definition_cluster_nodes(definition) {
        EvalExecutionClass::MultiNode { nodes }
    } else if any_isolated || definition.subject.host_bash {
        EvalExecutionClass::Isolated
    } else {
        EvalExecutionClass::Pooled
    };

    let splits = split_counts
        .into_iter()
        .map(|(split, count)| EvalSplitCount {
            split: split.to_owned(),
            count,
        })
        .collect();

    EvalCatalogDefinitionSummary {
        definition_id: definition.definition_id.clone(),
        title: definition.title.clone(),
        comparability_version: definition.comparability_version,
        tags: definition.tags.clone(),
        host_bash: definition.subject.host_bash,
        case_count: visible_cases.len() as u32,
        held_out_case_count,
        splits,
        execution_class,
        cases: visible_cases,
    }
}

async fn load_case_detail(
    access: &ConfigAccess,
    node_did: &str,
    definition_id: &str,
    case_id: &str,
) -> Result<EvalCaseDetailResponse, EvalOperationError> {
    let definition = load_definition(access, node_did, definition_id).await?;
    let Some(case) = definition.cases.iter().find(|c| c.case_id == case_id) else {
        return Err(EvalOperationError::NotFound(format!(
            "case {case_id:?} not found in eval definition {definition_id:?}"
        )));
    };
    if case.split == EvalSplit::HeldOut {
        return Err(EvalOperationError::HeldOutRefused {
            definition_id: definition_id.to_owned(),
            case_id: case_id.to_owned(),
        });
    }
    let eligibility_ctx = definition_eligibility_context(&definition);
    let (execution_class, execution_class_reason) =
        classify_case_execution(&definition, case, &eligibility_ctx);
    let stages = case
        .stages
        .iter()
        .map(|stage| EvalCaseStageDetail {
            stage_id: stage.stage_id.clone(),
            prompt: (!stage.prompt.trim().is_empty()).then(|| stage.prompt.clone()),
            seed: stage.seed.as_ref().map(|seed| EvalCaseSeedDetail {
                collection: seed.collection.clone(),
                document: seed.document.clone(),
            }),
            expect_fire: stage.expect_fire,
            settle: stage.settle,
            deadline_secs: stage.deadline_secs,
            continuation: stage
                .continuation
                .as_ref()
                .map(|cont| EvalCaseContinuationDetail {
                    prompt: cont.prompt.clone(),
                    max: cont.max,
                    until: cont.until.clone(),
                }),
            review_previous: stage.review_previous,
            checks: stage
                .checks
                .iter()
                .map(|check| EvalCaseCheckDetail {
                    check: check.check.clone(),
                    tier: tier_name(check.tier).to_owned(),
                    weight: check.weight,
                    params: check.params.clone(),
                })
                .collect(),
            captures: stage
                .capture
                .iter()
                .filter_map(|capture| serde_json::to_value(capture).ok())
                .collect(),
        })
        .collect();

    let definition_fixtures = definition
        .fixtures
        .as_ref()
        .and_then(|fixtures| serde_json::to_value(fixtures).ok());
    let case_fixtures = case
        .fixtures
        .as_ref()
        .and_then(|fixtures| serde_json::to_value(fixtures).ok());

    Ok(EvalCaseDetailResponse {
        definition_id: definition.definition_id,
        definition_title: definition.title,
        case_id: case.case_id.clone(),
        split: split_name(case.split).to_owned(),
        reducer: reducer_name(case.reducer).to_owned(),
        execution_class,
        execution_class_reason,
        tags: definition.tags,
        definition_fixtures,
        case_fixtures,
        goal: case.goal.clone(),
        stages,
    })
}

async fn build_runs_list(
    access: &ConfigAccess,
    node_did: &str,
    runs_dir: &Path,
    supervisor: &EvalRunSupervisor,
) -> Result<EvalRunsListResponse, EvalOperationError> {
    let records = load_runs(access, node_did).await.map_err(|error| {
        tracing::warn!(error = %format!("{error:#}"), "loading eval runs failed");
        EvalOperationError::Internal("failed to list eval runs".to_owned())
    })?;
    let peers: Vec<_> = records.iter().map(run_header).collect();
    let definitions = list_definitions(access, node_did).await.unwrap_or_default();
    let titles: BTreeMap<&str, Option<&str>> = definitions
        .iter()
        .map(|def| (def.definition_id.as_str(), def.title.as_deref()))
        .collect();
    let setup = load_inference_setup_state(access, node_did).await.ok();
    let profile_models: BTreeMap<&str, &str> = setup
        .as_ref()
        .map(|state| {
            state
                .inference_profiles
                .iter()
                .map(|profile| (profile.profile_id.as_str(), profile.model_name.as_str()))
                .collect()
        })
        .unwrap_or_default();

    let mut items = Vec::with_capacity(records.len());
    for record in &records {
        if record.origin.split == EvalSplit::HeldOut {
            continue;
        }
        let runtime_state = supervisor.run_state(&record.run_id);
        let report = load_report_among(access, node_did, runs_dir, record, &peers)
            .await
            .ok();
        let need_disk_divergences = report.as_ref().is_none_or(|r| r.divergences.is_none());
        let disk_dir = run_dir(runs_dir, &record.run_id).ok();
        let (disk_divergences, cancel_marker_present, externally_active) = match disk_dir {
            Some(dir) => {
                nuclei::task::spawn_blocking(move || {
                    let div = if need_disk_divergences {
                        read_divergences(&dir)
                    } else {
                        None
                    };
                    let cancelled = dir.join(CANCEL_MARKER).exists();
                    let active = running_elsewhere(&dir);
                    (div, cancelled, active)
                })
                .await
            }
            None => (None, false, false),
        };
        let divergences = report
            .as_ref()
            .and_then(|r| r.divergences.clone())
            .or(disk_divergences)
            .unwrap_or_default()
            .into_iter()
            .map(divergence_wire)
            .collect();
        let (slots, headline_bp, cells) = match &report {
            Some(report) => summarize_report_cells(record, report, &profile_models),
            None => fallback_run_cells(record, &profile_models),
        };
        let owed_slots =
            if runtime_state.active || externally_active || record.invalidated.is_some() {
                None
            } else {
                load_trials(access, node_did, &record.run_id)
                    .await
                    .ok()
                    .map(|trials| slots_owed(record, &trials))
            };
        let status = derive_run_status(
            record,
            report.as_ref(),
            &runtime_state,
            cancel_marker_present,
            externally_active,
            owed_slots,
        );
        items.push(EvalRunListItem {
            run_id: record.run_id.clone(),
            definition_id: record.origin.definition.definition_id.clone(),
            definition_title: titles
                .get(record.origin.definition.definition_id.as_str())
                .and_then(|title| (*title).map(str::to_owned)),
            comparability_version: record.origin.definition.comparability_version,
            split: split_name(record.origin.split).to_owned(),
            created_at: record.created_at.clone(),
            status,
            active: runtime_state.active || externally_active,
            slots,
            headline_bp,
            cells,
            divergences,
        });
    }
    items.sort_by(|left, right| {
        (&right.created_at, &right.run_id).cmp(&(&left.created_at, &left.run_id))
    });

    Ok(EvalRunsListResponse {
        node_did: node_did.to_owned(),
        runs: items,
    })
}

async fn load_run_detail(
    access: &ConfigAccess,
    node_did: &str,
    runs_dir: &Path,
    supervisor: &EvalRunSupervisor,
    run_id: &str,
) -> Result<EvalRunDetailResponse, EvalOperationError> {
    let dir = run_dir(runs_dir, run_id)
        .map_err(|error| EvalOperationError::InvalidRequest(format!("{error:#}")))?;
    let runtime_state = supervisor.run_state(run_id);
    let Some(record) = load_run(access, node_did, run_id).await.map_err(|error| {
        tracing::warn!(error = %format!("{error:#}"), run_id, "loading eval run failed");
        EvalOperationError::Internal("failed to load eval run".to_owned())
    })?
    else {
        return Err(EvalOperationError::NotFound(format!(
            "no eval run {run_id:?} on {node_did}"
        )));
    };
    if record.origin.split == EvalSplit::HeldOut {
        return Err(EvalOperationError::HeldOutRefused {
            definition_id: record.origin.definition.definition_id,
            case_id: "*".to_owned(),
        });
    }

    let report = load_report(access, node_did, runs_dir, run_id).await.ok();
    let trials = load_trials(access, node_did, run_id).await.ok();
    let owed_slots = trials
        .as_deref()
        .map(|existing| slots_owed(&record, existing));

    let dir_for_fs = dir.clone();
    let report_for_view = report.clone();
    let (progress, view, cancel_marker_present, externally_active) =
        nuclei::task::spawn_blocking(move || {
            let progress = read_progress(&dir_for_fs);
            let view = match report_for_view {
                Some(report) => Some(run_view(report, &dir_for_fs)),
                None => read_run_view(&dir_for_fs),
            };
            let cancel_marker = dir_for_fs.join(CANCEL_MARKER).exists();
            let externally_active = running_elsewhere(&dir_for_fs);
            (progress, view, cancel_marker, externally_active)
        })
        .await;

    let status = derive_run_status(
        &record,
        report.as_ref(),
        &runtime_state,
        cancel_marker_present,
        externally_active,
        owed_slots,
    );
    let view_json = view
        .as_ref()
        .map(serde_json::to_value)
        .transpose()
        .map_err(|error| {
            tracing::warn!(%error, run_id, "encoding RunView failed");
            EvalOperationError::Internal("failed to encode eval run view".to_owned())
        })?;
    let progress_json = progress
        .as_ref()
        .map(serde_json::to_value)
        .transpose()
        .map_err(|error| {
            tracing::warn!(%error, run_id, "encoding Progress failed");
            EvalOperationError::Internal("failed to encode eval progress".to_owned())
        })?;

    Ok(EvalRunDetailResponse {
        run_id: run_id.to_owned(),
        node_did: node_did.to_owned(),
        status,
        active: runtime_state.active || externally_active,
        view: view_json,
        progress: progress_json,
        error: runtime_state.error,
    })
}

async fn load_trial_detail(
    access: &ConfigAccess,
    node_did: &str,
    runs_dir: &Path,
    edge: &edge::Edge,
    evaluator: &dyn NodeIdentity,
    run_id: &str,
    trial_id: &str,
) -> Result<EvalTrialDetailResponse, EvalOperationError> {
    let dir = run_dir(runs_dir, run_id)
        .map_err(|error| EvalOperationError::InvalidRequest(format!("{error:#}")))?;
    validate_directory_name("trial_id", trial_id)
        .map_err(|error| EvalOperationError::InvalidRequest(format!("{error:#}")))?;

    let Some(record) = load_run(access, node_did, run_id).await.map_err(|error| {
        tracing::warn!(error = %format!("{error:#}"), run_id, "loading eval run for trial detail failed");
        EvalOperationError::Internal("failed to load eval run".to_owned())
    })?
    else {
        return Err(EvalOperationError::NotFound(format!(
            "no eval run {run_id:?} on {node_did}"
        )));
    };
    if record.origin.split == EvalSplit::HeldOut {
        return Err(EvalOperationError::HeldOutRefused {
            definition_id: record.origin.definition.definition_id,
            case_id: "*".to_owned(),
        });
    }

    let trials = load_trials(access, node_did, run_id)
        .await
        .map_err(|error| {
            tracing::warn!(error = %format!("{error:#}"), run_id, "loading eval trials failed");
            EvalOperationError::Internal("failed to load eval trials".to_owned())
        })?;
    let Some(trial) = trials.into_iter().find(|t| t.identity.trial_id == trial_id) else {
        return Err(EvalOperationError::NotFound(format!(
            "trial {trial_id:?} not found in eval run {run_id:?}"
        )));
    };

    let report = load_report(access, node_did, runs_dir, run_id).await.ok();
    let canonical_slot: Option<&SlotReport> = report.as_ref().and_then(|report| {
        report
            .cells
            .iter()
            .find(|cell| cell.cell_id == trial.identity.cell_id)
            .and_then(|cell| {
                cell.slots.iter().find(|slot| {
                    slot.latest
                        .as_ref()
                        .is_some_and(|latest| latest.trial_id == trial_id)
                })
            })
    });

    let (outcome_kind, score_bp, verdicts) = if let Some(slot) = canonical_slot {
        let verdicts = slot
            .verdicts
            .iter()
            .map(|verdict| EvalTrialVerdictWire {
                verdict_id: verdict.verdict_id.clone(),
                stage_id: verdict.stage_id.clone(),
                check: verdict.check.clone(),
                tier: tier_name(verdict.tier).to_owned(),
                weight: verdict.weight,
                kind: verdict.kind.as_str().to_owned(),
                score_bp: verdict.score_bp,
                detail: verdict.detail.clone(),
                provider_reason: verdict
                    .provider_reason
                    .map(|reason: ProviderReason| reason.as_str().to_owned()),
            })
            .collect();
        (
            Some(slot_class_name(slot.class).to_owned()),
            slot.score_bp,
            verdicts,
        )
    } else {
        let all_verdicts = load_verdicts(access, node_did, run_id)
            .await
            .map_err(|error| {
                tracing::warn!(error = %format!("{error:#}"), run_id, "loading eval verdicts failed");
                EvalOperationError::Internal("failed to load eval verdicts".to_owned())
            })?;
        let mut verdicts: Vec<EvalTrialVerdictWire> = all_verdicts
            .into_iter()
            .filter(|verdict| verdict.trial_id == trial_id)
            .map(|verdict| EvalTrialVerdictWire {
                verdict_id: verdict.verdict_id,
                stage_id: verdict.stage_id,
                check: verdict.check,
                tier: tier_name(verdict.tier).to_owned(),
                weight: verdict.weight,
                kind: verdict.kind.as_str().to_owned(),
                score_bp: verdict.score_bp,
                detail: verdict_detail(&verdict.raw),
                provider_reason: verdict
                    .provider_reason
                    .map(|reason: ProviderReason| reason.as_str().to_owned()),
            })
            .collect();
        verdicts.sort_by(|left, right| {
            (&left.stage_id, &left.check, &left.verdict_id).cmp(&(
                &right.stage_id,
                &right.check,
                &right.verdict_id,
            ))
        });
        (None, None, verdicts)
    };

    let trial_dir: PathBuf = dir.join("trials").join(trial_id);
    let trial_dir_for_pooled = trial_dir.clone();
    let (evidence_record, pooled_transcript_exists) = nuclei::task::spawn_blocking(move || {
        let evidence = read_evidence_record(&trial_dir);
        let pooled = trial_dir_for_pooled.join(POOLED_TRANSCRIPT_FILE).exists();
        (evidence, pooled)
    })
    .await;
    let evidence = evidence_record
        .map(|record| serde_json::to_value(&record))
        .transpose()
        .map_err(|error| {
            tracing::warn!(%error, trial_id, "encoding EvidenceRecord failed");
            EvalOperationError::Internal("failed to encode trial evidence".to_owned())
        })?;

    let locator = TrialLocator {
        trial_node_did: trial.identity.trial_node_did.clone(),
        session_id: trial.identity.session_id.clone(),
        home_hint: trial.identity.home_hint.clone(),
        peer_node_dids: Vec::new(),
    };
    let trial_home = trial
        .identity
        .home_hint
        .as_deref()
        .map(|hint| runs_dir.join(hint).display().to_string());

    let (transcript, transcript_unavailable_reason) = load_trial_transcript(
        edge,
        runs_dir,
        evaluator,
        &record.evaluator_did,
        &trial,
        &locator,
        pooled_transcript_exists,
    )
    .await;

    Ok(EvalTrialDetailResponse {
        run_id: run_id.to_owned(),
        trial_id: trial_id.to_owned(),
        cell_id: trial.identity.cell_id,
        case_id: trial.identity.case_id,
        trial_index: trial.identity.trial_index,
        attempt: trial.identity.attempt,
        outcome_kind,
        score_bp,
        verdicts,
        evidence,
        transcript,
        transcript_unavailable_reason,
        trial_home,
    })
}

async fn load_trial_transcript(
    edge: &edge::Edge,
    runs_dir: &Path,
    evaluator: &dyn NodeIdentity,
    run_evaluator_did: &str,
    trial: &gents::eval::TrialRecord,
    locator: &TrialLocator,
    pooled_transcript_exists: bool,
) -> (Option<serde_json::Value>, Option<String>) {
    let Some(completion) = &trial.completion else {
        return (
            None,
            Some("trial is still active; transcript is available after completion".to_owned()),
        );
    };
    if locator.home_hint.is_none() {
        return (
            None,
            Some("trial did not retain a transcript home".to_owned()),
        );
    }
    if !pooled_transcript_exists && run_evaluator_did != evaluator.did() {
        return (
            None,
            Some(
                "retained trial home was created by a different evaluator identity; inspect it from that home or CLI"
                    .to_owned(),
            ),
        );
    }
    let stage_request_ids: Vec<String> = completion
        .stages
        .iter()
        .filter_map(|stage| stage.request_id.clone())
        .collect();
    let options = TranscriptOptions {
        calls: TranscriptCalls::Final,
        redaction: ProjectionRedactionMode::Full,
    };
    match export_retained_transcript(
        edge,
        runs_dir,
        locator,
        evaluator,
        stage_request_ids,
        options,
    )
    .await
    {
        Ok(transcript) => match serde_json::to_value(transcript) {
            Ok(value) => (Some(value), None),
            Err(error) => {
                tracing::warn!(%error, "encoding TrialTranscript failed");
                (None, Some("failed to encode trial transcript".to_owned()))
            }
        },
        Err(error) => {
            tracing::debug!(
                trial_id = %trial.identity.trial_id,
                error = %format!("{error:#}"),
                "retained trial transcript unavailable"
            );
            (
                None,
                Some("retained trial transcript is unavailable".to_owned()),
            )
        }
    }
}

fn classify_case_execution(
    definition: &EvalDefinition,
    case: &EvalCase,
    ctx: &EligibilityContext,
) -> (EvalExecutionClass, Option<String>) {
    if let Some(nodes) = definition_cluster_nodes(definition) {
        return (
            EvalExecutionClass::MultiNode { nodes },
            Some(format!("multi-node cluster ({nodes} nodes)")),
        );
    }
    match classify_case(definition, case, ctx) {
        EligibilityDecision::Pooled { workload, .. } => (
            EvalExecutionClass::Pooled,
            Some(workload.as_str().to_owned()),
        ),
        EligibilityDecision::Dedicated { reasons } => {
            let joined = reasons
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; ");
            (
                EvalExecutionClass::Isolated,
                (!joined.is_empty()).then_some(joined),
            )
        }
    }
}

fn summarize_report_cells(
    record: &RunRecord,
    report: &EvalReport,
    profile_models: &BTreeMap<&str, &str>,
) -> (EvalSlotCountsWire, Option<u32>, Vec<EvalRunCellSummary>) {
    let mut totals = EvalSlotCountsWire::default();
    let mut cells = Vec::with_capacity(report.cells.len());
    let profiles_by_cell: BTreeMap<&str, &str> = record
        .origin
        .cells
        .iter()
        .map(|spec| (spec.cell_id.as_str(), spec.inference_profile_id.as_str()))
        .collect();

    for cell in &report.cells {
        let counts = cell.counts;
        let scored = counts.pass + counts.fail;
        let planned = counts.pass
            + counts.fail
            + counts.unknown
            + counts.not_evidence
            + counts.abandoned
            + counts.planned;
        totals.planned += planned;
        totals.scored += scored;
        totals.passed += counts.pass;
        totals.failed += counts.fail;
        totals.not_evidence += counts.not_evidence;
        totals.open += counts.planned;
        totals.abandoned += counts.abandoned;
        totals.unknown += counts.unknown;
        let inference_profile_id = profiles_by_cell
            .get(cell.cell_id.as_str())
            .copied()
            .unwrap_or_default()
            .to_owned();
        let model_name = profile_models
            .get(inference_profile_id.as_str())
            .map(|name| (*name).to_owned());
        cells.push(EvalRunCellSummary {
            cell_id: cell.cell_id.clone(),
            label: cell.label.clone(),
            inference_profile_id,
            model_name,
            headline_bp: cell.headline_bp,
            input_tokens: cell.usage.input_tokens,
            output_tokens: cell.usage.output_tokens,
        });
    }

    let headline_bp = (cells.len() == 1).then(|| cells[0].headline_bp).flatten();
    (totals, headline_bp, cells)
}

fn fallback_run_cells(
    record: &RunRecord,
    profile_models: &BTreeMap<&str, &str>,
) -> (EvalSlotCountsWire, Option<u32>, Vec<EvalRunCellSummary>) {
    let planned = (record.origin.case_ids.len()
        * record.origin.cells.len()
        * record.origin.trials_per_case as usize) as u32;
    let slots = EvalSlotCountsWire {
        planned,
        open: planned,
        ..EvalSlotCountsWire::default()
    };
    let cells = record
        .origin
        .cells
        .iter()
        .map(|cell| EvalRunCellSummary {
            cell_id: cell.cell_id.clone(),
            label: cell.label.clone(),
            inference_profile_id: cell.inference_profile_id.clone(),
            model_name: profile_models
                .get(cell.inference_profile_id.as_str())
                .map(|name| (*name).to_owned()),
            headline_bp: None,
            input_tokens: None,
            output_tokens: None,
        })
        .collect();
    (slots, None, cells)
}

fn derive_run_status(
    record: &RunRecord,
    report: Option<&EvalReport>,
    runtime_state: &RunRuntimeState,
    cancel_marker_present: bool,
    externally_active: bool,
    owed_slots: Option<usize>,
) -> EvalRunStatus {
    if record.invalidated.is_some() {
        return EvalRunStatus::Invalidated;
    }
    if runtime_state.active || externally_active {
        return EvalRunStatus::Running;
    }
    if let Some(status) = runtime_state.status {
        return status;
    }
    if let Some(owed) = owed_slots {
        if owed == 0 {
            return EvalRunStatus::Completed;
        }
    } else if let Some(report) = report {
        let open: u32 = report
            .cells
            .iter()
            .map(|c| c.counts.planned + c.counts.abandoned + c.counts.not_evidence)
            .sum();
        if open == 0 {
            return EvalRunStatus::Completed;
        }
    }
    if cancel_marker_present {
        EvalRunStatus::Cancelled
    } else {
        EvalRunStatus::Failed
    }
}

fn divergence_wire(divergence: Divergence) -> EvalDivergenceWire {
    EvalDivergenceWire {
        kind: match divergence.severity {
            Severity::Narrows => "narrows".to_owned(),
            Severity::Adds => "adds".to_owned(),
        },
        code: divergence.kind,
        cell_id: divergence.cell,
        detail: divergence.detail,
    }
}

fn slot_class_name(class: SlotClass) -> &'static str {
    match class {
        SlotClass::Pass => "pass",
        SlotClass::Fail => "fail",
        SlotClass::Unknown => "unknown",
        SlotClass::NotEvidence => "not_evidence",
        SlotClass::Abandoned => "abandoned",
        SlotClass::Planned => "planned",
    }
}

fn split_name(split: EvalSplit) -> &'static str {
    match split {
        EvalSplit::Train => "train",
        EvalSplit::Validation => "validation",
        EvalSplit::HeldOut => "held_out",
    }
}

fn tier_name(tier: EvalTier) -> &'static str {
    match tier {
        EvalTier::Development => "development",
        EvalTier::Acceptance => "acceptance",
    }
}

fn reducer_name(reducer: EvalReducer) -> &'static str {
    match reducer {
        EvalReducer::WeightedMean => "weighted_mean",
        EvalReducer::All => "all",
        EvalReducer::LastStage => "last_stage",
    }
}

fn truncate_preview(text: &str) -> String {
    let single_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = single_line.chars();
    let preview: String = chars.by_ref().take(STAGE_PREVIEW_MAX_CHARS).collect();
    if chars.next().is_some() {
        format!("{preview}…")
    } else {
        preview
    }
}
