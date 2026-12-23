use gents_protocol::desktop_op::DesktopOpRequest;
use gents_protocol::operations::pack::EditedDocuments;
use gents_store::client_error::{BridgeError, BridgeErrorCode};
use serde::Deserialize;
use serde_json::Value;
use tauri::{AppHandle, Runtime, State};

use super::desktop_op;
use crate::state::{current_core, DesktopAppState};
use crate::types::*;

pub(super) fn home(state: &DesktopAppState) -> Result<std::path::PathBuf, BridgeError> {
    state.policy.node_home.clone().ok_or_else(|| {
        BridgeError::new(
            BridgeErrorCode::Unsupported,
            "packs install into a local Node; start one first",
        )
    })
}

fn failed(error: anyhow::Error) -> BridgeError {
    BridgeError::untyped(format!("{error:#}"))
}

pub(super) fn local_home_node_did(home: &std::path::Path) -> anyhow::Result<String> {
    let config = gents_service::home_state::read_init_config(home)?
        .ok_or_else(|| anyhow::anyhow!("the local node home is not initialized"))?;
    let node_did = config.node_did.trim();
    anyhow::ensure!(!node_did.is_empty(), "the local node home has no identity");
    Ok(node_did.to_owned())
}

#[tauri::command]
pub async fn desktop_pack_installed<R>(
    app: AppHandle<R>,
    node_did: Option<String>,
    registry: Option<String>,
    state: State<'_, DesktopAppState>,
) -> Result<InstalledPacksView, BridgeError>
where
    R: Runtime,
{
    if let Some(node_did) = node_did {
        let core = current_core(&state).ok_or_else(|| {
            BridgeError::new(
                BridgeErrorCode::ClientNotRunning,
                "the desktop client is not started",
            )
        })?;
        let access = core.operator_access(&node_did).map_err(failed)?;
        let node_installed =
            gents_documents::views::packs::list_installed_packs(&access, &node_did)
                .await
                .map_err(failed)?;
        return desktop_op::run(
            &app,
            &state,
            DesktopOpRequest::PackInstalled {
                home: None,
                node_installed: Some(node_installed),
                registry,
            },
        )
        .await;
    }

    let home = home(&state)?;
    let node_installed = if let Some(core) = current_core(&state) {
        let node_did = local_home_node_did(&home).map_err(failed)?;
        let access = gents_store::config_client::ConfigAccess::Graphql(
            core.local_home_operator_endpoint(&node_did, &home)
                .map_err(|error| failed(error.into()))?,
        );
        Some(
            gents_documents::views::packs::list_installed_packs(&access, &node_did)
                .await
                .map_err(failed)?,
        )
    } else {
        None
    };
    desktop_op::run(
        &app,
        &state,
        DesktopOpRequest::PackInstalled {
            home: Some(home),
            node_installed,
            registry,
        },
    )
    .await
}

#[tauri::command]
pub async fn desktop_pack_search<R>(
    app: AppHandle<R>,
    query: String,
    page: Option<u32>,
    registry: Option<String>,
    state: State<'_, DesktopAppState>,
) -> Result<PackSearchView, BridgeError>
where
    R: Runtime,
{
    let home = state.policy.node_home.clone();
    desktop_op::run(
        &app,
        &state,
        DesktopOpRequest::PackSearch {
            home,
            registry,
            query,
            page: page.unwrap_or(1).max(1),
        },
    )
    .await
}

#[tauri::command]
pub async fn desktop_pack_info<R>(
    app: AppHandle<R>,
    package: String,
    registry: Option<String>,
    state: State<'_, DesktopAppState>,
) -> Result<PackInfoView, BridgeError>
where
    R: Runtime,
{
    let home = state.policy.node_home.clone();
    desktop_op::run(
        &app,
        &state,
        DesktopOpRequest::PackInfo {
            home,
            registry,
            package,
        },
    )
    .await
}

/// The Engineer's core packs as the local node's home has them. A read: it
/// works while the node runs.
#[tauri::command]
pub async fn desktop_default_packs<R>(
    app: AppHandle<R>,
    state: State<'_, DesktopAppState>,
) -> Result<DefaultPacksView, BridgeError>
where
    R: Runtime,
{
    let home = home(&state)?;
    desktop_op::run(&app, &state, DesktopOpRequest::CorePacks { home }).await
}

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DefaultPacksApproveRequest {
    pub packs: Vec<DefaultPackApproval>,
}

/// One core pack to turn on, installing it from the release when the home
/// lacks it.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DefaultPackApproval {
    pub pack: String,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct PackInstallRequest {
    pub package: String,
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub registry: Option<String>,
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(as = "Option<Vec<String>>", optional))]
    pub inference_slots: Vec<String>,
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(as = "Option<EditedDocuments>", optional))]
    pub edited: EditedDocuments,
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(as = "Option<bool>", optional))]
    pub grant_authority: bool,
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(as = "Option<bool>", optional))]
    pub preview: bool,
    /// The content digest the install must have: the one its preview
    /// reported, so what installs is what was reviewed.
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub expect_digest: Option<String>,
    /// The folder access the review showed, as `PACK=AGENT` for each of its
    /// rows: an allowed install lets only these agents into the folder. An
    /// install from a review always sends it, empty when none was shown.
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub root_agents: Option<Vec<String>>,
}

#[tauri::command]
pub async fn desktop_pack_install<R>(
    app: AppHandle<R>,
    request: PackInstallRequest,
    state: State<'_, DesktopAppState>,
) -> Result<PackInstallView, PackInstallError>
where
    R: Runtime,
{
    let home = home(&state).map_err(|error| PackInstallError {
        error: Box::new(error),
        pack_refusal: None,
    })?;
    desktop_op::run_install(
        &app,
        &state,
        DesktopOpRequest::PackInstall {
            home,
            package: request.package,
            registry: request.registry,
            inference_slots: request.inference_slots,
            edited: request.edited,
            grant_authority: request.grant_authority,
            preview: request.preview,
            expect_digest: request.expect_digest,
            root_agents: request.root_agents,
        },
    )
    .await
}

#[tauri::command]
pub async fn desktop_pack_update<R>(
    app: AppHandle<R>,
    package: Option<String>,
    registry: Option<String>,
    edited: Option<EditedDocuments>,
    state: State<'_, DesktopAppState>,
) -> Result<PackUpdateView, PackInstallError>
where
    R: Runtime,
{
    let home = home(&state).map_err(|error| PackInstallError {
        error: Box::new(error),
        pack_refusal: None,
    })?;
    desktop_op::run_install(
        &app,
        &state,
        DesktopOpRequest::PackUpdate {
            home,
            package,
            registry,
            edited: edited.unwrap_or_default(),
        },
    )
    .await
}

#[tauri::command]
pub async fn desktop_pack_remove<R>(
    app: AppHandle<R>,
    package: String,
    edited: Option<EditedDocuments>,
    state: State<'_, DesktopAppState>,
) -> Result<PackRemoveView, PackInstallError>
where
    R: Runtime,
{
    let home = home(&state).map_err(|error| PackInstallError {
        error: Box::new(error),
        pack_refusal: None,
    })?;
    desktop_op::run_install(
        &app,
        &state,
        DesktopOpRequest::PackRemove {
            home,
            package,
            edited: edited.unwrap_or_default(),
        },
    )
    .await
}

#[tauri::command]
pub async fn desktop_pack_login<R>(
    app: AppHandle<R>,
    token: String,
    registry: Option<String>,
    state: State<'_, DesktopAppState>,
) -> Result<PackLoginView, BridgeError>
where
    R: Runtime,
{
    let home = home(&state)?;
    desktop_op::run(
        &app,
        &state,
        DesktopOpRequest::PackLogin {
            home,
            registry,
            token,
        },
    )
    .await
}

#[tauri::command]
pub async fn desktop_pack_logout<R>(
    app: AppHandle<R>,
    registry: Option<String>,
    state: State<'_, DesktopAppState>,
) -> Result<PackLogoutView, BridgeError>
where
    R: Runtime,
{
    let home = home(&state)?;
    desktop_op::run(
        &app,
        &state,
        DesktopOpRequest::PackLogout { home, registry },
    )
    .await
}

#[tauri::command]
pub async fn desktop_pack_whoami<R>(
    app: AppHandle<R>,
    registry: Option<String>,
    state: State<'_, DesktopAppState>,
) -> Result<PackAccountView, BridgeError>
where
    R: Runtime,
{
    let home = home(&state)?;
    desktop_op::run(
        &app,
        &state,
        DesktopOpRequest::PackWhoami { home, registry },
    )
    .await
}

#[tauri::command]
pub async fn desktop_pack_plugin_slots<R>(
    app: AppHandle<R>,
    state: State<'_, DesktopAppState>,
) -> Result<PackPluginSlotsView, BridgeError>
where
    R: Runtime,
{
    let home = home(&state)?;
    desktop_op::run(&app, &state, DesktopOpRequest::PackPluginSlots { home }).await
}

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct PluginBindRequest {
    pub plugin: String,
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub profile: Option<String>,
}

#[tauri::command]
pub async fn desktop_pack_plugin_bind<R>(
    app: AppHandle<R>,
    request: PluginBindRequest,
    state: State<'_, DesktopAppState>,
) -> Result<PackPluginBindingView, BridgeError>
where
    R: Runtime,
{
    let home = home(&state)?;
    desktop_op::run(
        &app,
        &state,
        DesktopOpRequest::PackPluginBind {
            home,
            plugin: request.plugin,
            profile: request.profile,
        },
    )
    .await
}

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct PackWireRequest {
    /// An installed plugin, as `namespace/name`.
    pub plugin: String,
    pub agent: String,
    /// Installed packs whose AgentTargets the agent should reach.
    #[serde(default)]
    pub targets_from: Vec<String>,
    #[serde(default)]
    pub remove: bool,
    /// Report what would be written, writing nothing.
    #[serde(default)]
    pub preview: bool,
}

#[tauri::command]
pub async fn desktop_pack_wire<R>(
    app: AppHandle<R>,
    request: PackWireRequest,
    state: State<'_, DesktopAppState>,
) -> Result<Value, BridgeError>
where
    R: Runtime,
{
    let home = home(&state)?;
    desktop_op::run(
        &app,
        &state,
        DesktopOpRequest::PackWire {
            home,
            plugin: request.plugin,
            agent: request.agent,
            targets_from: request.targets_from,
            remove: request.remove,
            preview: request.preview,
        },
    )
    .await
}

#[tauri::command]
pub async fn desktop_pack_wire_sources<R>(
    app: AppHandle<R>,
    state: State<'_, DesktopAppState>,
) -> Result<Value, BridgeError>
where
    R: Runtime,
{
    let home = home(&state)?;
    desktop_op::run(&app, &state, DesktopOpRequest::PackWireSources { home }).await
}

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct WorkflowPromoteRequest {
    /// A dynamic run's address (SESSION_ID:TOOL_CALL_ID) or tool call id.
    pub selector: String,
    pub name: Option<String>,
    pub agent: Option<String>,
}

#[tauri::command]
pub async fn desktop_workflows_dynamic<R>(
    app: AppHandle<R>,
    state: State<'_, DesktopAppState>,
) -> Result<DynamicWorkflowsView, BridgeError>
where
    R: Runtime,
{
    let home = home(&state)?;
    desktop_op::run(&app, &state, DesktopOpRequest::DynamicWorkflows { home }).await
}

#[tauri::command]
pub async fn desktop_workflow_dynamic<R>(
    app: AppHandle<R>,
    selector: String,
    state: State<'_, DesktopAppState>,
) -> Result<DynamicWorkflowView, BridgeError>
where
    R: Runtime,
{
    let home = home(&state)?;
    desktop_op::run(
        &app,
        &state,
        DesktopOpRequest::DynamicWorkflow { home, selector },
    )
    .await
}

#[tauri::command]
pub async fn desktop_workflow_promote<R>(
    app: AppHandle<R>,
    request: WorkflowPromoteRequest,
    state: State<'_, DesktopAppState>,
) -> Result<WorkflowPromoteView, BridgeError>
where
    R: Runtime,
{
    let home = home(&state)?;
    desktop_op::run(
        &app,
        &state,
        DesktopOpRequest::PromoteWorkflow {
            home,
            selector: request.selector,
            name: request.name,
            agent: request.agent,
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_reports_preserve_absence_null_and_additional_metadata() {
        for description in [
            None,
            Some(serde_json::Value::Null),
            Some(serde_json::json!("demo")),
        ] {
            let mut report = serde_json::json!({"namespace":"example", "name":"demo", "published":{"version":"1.0.0"}});
            if let Some(description) = description {
                report["description"] = description;
            }
            let view: crate::types::FoundPackView = serde_json::from_value(report.clone()).unwrap();
            assert_eq!(serde_json::to_value(view).unwrap(), report);
        }
    }

    #[test]
    fn install_reports_retain_nested_owner_data() {
        let report = serde_json::json!({
            "pack":"demo", "digest":"sha256:digest", "source":"directory",
            "apply": {"created": ["Task/example"], "replaced": []},
            "inference":{"bindings":{"primary":"local"}},
        });
        let view: PackInstallView = serde_json::from_value(report.clone()).unwrap();
        assert_eq!(serde_json::to_value(view).unwrap(), report);
    }

    #[test]
    fn preview_reports_carry_the_review_and_unknown_collections() {
        let report = serde_json::json!({
            "pack":"demo", "digest":"sha256:digest", "source":"local", "would_write": false,
            "coordinate":"acme/demo", "version":"1.0.0", "description":"Demo",
            "documents":[{"collection":"Agent", "id":"a", "name":null}],
            "collections": null,
            "authority":[{"plugin":"fetch", "asks":"HTTP to any host"}],
            "dependencies": [],
        });
        let view: PackInstallView = serde_json::from_value(report.clone()).unwrap();
        assert_eq!(view.collections, Some(None));
        assert_eq!(view.authority.as_ref().map(Vec::len), Some(1));
        assert_eq!(serde_json::to_value(view).unwrap(), report);
    }

    /// A preview's folder access reaches the review typed, so the consent
    /// can name it; an install's per-agent steps pass through as reported.
    #[test]
    fn preview_reports_carry_the_folder_its_agents_would_read() {
        use crate::types::PackHostToolRootsView;
        let report = serde_json::json!({
            "pack":"hands", "digest":"sha256:digest", "source":"local", "would_write": false,
            "host_tool_roots": {
                "tools": ["hands-tools"], "agents": ["Hands worker"],
                "rows": [{"pack": "acme/hands", "agent": "hands-worker",
                    "name": "Hands worker", "tools": "hands-tools"}],
                "root": "/home/me/work", "reader_on": "/home/me",
                "granted_with": "--grant-authority",
            },
        });
        let view: PackInstallView = serde_json::from_value(report.clone()).unwrap();
        let Some(PackHostToolRootsView::Review(review)) = &view.host_tool_roots else {
            panic!("the preview's folder access was not typed: {view:?}")
        };
        assert_eq!(review.agents, ["Hands worker"]);
        assert_eq!(review.rows[0].pack, "acme/hands");
        assert_eq!(review.rows[0].agent, "hands-worker");
        assert_eq!(review.reader_on.as_deref(), Some("/home/me"));
        assert_eq!(serde_json::to_value(view).unwrap(), report);

        let installed = serde_json::json!({
            "pack":"hands", "digest":"sha256:digest", "source":"local",
            "host_tool_roots": [
                {"agent": "did:key:worker", "root": "/home/me/work", "reader_on": "/home/me"},
            ],
        });
        let view: PackInstallView = serde_json::from_value(installed.clone()).unwrap();
        assert!(matches!(
            view.host_tool_roots,
            Some(PackHostToolRootsView::Steps(_))
        ));
        assert_eq!(serde_json::to_value(view).unwrap(), installed);
    }

    #[test]
    fn preview_reports_carry_the_slots_still_to_bind() {
        let report = serde_json::json!({
            "pack":"code_review", "digest":"sha256:digest", "source":"registry",
            "would_write": false,
            "inference_needs": {
                "slots": [{
                    "name":"coordinator", "description":"Plans the review", "optional": false,
                    "packs":["gents/code_review"], "profile": null, "automatic": false,
                }],
                "profiles": [],
                "unbound": ["coordinator"],
            },
        });
        let view: PackInstallView = serde_json::from_value(report.clone()).unwrap();
        let needs = view.inference_needs.as_ref().unwrap();
        assert_eq!(needs.unbound, ["coordinator"]);
        assert_eq!(needs.slots[0].profile, None);
        assert_eq!(serde_json::to_value(view).unwrap(), report);
    }

    #[test]
    fn install_requests_carry_the_reviewed_digest() {
        let request: PackInstallRequest = serde_json::from_value(serde_json::json!({
            "package": "/tmp/demo.pack", "expectDigest": "sha256:abc", "edited": "keep",
        }))
        .unwrap();
        assert_eq!(request.expect_digest.as_deref(), Some("sha256:abc"));
        assert_eq!(request.edited, EditedDocuments::Keep);
        let request: PackInstallRequest =
            serde_json::from_value(serde_json::json!({"package": "acme/demo"})).unwrap();
        assert_eq!(request.expect_digest, None);
    }
}
