mod actions;
mod approvals;
mod connection;
pub mod framing;
#[cfg(any(unix, windows))]
pub mod local;
pub mod permissions;
pub mod protocol;
#[cfg(any(unix, windows))]
mod service;
pub mod settings;

#[cfg(any(unix, windows))]
pub use service::ClientHostService;

use std::sync::Arc;

use crate::client_runtime::ClientRuntime;
use nuclei::io::{AsyncRead, AsyncWrite};
use nuclei::sync::CancellationToken;
use serde::Serialize;
use serde_json::Value;

use crate::config::{AppMeta, BootstrapPolicy, ManagedServerPolicy, ResolvedBridgePolicy};
use crate::snapshot::projection::SnapshotGrants;
use gents_store::client_error::BridgeError;
use gents_store::client_error::BridgeErrorCode;
use protocol::ClientCommand;

/// Transport attachments share the existing core and never own its shutdown.
/// The installation host must stop and join attachments before closing the core.
pub struct ClientHost {
    core: Arc<ClientRuntime>,
    installation_build: Option<String>,
    advertised_commands: Vec<String>,
    policy: ResolvedBridgePolicy,
    pending_oauth_credentials: Arc<crate::accounts::PendingOAuthCredentials>,
    retirement: std::sync::Mutex<Option<connection::PendingRetirement>>,
}

impl ClientHost {
    /// The executable digest is compatibility metadata, never runtime identity
    /// or document authority. Embedded application hosts retain their own lifetime.
    pub fn for_installation(core: Arc<ClientRuntime>, build: String) -> Self {
        let mut host = Self::new(core);
        host.installation_build = Some(build);
        host
    }

    pub fn for_installation_with_command_inventory(
        core: Arc<ClientRuntime>,
        build: String,
        commands: Vec<String>,
    ) -> Self {
        assert!(commands
            .iter()
            .all(|command| { ClientCommand::NAMES.contains(&command.as_str()) }));
        let mut host = Self::for_installation(core, build);
        host.advertised_commands = commands;
        host
    }

    /// Private client attachments present the current identity's mailbox,
    /// including decision questions. Embedding webview grants remain
    /// independent; no runtime document authorization is conferred here.
    /// Closes the installation's core and answers an accepted retirement once
    /// its store is released: the attachment that asked starts the successor
    /// as soon as it reads this answer (Lean
    /// `ClientInstallation.acknowledgement_requires_closed_store`,
    /// `tla/StoreHandoff.tla` `AckFollowsRelease`). The store is released only
    /// once the core's node is gone, so this host, the last owner of the core
    /// once its attachments have been joined, lets go of it before it awaits
    /// the release. A failed shutdown is answered as a failed retirement.
    pub async fn close_and_acknowledge_retirement(self: Arc<Self>) -> anyhow::Result<()> {
        let released = self.core.store_release();
        let closed = self.core.shutdown().await;
        let pending = self
            .retirement
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        drop(self);
        released.released().await;
        if let Some(pending) = pending {
            pending.acknowledge(&closed).await;
        }
        closed
    }

    fn hold_retirement(&self, pending: connection::PendingRetirement) {
        *self
            .retirement
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(pending);
    }

    pub fn new(core: Arc<ClientRuntime>) -> Self {
        core.start_authored_delivery();
        Self {
            installation_build: None,
            advertised_commands: ClientCommand::NAMES
                .iter()
                .map(|name| (*name).to_owned())
                .collect(),
            policy: ResolvedBridgePolicy {
                desktop_paths: core.paths().clone(),
                node_home: None,
                bootstrap: BootstrapPolicy::PairedRemoteOnly,
                app_meta: AppMeta {
                    app_name: "gents-client-host".into(),
                    app_version: env!("CARGO_PKG_VERSION").into(),
                },
                snapshot_grants: SnapshotGrants {
                    session_read: true,
                    mailbox_read: true,
                    fleet_read: true,
                    ..SnapshotGrants::default()
                },
                managed_server: ManagedServerPolicy::Disabled,
                client_host: false,
                store_key_custody: core.options().store_key_custody,
                service_executable: None,
                registry: None,
            },
            pending_oauth_credentials: Arc::default(),
            retirement: std::sync::Mutex::new(None),
            core,
        }
    }

    pub async fn serve<S>(self: Arc<Self>, stream: S, stop: CancellationToken) -> anyhow::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        connection::serve(self, stream, stop).await
    }

    async fn execute(
        &self,
        command: ClientCommand,
        approvals: &approvals::AttachmentApprovals,
        cancel: CancellationToken,
    ) -> Result<Value, BridgeError> {
        match command {
            ClientCommand::BackendAuthentication { request } => {
                self.require_configured_runtime(&request.node_did).await?;
                let (revision, backend) = self.core.read_backend_authentication(&request.node_did, &request.backend_id)
                    .await.map_err(|_| BridgeError::untyped("Authentication settings could not be read. Reopen Accounts after checking the runtime."))?;
                encode(crate::accounts::BackendAuthenticationView::from_backend(
                    revision, &backend,
                ))
            }
            ClientCommand::BackendAuthenticationSave { request } => {
                self.require_configured_runtime(&request.node_did).await?;
                self.core.save_backend_authentication(&request.node_did, &request.backend_id, &request.revision, &request.auth)
                    .await.map_err(|_| BridgeError::untyped("Authentication save could not be confirmed. Reopen Accounts before trying again."))?;
                encode(())
            }
            ClientCommand::RuntimeIsLocal { node_did } => {
                let record = self.require_connected_runtime(&node_did).await?;
                encode(record.local_node_home.is_some())
            }
            ClientCommand::InferenceCatalog {} => {
                encode(gents_inference::backends::setup::inference_setup_catalog())
            }
            ClientCommand::InferenceSetupState { node_did } => {
                self.require_configured_runtime(&node_did).await?;
                encode(
                    self.core
                        .read_inference_setup_state(&node_did)
                        .await
                        .map_err(backend_error)?,
                )
            }

            ClientCommand::InferenceModelsDiscover { request } => {
                self.require_configured_runtime(&request.node_did).await?;
                encode(
                    crate::inference_setup::discover_inference_models_for_core(
                        request,
                        Some(&self.core),
                    )
                    .await?,
                )
            }
            ClientCommand::InferenceModelRecommendation { request } => encode(
                crate::inference_setup::inference_model_recommendation(request)?,
            ),
            ClientCommand::AgentModelSelect { request } => {
                self.require_configured_runtime(&request.node_did).await?;
                encode(
                    self.core
                        .select_agent_model(
                            &request.node_did,
                            &request.agent_did,
                            &request.backend_id,
                            &request.model_name,
                            request.reasoning_effort,
                            request.service_tier,
                        )
                        .await
                        .map_err(backend_error)?,
                )
            }
            ClientCommand::ConfigApply { request } => {
                self.require_configured_runtime(&request.document.node.node_did)
                    .await?;
                crate::commands::apply_config_components(&self.core, *request)
                    .await
                    .map_err(backend_error)?;
                encode(())
            }
            ClientCommand::ProviderUsageRead { request } => {
                self.require_configured_runtime(&request.node_did).await?;
                encode(crate::accounts::usage::read(&self.core, request).await?)
            }
            ClientCommand::AccountsList { request } => {
                self.require_configured_runtime(&request.node_did).await?;
                let access = self
                    .core
                    .operator_observation_graphql(&request.node_did)
                    .map(gents_store::config_client::ConfigAccess::Graphql)
                    .ok_or_else(|| {
                        anyhow::anyhow!("Connect this local runtime before managing its accounts.")
                    });
                encode(
                    crate::accounts::observe_provider_accounts(
                        &self.pending_oauth_credentials,
                        access,
                        &request.node_did,
                    )
                    .await?,
                )
            }
            ClientCommand::AccountSignIn { request } => {
                self.require_configured_runtime(&request.node_did).await?;
                let provider = crate::accounts::login::provider(request.method)?;
                let signed = crate::accounts::login::sign_in(&self.pending_oauth_credentials,
                    || self.core.operator_graphql(&request.node_did).map(gents_store::config_client::ConfigAccess::Graphql)
                        .ok_or_else(|| anyhow::anyhow!("Connect this local runtime before managing its accounts.")),
                    crate::accounts::login::SignInRequest { node_did: &request.node_did, method: request.method, credential_provider: provider, label: request.label.as_deref() }, &cancel,
                    async |url| crate::host_browser::open_url(url).await.map_err(|_| BridgeError::untyped("Could not open the sign-in page. Check your default browser and try again.")),
                ).await?;
                if self.core.refresh_node(&request.node_did).await.is_err() {
                    tracing::warn!("Account saved; its client observation is unavailable");
                }
                encode(crate::accounts::SignInView::from(&signed))
            }
            ClientCommand::AccountDisconnect { request } => {
                self.require_configured_runtime(&request.node_did).await?;
                let access = self
                    .core
                    .operator_graphql(&request.node_did)
                    .map(gents_store::config_client::ConfigAccess::Graphql)
                    .ok_or_else(|| {
                        BridgeError::untyped(
                            "Connect this local runtime before managing its accounts.",
                        )
                    })?;
                gents_inference::auth::credential::set_account_enabled(
                    &access,
                    &request.node_did,
                    &request.credential_id,
                    false,
                )
                .await
                .map_err(backend_error)?;
                if self.core.refresh_node(&request.node_did).await.is_err() {
                    tracing::warn!("Account disconnected; its client observation is unavailable");
                }
                encode(())
            }
            ClientCommand::AccountRename { request } => {
                self.require_configured_runtime(&request.node_did).await?;
                let access = self
                    .core
                    .operator_graphql(&request.node_did)
                    .map(gents_store::config_client::ConfigAccess::Graphql)
                    .ok_or_else(|| {
                        BridgeError::untyped(
                            "Connect this local runtime before managing its accounts.",
                        )
                    })?;
                gents_inference::auth::credential::set_account_label(
                    &access,
                    &request.node_did,
                    &request.credential_id,
                    &request.label,
                )
                .await
                .map_err(backend_error)?;
                if self.core.refresh_node(&request.node_did).await.is_err() {
                    tracing::warn!("Account renamed; its client observation is unavailable");
                }
                encode(())
            }
            ClientCommand::AccountRemove { request } => {
                self.require_configured_runtime(&request.node_did).await?;
                let access = self
                    .core
                    .operator_graphql(&request.node_did)
                    .map(gents_store::config_client::ConfigAccess::Graphql)
                    .ok_or_else(|| {
                        BridgeError::untyped(
                            "Connect this local runtime before managing its accounts.",
                        )
                    })?;
                gents_inference::accounts::remove_account(
                    &access,
                    &request.node_did,
                    &request.credential_id,
                    None,
                    true,
                )
                .await
                .map_err(|error| backend_error(error.into()))?;
                if self.core.refresh_node(&request.node_did).await.is_err() {
                    tracing::warn!("Account removed; its client observation is unavailable");
                }
                encode(())
            }
            ClientCommand::AccountRetrySave { request } => {
                self.require_configured_runtime(&request.node_did).await?;
                let access = self
                    .core
                    .operator_graphql(&request.node_did)
                    .map(gents_store::config_client::ConfigAccess::Graphql)
                    .ok_or_else(|| {
                        anyhow::anyhow!("Connect this local runtime before managing its accounts.")
                    });
                let credential = crate::accounts::retry_pending_credential(
                    &self.pending_oauth_credentials,
                    access,
                    &request.node_did,
                    &request.provider,
                )
                .await?;
                if self.core.refresh_node(&request.node_did).await.is_err() {
                    tracing::warn!("Account saved; its client observation is unavailable");
                }
                encode(crate::accounts::ProviderAccountView::from(&credential))
            }
            ClientCommand::ConfigCatalog { node_did } => {
                self.require_configured_runtime(&node_did).await?;
                encode(
                    settings::catalog(&self.core, &node_did)
                        .await
                        .map_err(backend_error)?,
                )
            }
            ClientCommand::ConfigRead {
                node_did,
                collection,
                id,
            } => {
                self.require_configured_runtime(&node_did).await?;
                let target = settings::target(&collection).map_err(backend_error)?;
                encode(
                    self.core
                        .read_config_editor(&node_did, target, &id)
                        .await
                        .map_err(backend_error)?,
                )
            }
            ClientCommand::ConfigSave {
                node_did,
                collection,
                id,
                revision,
                content,
            } => {
                self.require_configured_runtime(&node_did).await?;
                let target = settings::target(&collection).map_err(backend_error)?;
                encode(
                    self.core
                        .save_config_editor(&node_did, target, &id, &revision, &content)
                        .await
                        .map_err(backend_error)?,
                )
            }
            ClientCommand::ActionCatalog { node_did } => {
                self.require_configured_runtime(&node_did).await?;
                encode(
                    actions::catalog(&self.core, &node_did)
                        .await
                        .map_err(backend_error)?,
                )
            }
            ClientCommand::StartTask {
                node_did,
                task_id,
                arguments_json,
            } => {
                self.require_configured_runtime(&node_did).await?;
                if arguments_json.len() > 64 * 1024 {
                    return Err(BridgeError::new(
                        BridgeErrorCode::InvalidArgument,
                        "Task arguments exceed 64 KiB.",
                    ));
                }
                let args = serde_json::from_str(&arguments_json).map_err(|_| {
                    BridgeError::new(
                        BridgeErrorCode::InvalidArgument,
                        "Enter valid JSON task arguments.",
                    )
                })?;
                let result = crate::commands::run_task_config(
                    &self.core,
                    crate::types::TaskRunRequest {
                        node_did: Some(node_did),
                        task_id,
                        args: Some(args),
                    },
                )
                .await
                .map_err(backend_error)?;
                encode(crate::types::ChatSendResult {
                    publication: crate::types::ChatPublication::Delivered,
                    session_id: result.session_id,
                    request_id: result.request_id,
                    node_did: result.node_did,
                    agent_did: Some(result.agent_did),
                })
            }
            ClientCommand::RunSchedule {
                node_did,
                schedule_id,
            } => {
                self.require_configured_runtime(&node_did).await?;
                let result = crate::commands::run_schedule_config(
                    &self.core,
                    crate::types::ScheduleRunRequest {
                        node_did: Some(node_did),
                        schedule_id,
                    },
                )
                .await
                .map_err(backend_error)?;
                encode(crate::types::ChatSendResult {
                    publication: crate::types::ChatPublication::Delivered,
                    session_id: result.session_id,
                    request_id: result.request_id,
                    node_did: result.node_did,
                    agent_did: Some(result.agent_did),
                })
            }
            ClientCommand::SessionFileInventory {
                node_did,
                session_id,
                action,
            } => encode(
                crate::commands::session_file_inventory(
                    &self.core,
                    node_did,
                    session_id,
                    action.unwrap_or_default(),
                )
                .await
                .map_err(backend_error)?,
            ),
            ClientCommand::InventoryFileChange {
                node_did,
                session_id,
                reference,
                retry_id,
            } => encode(
                crate::commands::inventory_file_change(
                    &self.core, node_did, session_id, reference, retry_id,
                )
                .await
                .map_err(backend_error)?,
            ),
            ClientCommand::ToolFileChanges {
                node_did,
                session_id,
                request_id,
                tool_call_doc_id,
                retry_id,
            } => encode(
                crate::commands::tool_file_changes(
                    &self.core,
                    node_did,
                    session_id,
                    request_id,
                    tool_call_doc_id,
                    retry_id,
                )
                .await
                .map_err(backend_error)?,
            ),
            ClientCommand::RequestOutput {
                node_did,
                session_id,
                request_id,
            } => encode(
                crate::commands::request_output(&self.core, node_did, session_id, request_id)
                    .await
                    .map_err(backend_error)?,
            ),
            ClientCommand::RequestAttachments {
                node_did,
                session_id,
                request_id,
                message_key,
                index,
            } => encode(crate::commands::bounded_attachment_response(
                crate::commands::request_attachments(
                    &self.core,
                    &node_did,
                    &session_id,
                    &request_id,
                    message_key.as_deref(),
                    index,
                )
                .await?,
            )?),
            ClientCommand::ConnectLocal { node_home } => {
                let home = match node_home {
                    Some(path) if !path.trim().is_empty() => std::path::PathBuf::from(path.trim()),
                    _ => {
                        gents_observe::client_runtime::default_node_home().map_err(backend_error)?
                    }
                };
                if !home.is_absolute() {
                    return Err(BridgeError::new(
                        BridgeErrorCode::InvalidArgument,
                        "use an absolute local runtime home path",
                    ));
                }
                self.core
                    .refresh_local_runtime(&home, "Local runtime")
                    .await
                    .map_err(backend_error)?;
                self.core.request_runtime_reconnect(None).await;
                encode(())
            }
            ClientCommand::EnrollLocal { node_home } => {
                let home = match node_home {
                    Some(path) if !path.trim().is_empty() => std::path::PathBuf::from(path.trim()),
                    _ => {
                        gents_observe::client_runtime::default_node_home().map_err(backend_error)?
                    }
                };
                if !home.is_absolute() {
                    return Err(BridgeError::new(
                        BridgeErrorCode::InvalidArgument,
                        "use an absolute local runtime home path",
                    ));
                }
                let peer = self
                    .core
                    .refresh_local_runtime(&home, "Local runtime")
                    .await
                    .map_err(backend_error)?;
                let target = crate::local_pairing::ManagedPairingTarget {
                    node_name: peer.label,
                    node_did: peer.node_did,
                    graphql: peer.graphql,
                };
                crate::local_pairing::ensure_managed_runtime_pairing(
                    Arc::clone(&self.core),
                    &home,
                    &target,
                    &cancel,
                )
                .await
                .map_err(|error| BridgeError::untyped(error.to_string()))?;
                encode(())
            }
            ClientCommand::WorkspacePermissionsForgetCommands { request } => {
                encode(permissions::forget_commands(&self.core, request).await?)
            }
            ClientCommand::WorkspacePermissionsSave { request } => {
                encode(permissions::save(&self.core, request).await?)
            }
            ClientCommand::WorkspacePermissions { request } => {
                encode(permissions::state(&self.core, request).await?)
            }
            ClientCommand::ApprovalSubscribe { node_did, token } => {
                approvals.subscribe(&self.core, &node_did, &token).await?;
                encode(())
            }
            ClientCommand::ApprovalUnsubscribe { token } => {
                approvals.unsubscribe(&token);
                encode(())
            }
            ClientCommand::ApprovalPending { node_did, token } => {
                encode(approvals.pending(&self.core, &node_did, &token).await?)
            }
            ClientCommand::ApprovalDecide {
                node_did,
                token,
                id,
                decision,
            } => {
                approvals
                    .decide(&self.core, &node_did, &token, &id, &decision)
                    .await?;
                encode(())
            }
            ClientCommand::Snapshot {} => encode(
                crate::snapshot::build_client_snapshot_with_grants(
                    Some(&self.core),
                    &self.policy,
                    self.policy.snapshot_grants,
                )
                .await
                .map_err(BridgeError::untyped)?,
            ),
            ClientCommand::ListRuntimeAccess { node_did } => encode(
                self.core
                    .list_runtime_access_requests(&node_did)
                    .await
                    .map_err(backend_error)?
                    .into_iter()
                    .map(crate::types::ClientAccessRequestView::from)
                    .collect::<Vec<_>>(),
            ),
            ClientCommand::DecideRuntimeAccess { request } => {
                encode(crate::types::ClientAccessRequestView::from(
                    self.core
                        .decide_runtime_access(
                            &request.node_did,
                            &request.request_id,
                            request.decision,
                        )
                        .await
                        .map_err(backend_error)?,
                ))
            }
            ClientCommand::RequestRuntimeAccess { request } => {
                encode(crate::commands::request_runtime_access(&self.core, request).await?)
            }
            ClientCommand::CreateRuntimeInvite { node_did } => {
                encode(crate::commands::create_runtime_invite(&self.core, node_did).await?)
            }
            ClientCommand::SessionSnapshot(args) => encode(
                crate::commands::session_snapshot(
                    &self.core,
                    args.session_id,
                    Some(args.node_did),
                    args.request_id,
                    args.timeline_limit,
                )
                .await?,
            ),
            ClientCommand::SessionRows(args) => encode(
                crate::commands::session_rows(
                    &self.core,
                    args.session_id,
                    Some(args.node_did),
                    args.window,
                    args.limit,
                )
                .await?,
            ),
            ClientCommand::SessionOutline(args) => encode(
                crate::commands::session_outline(&self.core, args.session_id, Some(args.node_did))
                    .await?,
            ),
            ClientCommand::SessionContextDetails { request } => {
                encode(crate::commands::session_context_details(&self.core, request).await?)
            }
            ClientCommand::SessionLiveDelta(args) => {
                let request = crate::types::SessionLiveDeltaRequest::from(args);
                encode(
                    crate::snapshot::build_session_live_delta(
                        &self.core,
                        &request.session_id,
                        request.node_did.as_deref(),
                        &request.request_id,
                        request.base(),
                    )
                    .await
                    .map_err(backend_error)?,
                )
            }
            ClientCommand::Send { request } => encode(
                crate::commands::send_chat_message(&self.core, request)
                    .await
                    .map_err(backend_error)?,
            ),
            ClientCommand::Retry {
                request_id,
                node_did,
            } => encode(
                crate::commands::retry_request(&self.core, &request_id, &node_did)
                    .await
                    .map_err(backend_error)?,
            ),
            ClientCommand::SessionGoal(args) => encode(
                crate::commands::session_goal(&self.core, &args.node_did, &args.session_id)
                    .await
                    .map_err(backend_error)?,
            ),
            ClientCommand::SessionProvenance { request } => encode(
                crate::provenance::session_provenance_request(&self.core, request)
                    .await
                    .map_err(BridgeError::untyped)?,
            ),
            ClientCommand::GoalControl { request } => {
                encode(crate::commands::control_goal(&self.core, *request).await?)
            }
            ClientCommand::RecoverGoalSubmission { query } => encode(
                crate::commands::recover_goal_submission(&self.core, query)
                    .await
                    .map_err(backend_error)?,
            ),
            ClientCommand::ResumeGoalSubmission { request, receipt } => encode(
                crate::commands::resume_goal_submission(&self.core, *request, receipt).await?,
            ),
            ClientCommand::AcknowledgeGoalSubmission { receipt } => encode(
                crate::commands::acknowledge_goal_submission(&self.core, receipt)
                    .await
                    .map_err(backend_error)?,
            ),
            ClientCommand::WithdrawSubmission { request } => encode(
                crate::commands::withdraw_submission(&self.core, request)
                    .await
                    .map_err(backend_error)?,
            ),
            ClientCommand::SteerPending { request } => encode(
                crate::commands::steer_pending_message(&self.core, request)
                    .await
                    .map_err(backend_error)?,
            ),
            ClientCommand::EditPending { request } => encode(
                crate::commands::edit_pending_queue(&self.core, request)
                    .await
                    .map_err(backend_error)?,
            ),
            ClientCommand::ForkBeforeMessage { request } => encode(
                crate::commands::fork_session_before_message(&self.core, request)
                    .await
                    .map_err(backend_error)?,
            ),
            ClientCommand::SessionHistory { request } => encode(
                crate::commands::session_history(&self.core, request)
                    .await
                    .map_err(backend_error)?,
            ),
            ClientCommand::Archive { request } => encode(
                crate::commands::set_session_archived(&self.core, request)
                    .await
                    .map_err(backend_error)?,
            ),
            ClientCommand::Rename { request } => encode(
                crate::commands::rename_session(&self.core, request)
                    .await
                    .map_err(backend_error)?,
            ),
            ClientCommand::Interrupt { request } => {
                encode(crate::interrupt::interrupt_request(&self.core, &request).await?)
            }
            ClientCommand::ProcessControl { request } => {
                encode(crate::process_control::process_control(&self.core, &request).await?)
            }
        }
    }

    async fn require_connected_runtime(
        &self,
        node_did: &str,
    ) -> Result<gents_protocol::runtime_connection::RuntimeConnection, BridgeError> {
        let records = self.core.runtime_connections();
        let mut matches = records.iter().filter(|record| record.node_did == node_did);
        matches
            .next()
            .filter(|_| matches.next().is_none())
            .cloned()
            .ok_or_else(|| {
                BridgeError::new(
                    BridgeErrorCode::InvalidArgument,
                    "The runtime connection is missing or ambiguous. Select a connected runtime.",
                )
            })
    }

    async fn require_configured_runtime(&self, node_did: &str) -> Result<(), BridgeError> {
        if !self.require_connected_runtime(node_did).await?.validate() {
            return Err(BridgeError::new(
                BridgeErrorCode::InvalidArgument,
                "Choose a configured runtime. Use Gents: Connect Local Runtime to connect a runtime on this machine.",
            ));
        }
        Ok(())
    }
}

fn encode(value: impl Serialize) -> Result<Value, BridgeError> {
    serde_json::to_value(value).map_err(|error| backend_error(error.into()))
}

fn backend_error(error: anyhow::Error) -> BridgeError {
    let error = BridgeError::classify_transport_error(error);
    if error.code == BridgeErrorCode::Unknown {
        BridgeError::new(BridgeErrorCode::Backend, error.message)
    } else {
        error
    }
}

#[cfg(test)]
mod tests;
