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
use gents::eval::{load_run, load_trials, load_verdicts, OutcomeKind, ProviderReason, RunRecord};
use gents_documents::{EvalCase, EvalDefinition, EvalReducer, EvalSplit, EvalTier};
use gents_eval::checks::verdict_detail;
use gents_eval::report::{load_report, load_report_among, load_runs, run_header, EvalReport};
use gents_eval::runner::divergence::{read_divergences, Divergence, Severity};
use gents_eval::runner::embedded::inspect_retained_requests;
use gents_eval::runner::{
    classify_case, read_evidence_record, read_progress, read_run_view, run_dir, run_view,
    EligibilityContext, EligibilityDecision, TrialLocator, CANCEL_MARKER,
};
use gents_inference::auth::credential::{list_stored_accounts, StoredAccount};
use gents_observe::client_inference::{load_inference_setup_state, InferenceBackendView};
use gents_protocol::operations::eval::{
    EvalBatchLaunchRequest, EvalCancelRequest, EvalCaseCheckDetail, EvalCaseDetailResponse,
    EvalCaseSeedDetail, EvalCaseStageDetail, EvalCatalogCasePreview, EvalCatalogDefinitionSummary,
    EvalCatalogResponse, EvalDivergenceWire, EvalExecutionClass, EvalLaunchRequest,
    EvalOperationError, EvalProfileOption, EvalRunCellSummary, EvalRunDetailResponse,
    EvalRunListItem, EvalRunStatus, EvalRunsListResponse, EvalSlotCountsWire, EvalSplitCount,
    EvalStagePreview, EvalTrialDetailResponse, EvalTrialVerdictWire,
};
use gents_store::collection::Collection;
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;
use gents_store::identity::NodeIdentity;

use crate::eval_supervisor::{
    definition_cluster_nodes, eval_host_action_decision, EvalHostActionDecision,
};
use crate::http::private_reader::{authorize_private_reader, private};
use crate::http::router::RuntimeHttpState;

const EVAL_STREAM_LIFETIME: Duration = Duration::from_secs(300);
const EVAL_STREAM_POLL_INTERVAL: Duration = Duration::from_millis(500);
const STAGE_PREVIEW_MAX_CHARS: usize = 160;

struct AuthorizedEvalContext {
    runtime: gents::Gents,
    reader_access: ConfigAccess,
}

async fn authorize_eval_request(
    state: &RuntimeHttpState,
    identity: &ExtractIdentity,
    headers: &HeaderMap,
    requested_node_did: Option<&str>,
    allow_host_bash: bool,
) -> Result<AuthorizedEvalContext, Box<Response>> {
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
            return Err(reader_auth.err().unwrap_or_else(|| {
                Box::new(error_response(EvalOperationError::Unauthorized(
                    "Runtime operator authorization is required.".to_owned(),
                )))
            }));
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
    let member = identity.did().ok_or_else(|| {
        Box::new(error_response(EvalOperationError::Unauthorized(
            "Runtime operator authorization is required.".to_owned(),
        )))
    })?;
    let authorization =
        gents_store::config_client::client_authentication::ClientAuthorization::from_http(
            identity, headers,
        )
        .map_err(|_| {
            Box::new(error_response(EvalOperationError::Unauthorized(
                "The client authorization is unavailable.".to_owned(),
            )))
        })?;
    let reader_access = ConfigAccess::local_as(runtime.observation_node().clone(), member.clone())
        .with_client_authorization(authorization)
        .map_err(|_| {
            Box::new(error_response(EvalOperationError::Unauthorized(
                "The client authorization does not match this request.".to_owned(),
            )))
        })?;
    Ok(AuthorizedEvalContext {
        runtime,
        reader_access,
    })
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
    let ctx = match authorize_eval_request(&state, &identity, &headers, None, false).await {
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
    let ctx = match authorize_eval_request(&state, &identity, &headers, None, false).await {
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
    let ctx = match authorize_eval_request(
        &state,
        &identity,
        &headers,
        Some(request.node_did.as_str()),
        request.allow_host_bash,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(refused) => return *refused,
    };
    let (node_access, node_identity) = match node_local_access(&state, &ctx.runtime) {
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
    let ctx =
        match authorize_eval_request(&state, &identity, &headers, mismatched_node, any_host_bash)
            .await
        {
            Ok(ctx) => ctx,
            Err(refused) => return *refused,
        };
    let (node_access, node_identity) = match node_local_access(&state, &ctx.runtime) {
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
    let ctx = match authorize_eval_request(
        &state,
        &identity,
        &headers,
        Some(request.node_did.as_str()),
        false,
    )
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
    let ctx = match authorize_eval_request(&state, &identity, &headers, None, false).await {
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
    let ctx = match authorize_eval_request(&state, &identity, &headers, None, false).await {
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

pub async fn run_stream_handler(
    State(state): State<RuntimeHttpState>,
    identity: ExtractIdentity,
    headers: HeaderMap,
    AxumPath(run_id): AxumPath<String>,
) -> Response {
    let ctx = match authorize_eval_request(&state, &identity, &headers, None, false).await {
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
    let initial_json = match serde_json::to_string(&initial) {
        Ok(json) => json,
        Err(error) => {
            tracing::warn!(%error, "encoding initial eval stream snapshot failed");
            return error_response(EvalOperationError::Internal(
                "failed to encode eval stream snapshot".to_owned(),
            ));
        }
    };
    let deadline = std::time::Instant::now() + EVAL_STREAM_LIFETIME;
    let subscriber = state.eval_supervisor.subscribe(&run_id);
    let supervisor = Arc::clone(&state.eval_supervisor);
    let reader_access = ctx.reader_access;
    let node_did = state.node_did.clone();
    let initial_sent = initial_json.clone();

    let updates = stream::unfold(
        (
            reader_access,
            node_did,
            runs_dir,
            supervisor,
            run_id,
            subscriber,
            permit,
            initial_sent,
            !initial_active,
            false,
            deadline,
        ),
        |(
            reader_access,
            node_did,
            runs_dir,
            supervisor,
            run_id,
            mut subscriber,
            permit,
            mut last_sent,
            mut completed_once,
            finished,
            deadline,
        )| async move {
            if finished {
                return None;
            }
            if completed_once {
                let complete = Event::default().event("complete").data("{}");
                return Some((
                    Ok::<_, Infallible>(complete),
                    (
                        reader_access,
                        node_did,
                        runs_dir,
                        supervisor,
                        run_id,
                        subscriber,
                        permit,
                        last_sent,
                        true,
                        true,
                        deadline,
                    ),
                ));
            }
            loop {
                let now = std::time::Instant::now();
                if now >= deadline {
                    let timeout_event = Event::default()
                        .event("timeout")
                        .data(r#"{"reason":"stream_lifetime_expired"}"#);
                    return Some((
                        Ok::<_, Infallible>(timeout_event),
                        (
                            reader_access,
                            node_did,
                            runs_dir,
                            supervisor,
                            run_id,
                            subscriber,
                            permit,
                            last_sent,
                            true,
                            true,
                            deadline,
                        ),
                    ));
                }
                let wait = EVAL_STREAM_POLL_INTERVAL.min(deadline.saturating_duration_since(now));
                match &mut subscriber {
                    Some(rx) => {
                        let _ = nuclei::time::timeout(wait, rx.changed()).await;
                    }
                    None => {
                        nuclei::time::sleep(wait).await;
                    }
                }
                match load_run_detail(&reader_access, &node_did, &runs_dir, &supervisor, &run_id)
                    .await
                {
                    Ok(detail) => {
                        let still_active = detail.active;
                        let payload =
                            serde_json::to_string(&detail).unwrap_or_else(|_| "{}".into());
                        if !still_active {
                            completed_once = true;
                            last_sent = payload.clone();
                            return Some((
                                Ok::<_, Infallible>(
                                    Event::default().event("snapshot").data(payload),
                                ),
                                (
                                    reader_access,
                                    node_did,
                                    runs_dir,
                                    supervisor,
                                    run_id,
                                    subscriber,
                                    permit,
                                    last_sent,
                                    completed_once,
                                    false,
                                    deadline,
                                ),
                            ));
                        }
                        if payload != last_sent {
                            last_sent = payload.clone();
                            return Some((
                                Ok::<_, Infallible>(
                                    Event::default().event("snapshot").data(payload),
                                ),
                                (
                                    reader_access,
                                    node_did,
                                    runs_dir,
                                    supervisor,
                                    run_id,
                                    subscriber,
                                    permit,
                                    last_sent,
                                    false,
                                    false,
                                    deadline,
                                ),
                            ));
                        }
                    }
                    Err(error) => {
                        let payload =
                            serde_json::to_string(&error.body()).unwrap_or_else(|_| "{}".into());
                        return Some((
                            Ok::<_, Infallible>(Event::default().event("error").data(payload)),
                            (
                                reader_access,
                                node_did,
                                runs_dir,
                                supervisor,
                                run_id,
                                subscriber,
                                permit,
                                last_sent,
                                true,
                                true,
                                deadline,
                            ),
                        ));
                    }
                }
            }
        },
    );

    let stream = stream::once(async move {
        Ok::<_, Infallible>(Event::default().event("snapshot").data(initial_json))
    })
    .chain(updates);

    private(Sse::new(stream).into_response())
}

pub async fn trial_detail_handler(
    State(state): State<RuntimeHttpState>,
    identity: ExtractIdentity,
    headers: HeaderMap,
    AxumPath((run_id, trial_id)): AxumPath<(String, String)>,
) -> Response {
    let ctx = match authorize_eval_request(&state, &identity, &headers, None, false).await {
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

async fn load_definition(
    access: &ConfigAccess,
    node_did: &str,
    definition_id: &str,
) -> Result<EvalDefinition, EvalOperationError> {
    let found = access
        .transact_readonly("eval.http.load_definition", |txn| {
            Box::pin(async move {
                gents_documents::read_desired_state_document_in_txn(
                    txn,
                    Collection::EvalDefinition,
                    node_did,
                    definition_id,
                )
                .await
            })
        })
        .await
        .map_err(|error| {
            tracing::warn!(error = %format!("{error:#}"), "loading eval definition failed");
            EvalOperationError::Internal("failed to load eval definition".to_owned())
        })?;
    let Some(value) = found else {
        return Err(EvalOperationError::NotFound(format!(
            "no eval definition {definition_id:?} on {node_did}"
        )));
    };
    serde_json::from_value(value).map_err(|error| {
        tracing::warn!(%error, definition_id, "decoding eval definition failed");
        EvalOperationError::Internal("stored eval definition is invalid".to_owned())
    })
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
    accounts
        .iter()
        .filter(|account| {
            account.enabled
                && provider_filter.is_some_and(|provider| account.provider == provider)
                && (backend.auth_kind.as_deref() != Some("node_oauth")
                    || backend.account_ref.is_none()
                    || account.account_ref == backend.account_ref)
        })
        .count() as u32
}

fn summarize_definition(definition: &EvalDefinition) -> EvalCatalogDefinitionSummary {
    let mut split_counts: BTreeMap<&'static str, u32> = BTreeMap::new();
    let mut visible_cases = Vec::new();
    let mut held_out_case_count = 0u32;
    let mut any_isolated = false;

    for case in &definition.cases {
        let split_name = split_name(case.split);
        *split_counts.entry(split_name).or_insert(0) += 1;
        if case.split == EvalSplit::HeldOut {
            held_out_case_count += 1;
            continue;
        }
        let (execution_class, execution_class_reason) = classify_case_execution(definition, case);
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
    let (execution_class, execution_class_reason) = classify_case_execution(&definition, case);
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

    Ok(EvalCaseDetailResponse {
        definition_id: definition.definition_id,
        definition_title: definition.title,
        case_id: case.case_id.clone(),
        split: split_name(case.split).to_owned(),
        reducer: reducer_name(case.reducer).to_owned(),
        execution_class,
        execution_class_reason,
        tags: definition.tags,
        goal: case.goal.clone(),
        stages,
    })
}

async fn build_runs_list(
    access: &ConfigAccess,
    node_did: &str,
    runs_dir: &Path,
    supervisor: &crate::eval_supervisor::EvalRunSupervisor,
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
        let runtime_state = supervisor.run_state(&record.run_id);
        let report = load_report_among(access, node_did, runs_dir, record, &peers)
            .await
            .ok();
        let disk_dir = run_dir(runs_dir, &record.run_id).ok();
        let (disk_divergences, cancel_marker_present) = match disk_dir {
            Some(dir) => {
                nuclei::task::spawn_blocking(move || {
                    let div = read_divergences(&dir);
                    let cancelled = dir.join(CANCEL_MARKER).exists();
                    (div, cancelled)
                })
                .await
            }
            None => (None, false),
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
        let status = derive_run_status(
            record,
            report.as_ref(),
            &runtime_state,
            cancel_marker_present,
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
            active: runtime_state.active,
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
    supervisor: &crate::eval_supervisor::EvalRunSupervisor,
    run_id: &str,
) -> Result<EvalRunDetailResponse, EvalOperationError> {
    let dir = run_dir(runs_dir, run_id)
        .map_err(|error| EvalOperationError::InvalidRequest(format!("{error:#}")))?;
    let runtime_state = supervisor.run_state(run_id);
    let record = load_run(access, node_did, run_id).await.map_err(|error| {
        tracing::warn!(error = %format!("{error:#}"), run_id, "loading eval run failed");
        EvalOperationError::Internal("failed to load eval run".to_owned())
    })?;
    if let Some(ref rec) = record {
        if rec.origin.split == EvalSplit::HeldOut {
            return Err(EvalOperationError::HeldOutRefused {
                definition_id: rec.origin.definition.definition_id.clone(),
                case_id: "*".to_owned(),
            });
        }
    }
    let report = match &record {
        Some(_) => load_report(access, node_did, runs_dir, run_id).await.ok(),
        None => None,
    };
    let dir_for_fs = dir.clone();
    let report_for_view = report.clone();
    let (progress, view, cancel_marker_present) = nuclei::task::spawn_blocking(move || {
        let progress = read_progress(&dir_for_fs);
        let view = match report_for_view {
            Some(report) => Some(run_view(report, &dir_for_fs)),
            None => read_run_view(&dir_for_fs),
        };
        let cancel_marker = dir_for_fs.join(CANCEL_MARKER).exists();
        (progress, view, cancel_marker)
    })
    .await;

    if record.is_none() && view.is_none() && progress.is_none() && !runtime_state.active {
        return Err(EvalOperationError::NotFound(format!(
            "no eval run {run_id:?} on {node_did}"
        )));
    }

    let status = match &record {
        Some(record) => derive_run_status(
            record,
            report.as_ref(),
            &runtime_state,
            cancel_marker_present,
        ),
        None if runtime_state.active => EvalRunStatus::Running,
        None => runtime_state.status.unwrap_or(EvalRunStatus::Failed),
    };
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
        active: runtime_state.active,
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
    if let Some(record) = load_run(access, node_did, run_id).await.map_err(|error| {
        tracing::warn!(error = %format!("{error:#}"), run_id, "loading eval run for trial detail failed");
        EvalOperationError::Internal("failed to load eval run".to_owned())
    })? {
        if record.origin.split == EvalSplit::HeldOut {
            return Err(EvalOperationError::HeldOutRefused {
                definition_id: record.origin.definition.definition_id,
                case_id: "*".to_owned(),
            });
        }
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
    let all_verdicts = load_verdicts(access, node_did, run_id)
        .await
        .map_err(|error| {
            tracing::warn!(error = %format!("{error:#}"), run_id, "loading eval verdicts failed");
            EvalOperationError::Internal("failed to load eval verdicts".to_owned())
        })?;
    let trial_verdicts: Vec<_> = all_verdicts
        .into_iter()
        .filter(|verdict| verdict.trial_id == trial_id)
        .collect();

    let mut outcome_kind = None;
    let mut score_sum = 0u64;
    let mut weight_sum = 0u64;
    let verdicts: Vec<EvalTrialVerdictWire> = trial_verdicts
        .iter()
        .map(|verdict| {
            if verdict.tier == EvalTier::Acceptance {
                if let Some(score) = verdict.score_bp {
                    score_sum += score as u64 * verdict.weight as u64;
                    weight_sum += verdict.weight as u64;
                }
                if outcome_kind.is_none() || verdict.kind != OutcomeKind::Passed {
                    outcome_kind = Some(verdict.kind.as_str().to_owned());
                }
            }
            EvalTrialVerdictWire {
                verdict_id: verdict.verdict_id.clone(),
                stage_id: verdict.stage_id.clone(),
                check: verdict.check.clone(),
                tier: tier_name(verdict.tier).to_owned(),
                weight: verdict.weight,
                kind: verdict.kind.as_str().to_owned(),
                score_bp: verdict.score_bp,
                detail: verdict_detail(&verdict.raw),
                provider_reason: verdict
                    .provider_reason
                    .map(|reason: ProviderReason| reason.as_str().to_owned()),
            }
        })
        .collect();

    let score_bp = (weight_sum > 0).then(|| (score_sum / weight_sum) as u32);
    let trial_dir: PathBuf = dir.join("trials").join(trial_id);
    let evidence_record =
        nuclei::task::spawn_blocking(move || read_evidence_record(&trial_dir)).await;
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
    let transcript = if locator.home_hint.is_some() {
        match inspect_retained_requests(edge, runs_dir, &locator, evaluator).await {
            Ok(requests) => requests
                .into_iter()
                .filter_map(|req| serde_json::to_value(req).ok())
                .collect(),
            Err(error) => {
                tracing::debug!(
                    run_id,
                    trial_id,
                    error = %format!("{error:#}"),
                    "retained trial transcript unavailable"
                );
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };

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
        trial_home,
    })
}

fn classify_case_execution(
    definition: &EvalDefinition,
    case: &EvalCase,
) -> (EvalExecutionClass, Option<String>) {
    if let Some(nodes) = definition_cluster_nodes(definition) {
        return (
            EvalExecutionClass::MultiNode { nodes },
            Some(format!("multi-node cluster ({nodes} nodes)")),
        );
    }
    match classify_case(definition, case, &EligibilityContext::default()) {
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
    let mut headline_sum = 0u64;
    let mut headline_count = 0u64;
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
        if let Some(bp) = cell.headline_bp {
            headline_sum += bp as u64;
            headline_count += 1;
        }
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
            cached_input_tokens: None,
        });
    }

    let headline_bp = (headline_count > 0).then(|| (headline_sum / headline_count) as u32);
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
            cached_input_tokens: None,
        })
        .collect();
    (slots, None, cells)
}

fn derive_run_status(
    record: &RunRecord,
    report: Option<&EvalReport>,
    runtime_state: &crate::eval_supervisor::RunRuntimeState,
    cancel_marker_present: bool,
) -> EvalRunStatus {
    if record.invalidated.is_some() {
        return EvalRunStatus::Invalidated;
    }
    if runtime_state.active {
        return EvalRunStatus::Running;
    }
    if let Some(status) = runtime_state.status {
        return status;
    }
    if let Some(report) = report {
        let open: u32 = report
            .cells
            .iter()
            .map(|c| c.counts.planned + c.counts.abandoned)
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

fn truncate_preview(prompt: &str) -> String {
    let collapsed = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let preview: String = chars.by_ref().take(STAGE_PREVIEW_MAX_CHARS).collect();
    if chars.next().is_some() {
        format!("{preview}…")
    } else {
        preview
    }
}
