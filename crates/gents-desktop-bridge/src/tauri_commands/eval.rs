//! Thin-client Tauri commands proxying Gents Desktop to the active connected
//! node's `/eval/*` HTTP + SSE routes (`gents-host::http::eval`).
//!
//! Trusted Desktop shell views (such as native eval trial tabs) pass
//! `pageContext: null`. Calls originating from a sandboxed UX page pass
//! `pageContext` and are gated by Lean `PluginJob.pageCapabilityAllowed` and
//! `PluginJob.pageEvalMutationAllowed` against the node's live `Page` document.

use std::collections::BTreeSet;

use gents_documents::{
    page_capability_allowed, page_eval_mutation_allowed, ux_page, PageDocument,
    PAGE_CAPABILITY_EVAL,
};
use gents_protocol::operations::eval::{
    EvalBatchLaunchReceipt, EvalBatchLaunchRequest, EvalCancelReceipt, EvalCancelRequest,
    EvalCaseDetailResponse, EvalCatalogResponse, EvalLaunchReceipt, EvalLaunchRequest,
    EvalRunDetailResponse, EvalRunsListResponse, EvalTrialDetailResponse,
};
use gents_store::client_error::{BridgeError, BridgeErrorCode};
use gents_store::config_client::GraphqlEndpoint;
use serde::{Deserialize, Serialize};
use tauri::State;

use super::ux_plugins::{
    acquire, acquire_failed, check_window_node, check_window_scope, operator_access,
};
use crate::eval_client::{self, EvalRunWatchEvent};
use crate::state::DesktopAppState;
use crate::ux_watch::can_start;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct EvalPageGateContext {
    /// The runtime listing of the calling page (`page/<page_id>`).
    pub ux: String,
    /// Whether the trusted Desktop shell observed an active user gesture.
    #[serde(default)]
    pub user_gesture: bool,
    /// Whether the trusted Desktop shell obtained explicit operator confirmation
    /// before spending `node_oauth` credentials.
    #[serde(default)]
    pub confirmed_oauth: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct EvalCatalogBridgeRequest {
    pub node_did: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub page_context: Option<EvalPageGateContext>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct EvalCaseDetailBridgeRequest {
    pub node_did: String,
    pub definition_id: String,
    pub case_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub page_context: Option<EvalPageGateContext>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct EvalLaunchBridgeRequest {
    pub node_did: String,
    pub payload: EvalLaunchRequest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub page_context: Option<EvalPageGateContext>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct EvalBatchLaunchBridgeRequest {
    pub node_did: String,
    pub payload: EvalBatchLaunchRequest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub page_context: Option<EvalPageGateContext>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct EvalCancelBridgeRequest {
    pub node_did: String,
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub page_context: Option<EvalPageGateContext>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct EvalRunsListBridgeRequest {
    pub node_did: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub page_context: Option<EvalPageGateContext>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct EvalRunDetailBridgeRequest {
    pub node_did: String,
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub page_context: Option<EvalPageGateContext>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct EvalTrialDetailBridgeRequest {
    pub node_did: String,
    pub run_id: String,
    pub trial_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub page_context: Option<EvalPageGateContext>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct EvalRunWatchBridgeRequest {
    pub node_did: String,
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub page_context: Option<EvalPageGateContext>,
}

/// Only the trusted main shell window may call eval bridge commands without a
/// `pageContext`. Detached plugin windows (`gents-plugin-*` or any non-main
/// window) must always supply `pageContext` so Lean page gates apply.
pub(crate) fn require_page_context_for_window<'a>(
    window_label: &str,
    page_context: Option<&'a EvalPageGateContext>,
) -> Result<Option<&'a EvalPageGateContext>, BridgeError> {
    if page_context.is_none() && window_label != "main" {
        return Err(BridgeError::new(
            BridgeErrorCode::PermissionDenied,
            "eval bridge calls from non-main windows require pageContext",
        ));
    }
    Ok(page_context)
}

/// Real production owner enforcing Lean `PluginJob.pageCapabilityAllowed`.
pub(crate) fn evaluate_page_eval_read(declared: bool, enabled: bool) -> Result<(), BridgeError> {
    if page_capability_allowed(declared, enabled) {
        return Ok(());
    }
    let reason = if !declared {
        "this page does not declare the \"eval\" capability"
    } else {
        "this page is disabled on its node"
    };
    Err(BridgeError::new(BridgeErrorCode::PermissionDenied, reason))
}

/// Real production owner enforcing Lean `PluginJob.pageEvalMutationAllowed`.
pub(crate) fn evaluate_page_eval_mutation(
    declared: bool,
    enabled: bool,
    user_gesture: bool,
    confirmed_oauth: bool,
    uses_node_oauth: bool,
) -> Result<(), BridgeError> {
    if page_eval_mutation_allowed(
        declared,
        enabled,
        user_gesture,
        confirmed_oauth,
        uses_node_oauth,
    ) {
        return Ok(());
    }
    let reason = if !declared {
        "this page does not declare the \"eval\" capability"
    } else if !enabled {
        "this page is disabled on its node"
    } else if !user_gesture {
        "eval mutations from a page require an explicit user gesture"
    } else {
        "launching an eval with node OAuth credentials requires explicit Desktop shell confirmation"
    };
    Err(BridgeError::new(BridgeErrorCode::PermissionDenied, reason))
}

async fn load_page_for_gate(
    state: &DesktopAppState,
    window_label: &str,
    node_did: &str,
    ctx: &EvalPageGateContext,
) -> Result<PageDocument, BridgeError> {
    check_window_scope(state, window_label, &ctx.ux, node_did)?;
    let access = operator_access(state, node_did)?;
    ux_page::find(&access, node_did, &ctx.ux)
        .await
        .map_err(|error| {
            BridgeError::new(
                BridgeErrorCode::PermissionDenied,
                format!("resolving page capabilities for {}: {error:#}", ctx.ux),
            )
        })
}

async fn enforce_page_read_gate(
    state: &DesktopAppState,
    window_label: &str,
    node_did: &str,
    page_context: Option<&EvalPageGateContext>,
) -> Result<(), BridgeError> {
    let Some(ctx) = require_page_context_for_window(window_label, page_context)? else {
        return check_window_node(state, window_label, node_did);
    };
    let page = load_page_for_gate(state, window_label, node_did, ctx).await?;
    evaluate_page_eval_read(page.has_capability(PAGE_CAPABILITY_EVAL), page.enabled)
}

struct PageMutationGate<'a> {
    window_label: &'a str,
    node_did: &'a str,
    client: &'a net::http::Client,
    endpoint: &'a GraphqlEndpoint,
    page_context: Option<&'a EvalPageGateContext>,
    profile_ids: &'a [&'a str],
    allow_node_oauth: bool,
}

async fn enforce_page_mutation_gate(
    state: &DesktopAppState,
    gate: PageMutationGate<'_>,
) -> Result<(), BridgeError> {
    let Some(ctx) = require_page_context_for_window(gate.window_label, gate.page_context)? else {
        return check_window_node(state, gate.window_label, gate.node_did);
    };
    let page = load_page_for_gate(state, gate.window_label, gate.node_did, ctx).await?;
    let declared = page.has_capability(PAGE_CAPABILITY_EVAL);
    let enabled = page.enabled;
    // Fail fast before fetching catalog if capability/enabled/gesture already fail.
    evaluate_page_eval_mutation(
        declared,
        enabled,
        ctx.user_gesture,
        ctx.confirmed_oauth,
        false,
    )?;
    let mut uses_node_oauth = gate.allow_node_oauth;
    if !uses_node_oauth && !gate.profile_ids.is_empty() {
        let catalog = eval_client::fetch_catalog(gate.client, gate.endpoint)
            .await
            .map_err(eval_client::EvalClientError::into_bridge_error)?;
        let wanted: BTreeSet<&str> = gate.profile_ids.iter().copied().collect();
        uses_node_oauth = catalog
            .profiles
            .iter()
            .any(|profile| wanted.contains(profile.profile_id.as_str()) && profile.uses_node_oauth);
    }
    evaluate_page_eval_mutation(
        declared,
        enabled,
        ctx.user_gesture,
        ctx.confirmed_oauth,
        uses_node_oauth,
    )
}

#[tauri::command]
pub async fn desktop_eval_catalog<R>(
    window: tauri::WebviewWindow<R>,
    request: EvalCatalogBridgeRequest,
    state: State<'_, DesktopAppState>,
) -> Result<EvalCatalogResponse, BridgeError>
where
    R: tauri::Runtime,
{
    enforce_page_read_gate(
        &state,
        window.label(),
        &request.node_did,
        request.page_context.as_ref(),
    )
    .await?;
    let client = state
        .eval_http_client()
        .map_err(eval_client::EvalClientError::into_bridge_error)?;
    let endpoint = acquire(&state, &request.node_did).map_err(acquire_failed)?;
    eval_client::fetch_catalog(&client, &endpoint)
        .await
        .map_err(eval_client::EvalClientError::into_bridge_error)
}

#[tauri::command]
pub async fn desktop_eval_case_detail<R>(
    window: tauri::WebviewWindow<R>,
    request: EvalCaseDetailBridgeRequest,
    state: State<'_, DesktopAppState>,
) -> Result<EvalCaseDetailResponse, BridgeError>
where
    R: tauri::Runtime,
{
    enforce_page_read_gate(
        &state,
        window.label(),
        &request.node_did,
        request.page_context.as_ref(),
    )
    .await?;
    let client = state
        .eval_http_client()
        .map_err(eval_client::EvalClientError::into_bridge_error)?;
    let endpoint = acquire(&state, &request.node_did).map_err(acquire_failed)?;
    eval_client::fetch_case_detail(&client, &endpoint, &request.definition_id, &request.case_id)
        .await
        .map_err(eval_client::EvalClientError::into_bridge_error)
}

#[tauri::command]
pub async fn desktop_eval_launch<R>(
    window: tauri::WebviewWindow<R>,
    request: EvalLaunchBridgeRequest,
    state: State<'_, DesktopAppState>,
) -> Result<EvalLaunchReceipt, BridgeError>
where
    R: tauri::Runtime,
{
    if request.payload.node_did != request.node_did {
        return Err(BridgeError::new(
            BridgeErrorCode::InvalidArgument,
            "eval launch node_did must match the target node",
        ));
    }
    let client = state
        .eval_http_client()
        .map_err(eval_client::EvalClientError::into_bridge_error)?;
    let endpoint = acquire(&state, &request.node_did).map_err(acquire_failed)?;
    let profile_ids: Vec<&str> = request
        .payload
        .cells
        .iter()
        .map(|cell| cell.inference_profile_id.as_str())
        .collect();
    enforce_page_mutation_gate(
        &state,
        PageMutationGate {
            window_label: window.label(),
            node_did: &request.node_did,
            client: &client,
            endpoint: &endpoint,
            page_context: request.page_context.as_ref(),
            profile_ids: &profile_ids,
            allow_node_oauth: request.payload.allow_node_oauth,
        },
    )
    .await?;
    eval_client::launch_eval(&client, &endpoint, &request.payload)
        .await
        .map_err(eval_client::EvalClientError::into_bridge_error)
}

#[tauri::command]
pub async fn desktop_eval_launch_batch<R>(
    window: tauri::WebviewWindow<R>,
    request: EvalBatchLaunchBridgeRequest,
    state: State<'_, DesktopAppState>,
) -> Result<EvalBatchLaunchReceipt, BridgeError>
where
    R: tauri::Runtime,
{
    if request
        .payload
        .runs
        .iter()
        .any(|run| run.node_did != request.node_did)
    {
        return Err(BridgeError::new(
            BridgeErrorCode::InvalidArgument,
            "every run in an eval batch launch must match the target node",
        ));
    }
    let client = state
        .eval_http_client()
        .map_err(eval_client::EvalClientError::into_bridge_error)?;
    let endpoint = acquire(&state, &request.node_did).map_err(acquire_failed)?;
    let profile_ids: Vec<&str> = request
        .payload
        .runs
        .iter()
        .flat_map(|run| run.cells.iter())
        .map(|cell| cell.inference_profile_id.as_str())
        .collect();
    let any_allow_oauth = request.payload.runs.iter().any(|run| run.allow_node_oauth);
    enforce_page_mutation_gate(
        &state,
        PageMutationGate {
            window_label: window.label(),
            node_did: &request.node_did,
            client: &client,
            endpoint: &endpoint,
            page_context: request.page_context.as_ref(),
            profile_ids: &profile_ids,
            allow_node_oauth: any_allow_oauth,
        },
    )
    .await?;
    eval_client::launch_eval_batch(&client, &endpoint, &request.payload)
        .await
        .map_err(eval_client::EvalClientError::into_bridge_error)
}

#[tauri::command]
pub async fn desktop_eval_cancel<R>(
    window: tauri::WebviewWindow<R>,
    request: EvalCancelBridgeRequest,
    state: State<'_, DesktopAppState>,
) -> Result<EvalCancelReceipt, BridgeError>
where
    R: tauri::Runtime,
{
    let client = state
        .eval_http_client()
        .map_err(eval_client::EvalClientError::into_bridge_error)?;
    let endpoint = acquire(&state, &request.node_did).map_err(acquire_failed)?;
    enforce_page_mutation_gate(
        &state,
        PageMutationGate {
            window_label: window.label(),
            node_did: &request.node_did,
            client: &client,
            endpoint: &endpoint,
            page_context: request.page_context.as_ref(),
            profile_ids: &[],
            allow_node_oauth: false,
        },
    )
    .await?;
    eval_client::cancel_eval(
        &client,
        &endpoint,
        &EvalCancelRequest {
            node_did: request.node_did,
            run_id: request.run_id,
        },
    )
    .await
    .map_err(eval_client::EvalClientError::into_bridge_error)
}

#[tauri::command]
pub async fn desktop_eval_runs_list<R>(
    window: tauri::WebviewWindow<R>,
    request: EvalRunsListBridgeRequest,
    state: State<'_, DesktopAppState>,
) -> Result<EvalRunsListResponse, BridgeError>
where
    R: tauri::Runtime,
{
    enforce_page_read_gate(
        &state,
        window.label(),
        &request.node_did,
        request.page_context.as_ref(),
    )
    .await?;
    let client = state
        .eval_http_client()
        .map_err(eval_client::EvalClientError::into_bridge_error)?;
    let endpoint = acquire(&state, &request.node_did).map_err(acquire_failed)?;
    eval_client::fetch_runs_list(&client, &endpoint)
        .await
        .map_err(eval_client::EvalClientError::into_bridge_error)
}

#[tauri::command]
pub async fn desktop_eval_run_detail<R>(
    window: tauri::WebviewWindow<R>,
    request: EvalRunDetailBridgeRequest,
    state: State<'_, DesktopAppState>,
) -> Result<EvalRunDetailResponse, BridgeError>
where
    R: tauri::Runtime,
{
    enforce_page_read_gate(
        &state,
        window.label(),
        &request.node_did,
        request.page_context.as_ref(),
    )
    .await?;
    let client = state
        .eval_http_client()
        .map_err(eval_client::EvalClientError::into_bridge_error)?;
    let endpoint = acquire(&state, &request.node_did).map_err(acquire_failed)?;
    eval_client::fetch_run_detail(&client, &endpoint, &request.run_id)
        .await
        .map_err(eval_client::EvalClientError::into_bridge_error)
}

#[tauri::command]
pub async fn desktop_eval_trial_detail<R>(
    window: tauri::WebviewWindow<R>,
    request: EvalTrialDetailBridgeRequest,
    state: State<'_, DesktopAppState>,
) -> Result<EvalTrialDetailResponse, BridgeError>
where
    R: tauri::Runtime,
{
    enforce_page_read_gate(
        &state,
        window.label(),
        &request.node_did,
        request.page_context.as_ref(),
    )
    .await?;
    let client = state
        .eval_http_client()
        .map_err(eval_client::EvalClientError::into_bridge_error)?;
    let endpoint = acquire(&state, &request.node_did).map_err(acquire_failed)?;
    eval_client::fetch_trial_detail(&client, &endpoint, &request.run_id, &request.trial_id)
        .await
        .map_err(eval_client::EvalClientError::into_bridge_error)
}

#[tauri::command]
pub async fn desktop_eval_run_watch<R>(
    window: tauri::WebviewWindow<R>,
    state: State<'_, DesktopAppState>,
    request: EvalRunWatchBridgeRequest,
    channel: tauri::ipc::Channel<EvalRunWatchEvent>,
) -> Result<String, BridgeError>
where
    R: tauri::Runtime,
{
    enforce_page_read_gate(
        &state,
        window.label(),
        &request.node_did,
        request.page_context.as_ref(),
    )
    .await?;
    let client = state
        .eval_http_client()
        .map_err(eval_client::EvalClientError::into_bridge_error)?;
    acquire(&state, &request.node_did).map_err(acquire_failed)?;
    let id = uuid::Uuid::new_v4().to_string();
    let label = window.label().to_owned();
    let registry = state.ux_watches.clone();
    let cancel = {
        let bridge = state.bridge.lock().expect("desktop bridge lock poisoned");
        if !can_start(
            bridge.has_window(&label),
            bridge.window_selects_node(&label, &request.node_did),
        ) {
            return Err(BridgeError::new(
                BridgeErrorCode::InvalidArgument,
                "the selected node changed",
            ));
        }
        registry
            .insert(&label, &id)
            .map_err(|error| BridgeError::untyped(format!("{error:#}")))?
    };
    let app = tauri::Manager::app_handle(&window).clone();
    let task_id = id.clone();
    let node_did = request.node_did;
    let run_id = request.run_id;
    let page_context = request.page_context;
    tauri::async_runtime::spawn(async move {
        let acquire_fn = || acquire(&tauri::Manager::state(&app), &node_did);
        let revalidate_fn = || {
            let app = app.clone();
            let label = label.clone();
            let node_did = node_did.clone();
            let page_context = page_context.clone();
            async move {
                enforce_page_read_gate(
                    &tauri::Manager::state(&app),
                    &label,
                    &node_did,
                    page_context.as_ref(),
                )
                .await
            }
        };
        let deliver = |event: EvalRunWatchEvent| {
            registry.deliver(&label, &task_id, || channel.send(event).is_ok())
        };
        eval_client::watch_run_stream(client, acquire_fn, revalidate_fn, &run_id, deliver, &cancel)
            .await;
        registry.cancel(&label, &task_id);
    });
    Ok(id)
}

#[tauri::command]
pub fn desktop_eval_run_unwatch<R>(
    window: tauri::WebviewWindow<R>,
    state: State<'_, DesktopAppState>,
    id: String,
) where
    R: tauri::Runtime,
{
    state.ux_watches.cancel(window.label(), &id);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_capability_and_eval_mutation_gate_match_lean() {
        gents_lean_vocab::families::plugin_job_page_capability_allowed::replay(|input| {
            evaluate_page_eval_read(input.declared, input.enabled).is_ok()
        });
        gents_lean_vocab::families::plugin_job_page_eval_mutation_allowed::replay(|input| {
            evaluate_page_eval_mutation(
                input.declared,
                input.enabled,
                input.user_gesture,
                input.confirmed_oauth,
                input.uses_node_oauth,
            )
            .is_ok()
        });
    }

    #[test]
    fn non_main_windows_cannot_omit_page_context() {
        let err = require_page_context_for_window("gents-plugin-62656e6368", None).unwrap_err();
        assert_eq!(err.code, BridgeErrorCode::PermissionDenied);
        assert!(require_page_context_for_window("main", None)
            .unwrap()
            .is_none());
        let ctx = EvalPageGateContext {
            ux: "page/bench".to_owned(),
            user_gesture: true,
            confirmed_oauth: false,
        };
        assert!(
            require_page_context_for_window("gents-plugin-62656e6368", Some(&ctx))
                .unwrap()
                .is_some()
        );
    }
}
