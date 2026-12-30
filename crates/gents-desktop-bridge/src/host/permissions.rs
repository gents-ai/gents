use crate::client_runtime::ClientRuntime;
use gents_session::plugin_approval::workspace::{self, Mode, Support, WorkspaceKey};
use serde::{Deserialize, Serialize};

use gents_store::client_error::BridgeError;
use gents_store::client_error::BridgeErrorCode;

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkspacePermissionsRequest {
    pub node_did: String,
    pub agent_did: String,
    pub workspace_path: String,
    #[serde(default)]
    #[cfg_attr(feature = "typegen", ts(optional))]
    pub session_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkspacePermissionsSaveRequest {
    pub scope: WorkspacePermissionsRequest,
    pub expected_revision: String,
    pub expected_workspace_path: String,
    pub mode: Mode,
}

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkspacePermissionsForgetCommandsRequest {
    pub scope: WorkspacePermissionsRequest,
    pub expected_revision: String,
    pub expected_workspace_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum WorkspacePermissionScope {
    Default,
    Session { session_id: String },
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum WorkspacePermissionsState {
    UnsupportedRuntime,
    RemoteUnavailable {
        support: Option<Support>,
    },
    Local {
        support: Support,
        mode: Option<Mode>,
        remembered_commands: u32,
        workspace_path: String,
        /// Revisions cross JavaScript as decimal strings without rounding.
        revision: String,
        scope: WorkspacePermissionScope,
        inherited: bool,
    },
}

struct LocalTarget {
    support: Support,
    home: std::path::PathBuf,
    key: WorkspaceKey,
    session_id: Option<String>,
    settings: Option<workspace::Settings>,
}

impl LocalTarget {
    fn inherited(&self) -> bool {
        self.session_id.is_some()
            && self
                .settings
                .as_ref()
                .is_some_and(|settings| settings.workspace.session_id.is_none())
    }

    fn view(self) -> WorkspacePermissionsState {
        let scope = match &self.session_id {
            Some(session_id) => WorkspacePermissionScope::Session {
                session_id: session_id.clone(),
            },
            None => WorkspacePermissionScope::Default,
        };
        let inherited = self.inherited();
        WorkspacePermissionsState::Local {
            scope,
            inherited,
            remembered_commands: self.settings.as_ref().map_or(0, |settings| {
                u32::try_from(settings.remembered_command_count()).unwrap_or(u32::MAX)
            }),
            support: self.support,
            workspace_path: self.key.path.to_string_lossy().into_owned(),
            mode: self
                .settings
                .as_ref()
                .map(|settings| settings.selection.mode),
            revision: self
                .settings
                .map_or(0, |settings| settings.selection.revision)
                .to_string(),
        }
    }
}

enum Target {
    Unavailable(WorkspacePermissionsState),
    Local(Box<LocalTarget>),
}

pub(crate) async fn state(
    core: &ClientRuntime,
    request: WorkspacePermissionsRequest,
) -> Result<WorkspacePermissionsState, BridgeError> {
    Ok(match target(core, request).await? {
        Target::Unavailable(view) => view,
        Target::Local(local) => local.view(),
    })
}

/// What a write must find, beyond the revision it read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    not(any(feature = "tauri-host", test)),
    expect(dead_code, reason = "only the desktop commands select a chat entry")
)]
pub(crate) enum ChatEntry {
    /// Any matching entry (folder default or chat's own).
    Any,
    /// The entry the revision was read from: the folder default the chat
    /// follows (`inherited`), or the chat's own. A default and a chat's first
    /// entry can carry the same revision, so the revision alone does not say
    /// which was read.
    #[cfg(any(feature = "tauri-host", test))]
    Read { inherited: bool },
    /// The chat's own entry, and never the default it follows.
    #[cfg(any(feature = "tauri-host", test))]
    Own,
}

pub(crate) async fn save(
    core: &ClientRuntime,
    request: WorkspacePermissionsSaveRequest,
) -> Result<WorkspacePermissionsState, BridgeError> {
    save_entry(core, request, ChatEntry::Any).await
}

/// Saves the mode of one chat. The folder default is never written: the
/// request must name a chat, and the entry it read must still be the one
/// that governs the chat.
#[cfg(feature = "tauri-host")]
pub(crate) async fn save_for_chat(
    core: &ClientRuntime,
    request: WorkspacePermissionsSaveRequest,
    expected_inherited: bool,
) -> Result<WorkspacePermissionsState, BridgeError> {
    chat(&request.scope)?;
    save_entry(
        core,
        request,
        ChatEntry::Read {
            inherited: expected_inherited,
        },
    )
    .await
}

async fn save_entry(
    core: &ClientRuntime,
    request: WorkspacePermissionsSaveRequest,
    entry: ChatEntry,
) -> Result<WorkspacePermissionsState, BridgeError> {
    let expected: u64 = request.expected_revision.parse().map_err(|_| {
        BridgeError::new(
            BridgeErrorCode::InvalidArgument,
            "Reload workspace permissions before saving.",
        )
    })?;
    if expected.to_string() != request.expected_revision {
        return Err(BridgeError::new(
            BridgeErrorCode::InvalidArgument,
            "Reload workspace permissions before saving.",
        ));
    }
    let Target::Local(mut local) = target(core, request.scope).await? else {
        return Err(BridgeError::new(
            BridgeErrorCode::Unsupported,
            "Workspace permissions for this runtime cannot be changed from here.",
        ));
    };
    if local.key.path != std::path::Path::new(&request.expected_workspace_path) {
        return Err(BridgeError::new(
            BridgeErrorCode::InvalidArgument,
            "The workspace changed. Reopen permissions before saving.",
        ));
    }
    let (key, stored_revision) = save_target(&local, expected, entry)?;
    let reviewer = if request.mode == Mode::AutoReview {
        // Configuring the Task may use only the existing signer cache; opening
        // the permission picker must not unlock a runtime identity.
        if !gents_store::identity::can_mint_defradb_bearer(&local.key.node_did) {
            return Err(BridgeError::new(BridgeErrorCode::Unsupported,
                "Open Runtime Settings to connect this runtime's configuration before choosing Approve for me."));
        }
        Some(
            core.prepare_access_review_task(
                &local.key.node_did,
                &local.key.agent_did,
                local.settings.as_ref().and_then(|settings| {
                    settings
                        .selection
                        .review_task
                        .as_ref()
                        .map(|task| task.task_id.as_str())
                }),
            )
            .await
            .map_err(super::backend_error)?,
        )
    } else {
        None
    };
    let home = local.home.clone();
    let settings = nuclei::task::spawn_blocking(move || {
        workspace::save_mode(
            &home,
            &key,
            stored_revision,
            request.mode,
            reviewer.as_ref(),
        )
    })
    .await
    .map_err(super::backend_error)?;
    local.settings = Some(settings);
    Ok(local.view())
}

pub(crate) async fn forget_commands(
    core: &ClientRuntime,
    request: WorkspacePermissionsForgetCommandsRequest,
) -> Result<WorkspacePermissionsState, BridgeError> {
    forget_entry(core, request, ChatEntry::Any).await
}

/// Forgets the commands one chat's own entry remembers. What the folder
/// default remembers is left alone, also for a chat that follows it.
#[cfg(feature = "tauri-host")]
pub(crate) async fn forget_commands_for_chat(
    core: &ClientRuntime,
    request: WorkspacePermissionsForgetCommandsRequest,
) -> Result<WorkspacePermissionsState, BridgeError> {
    chat(&request.scope)?;
    forget_entry(core, request, ChatEntry::Own).await
}

async fn forget_entry(
    core: &ClientRuntime,
    request: WorkspacePermissionsForgetCommandsRequest,
    entry: ChatEntry,
) -> Result<WorkspacePermissionsState, BridgeError> {
    let expected: u64 = request.expected_revision.parse().map_err(|_| {
        BridgeError::new(
            BridgeErrorCode::InvalidArgument,
            "Reload permissions before forgetting commands.",
        )
    })?;
    if expected.to_string() != request.expected_revision {
        return Err(BridgeError::new(
            BridgeErrorCode::InvalidArgument,
            "Reload permissions before forgetting commands.",
        ));
    }
    let Target::Local(mut local) = target(core, request.scope).await? else {
        return Err(BridgeError::new(
            BridgeErrorCode::Unsupported,
            "Remembered commands for this runtime cannot be forgotten from here.",
        ));
    };
    if !local.support.remembered_commands {
        return Err(BridgeError::new(
            BridgeErrorCode::Unsupported,
            "Update the runtime before managing remembered commands.",
        ));
    }
    if local.key.path != std::path::Path::new(&request.expected_workspace_path) {
        return Err(BridgeError::new(
            BridgeErrorCode::InvalidArgument,
            "The workspace changed. Reopen permissions.",
        ));
    }
    let key = forget_target(&local, expected, entry)?;
    let home = local.home.clone();
    local.settings = Some(
        nuclei::task::spawn_blocking(move || workspace::revoke_commands(&home, &key, expected))
            .await
            .map_err(super::backend_error)?,
    );
    Ok(local.view())
}

async fn target(
    core: &ClientRuntime,
    request: WorkspacePermissionsRequest,
) -> Result<Target, BridgeError> {
    if request.agent_did.trim().is_empty() {
        return Err(BridgeError::new(
            BridgeErrorCode::InvalidArgument,
            "Choose an agent and workspace before changing permissions.",
        ));
    }
    let record = super::approvals::peer(core, &request.node_did).await?;
    let support = gents_observe::client_runtime::workspace_permission_support(&record)
        .await
        .map_err(super::backend_error)?;
    if !record.validate() || record.local_node_home.is_none() {
        return Ok(Target::Unavailable(
            WorkspacePermissionsState::RemoteUnavailable { support },
        ));
    }
    let Some(support) = support else {
        return Ok(Target::Unavailable(
            WorkspacePermissionsState::UnsupportedRuntime,
        ));
    };
    let home = gents_observe::client_runtime::hosted_runtime_home(&record)
        .map_err(super::backend_error)?
        .to_owned();
    let requester = core.node_identity().did().to_owned();
    if let Some(session_id) = session_label(&request) {
        let store = core.stores().snapshot(&request.node_did);
        let authorized = store.sessions.iter().any(|row| {
            row.session_id == session_id
                && row.node_did == request.node_did
                && row.agent_did.trim() == request.agent_did.trim()
                && row.requester_did.as_deref() == Some(requester.as_str())
        });
        if !authorized {
            return Err(BridgeError::new(
                BridgeErrorCode::InvalidArgument,
                "Start the chat before choosing its permissions.",
            ));
        }
    }
    nuclei::task::spawn_blocking(move || local_target(&home, &requester, &request, support))
        .await
        .map(|local| Target::Local(Box::new(local)))
        .map_err(super::backend_error)
}

/// The chat a request names, for the writes that are made only for a chat.
#[cfg(any(feature = "tauri-host", test))]
pub(crate) fn chat(request: &WorkspacePermissionsRequest) -> Result<&str, BridgeError> {
    session_label(request).ok_or_else(|| {
        BridgeError::new(
            BridgeErrorCode::InvalidArgument,
            "Start the chat before choosing its permissions.",
        )
    })
}

fn stale() -> BridgeError {
    super::backend_error(workspace::SelectionError::Stale.into())
}

/// Whether the entry that governs the chat is the one a write expects.
fn check_entry(local: &LocalTarget, entry: ChatEntry) -> Result<(), BridgeError> {
    let _ = local;
    match entry {
        ChatEntry::Any => Ok(()),
        #[cfg(any(feature = "tauri-host", test))]
        ChatEntry::Read { inherited } if inherited == local.inherited() => Ok(()),
        #[cfg(any(feature = "tauri-host", test))]
        ChatEntry::Read { .. } => Err(stale()),
        #[cfg(any(feature = "tauri-host", test))]
        ChatEntry::Own => {
            let own = local.session_id.is_some()
                && local.settings.as_ref().is_some_and(|settings| {
                    settings.workspace.session_id.as_deref() == local.session_id.as_deref()
                });
            if own {
                Ok(())
            } else {
                Err(BridgeError::new(
                    BridgeErrorCode::InvalidArgument,
                    "This chat has no remembered commands of its own to forget.",
                ))
            }
        }
    }
}

fn save_target(
    local: &LocalTarget,
    expected: u64,
    entry: ChatEntry,
) -> Result<(WorkspaceKey, u64), BridgeError> {
    check_entry(local, entry)?;
    if observed_revision(local) != expected {
        return Err(stale());
    }
    let key = local
        .key
        .with_session(local.session_id.as_deref())
        .map_err(super::backend_error)?;
    Ok((key, if local.inherited() { 0 } else { expected }))
}

fn forget_target(
    local: &LocalTarget,
    expected: u64,
    entry: ChatEntry,
) -> Result<WorkspaceKey, BridgeError> {
    check_entry(local, entry)?;
    if observed_revision(local) != expected {
        return Err(stale());
    }
    Ok(local
        .settings
        .as_ref()
        .map_or_else(|| local.key.clone(), |settings| settings.workspace.clone()))
}

fn observed_revision(local: &LocalTarget) -> u64 {
    local
        .settings
        .as_ref()
        .map_or(0, |settings| settings.selection.revision)
}

fn session_label(request: &WorkspacePermissionsRequest) -> Option<&str> {
    request
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|session_id| !session_id.is_empty())
}

fn local_target(
    home: &std::path::Path,
    requester: &str,
    request: &WorkspacePermissionsRequest,
    support: Support,
) -> anyhow::Result<LocalTarget> {
    let key = WorkspaceKey::canonical(
        &request.node_did,
        requester,
        &request.agent_did,
        std::path::Path::new(&request.workspace_path),
    )?;
    anyhow::ensure!(
        key.path.to_str().is_some(),
        "The workspace path must be valid UTF-8."
    );
    let session_id = session_label(request);
    let settings = workspace::resolve(home, &key, session_id)?;
    Ok(LocalTarget {
        support,
        home: home.to_owned(),
        key,
        session_id: session_id.map(ToOwned::to_owned),
        settings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn support() -> Support {
        Support {
            contract_version: workspace::CONTRACT_VERSION,
            workspace_sandbox: false,
            remembered_commands: true,
            session_scoped: true,
        }
    }

    #[test]
    fn reading_permissions_does_not_enable_a_mode_or_create_host_settings() {
        let folder = tempfile::tempdir().unwrap();
        let home = folder.path().join("runtime");
        let mut request = WorkspacePermissionsRequest {
            node_did: "did:key:node".into(),
            agent_did: "engineer".into(),
            workspace_path: folder.path().to_str().unwrap().into(),
            session_id: None,
        };
        let read = |request: &WorkspacePermissionsRequest, requester: &str| {
            serde_json::to_value(
                local_target(&home, requester, request, support())
                    .unwrap()
                    .view(),
            )
            .unwrap()
        };
        let unconfigured = read(&request, "did:key:client");
        assert!(unconfigured["mode"].is_null());
        assert_eq!(unconfigured["revision"], "0");
        assert!(!home.exists());
        let key = WorkspaceKey::canonical(
            &request.node_did,
            "did:key:client",
            &request.agent_did,
            folder.path(),
        )
        .unwrap();
        workspace::save_mode(&home, &key, 0, Mode::FullAccess, None).unwrap();
        let configured = read(&request, "did:key:client");
        assert_eq!(configured["mode"], "fullAccess");
        assert_eq!(configured["revision"], "1");
        assert_eq!(configured["scope"], serde_json::json!({"kind": "default"}));
        assert_eq!(configured["inherited"], false);
        assert!(read(&request, "did:key:other")["mode"].is_null());
        request.agent_did = "another".into();
        assert!(read(&request, "did:key:client")["mode"].is_null());
        std::fs::write(workspace::preferences_file(&home), b"invalid").unwrap();
        assert!(local_target(&home, "did:key:client", &request, support()).is_err());
        assert_eq!(
            std::fs::read(workspace::preferences_file(&home)).unwrap(),
            b"invalid"
        );
    }

    #[test]
    fn a_chat_reports_the_folder_default_until_it_chooses_its_own() {
        let folder = tempfile::tempdir().unwrap();
        let home = folder.path().join("runtime");
        let request = |session: Option<&str>| WorkspacePermissionsRequest {
            node_did: "did:key:node".into(),
            agent_did: "engineer".into(),
            workspace_path: folder.path().to_str().unwrap().into(),
            session_id: session.map(ToOwned::to_owned),
        };
        let target = |session: Option<&str>| {
            local_target(&home, "did:key:client", &request(session), support()).unwrap()
        };
        let read = |session: Option<&str>| serde_json::to_value(target(session).view()).unwrap();
        let fresh = read(Some("chat"));
        assert!(fresh["mode"].is_null());
        assert_eq!(fresh["inherited"], false);
        assert_eq!(
            fresh["scope"],
            serde_json::json!({"kind": "session", "sessionId": "chat"})
        );
        assert!(!home.exists());
        let key =
            WorkspaceKey::canonical("did:key:node", "did:key:client", "engineer", folder.path())
                .unwrap();
        let default = workspace::save_mode(&home, &key, 0, Mode::Ask, None).unwrap();
        let inherited = read(Some("chat"));
        assert_eq!(inherited["mode"], "ask");
        assert_eq!(inherited["revision"], "1");
        assert_eq!(inherited["inherited"], true);
        let (written, revision) = save_target(&target(Some("chat")), 1, ChatEntry::Any).unwrap();
        assert_eq!(written.session_id.as_deref(), Some("chat"));
        assert_eq!(revision, 0);
        assert!(save_target(&target(Some("chat")), 0, ChatEntry::Any).is_err());
        workspace::save_mode(&home, &written, revision, Mode::FullAccess, None).unwrap();
        let chosen = read(Some("chat"));
        assert_eq!(chosen["mode"], "fullAccess");
        assert_eq!(chosen["inherited"], false);
        assert_eq!(chosen["revision"], "1");
        assert_eq!(
            save_target(&target(Some("chat")), 1, ChatEntry::Any).unwrap(),
            (written, 1)
        );
        assert_eq!(read(Some("other"))["mode"], "ask");
        let unchanged = read(None);
        assert_eq!(unchanged["mode"], "ask");
        assert_eq!(unchanged["scope"], serde_json::json!({"kind": "default"}));
        assert_eq!(
            unchanged["revision"],
            default.selection.revision.to_string()
        );
        assert_eq!(
            forget_target(&target(Some("other")), 1, ChatEntry::Any)
                .unwrap()
                .session_id,
            None
        );
        assert_eq!(
            forget_target(&target(Some("chat")), 1, ChatEntry::Any)
                .unwrap()
                .session_id
                .as_deref(),
            Some("chat")
        );
    }

    /// A folder default and a chat's first entry can both stand at the same
    /// revision. A write made for a chat says which of the two it read, and
    /// is refused when the other one governs the chat by then.
    #[test]
    fn a_chat_write_names_the_entry_it_read_and_forgets_only_its_own() {
        let folder = tempfile::tempdir().unwrap();
        let home = folder.path().join("runtime");
        let target = |session: Option<&str>| {
            let request = WorkspacePermissionsRequest {
                node_did: "did:key:node".into(),
                agent_did: "engineer".into(),
                workspace_path: folder.path().to_str().unwrap().into(),
                session_id: session.map(ToOwned::to_owned),
            };
            local_target(&home, "did:key:client", &request, support()).unwrap()
        };
        let read = |inherited| ChatEntry::Read { inherited };
        let own = ChatEntry::Own;
        let refusal = |result: Result<WorkspaceKey, BridgeError>| result.unwrap_err().message;

        // nothing stored: a first choice is not a followed default
        assert!(save_target(&target(Some("chat")), 0, read(true)).is_err());
        assert!(save_target(&target(Some("chat")), 0, read(false)).is_ok());
        assert_eq!(
            refusal(forget_target(&target(Some("chat")), 0, own)),
            "This chat has no remembered commands of its own to forget."
        );

        let key =
            WorkspaceKey::canonical("did:key:node", "did:key:client", "engineer", folder.path())
                .unwrap();
        workspace::save_mode(&home, &key, 0, Mode::Ask, None).unwrap();
        // the chat follows the default, at revision 1
        let (written, stored) = save_target(&target(Some("chat")), 1, read(true)).unwrap();
        assert_eq!((written.session_id.as_deref(), stored), (Some("chat"), 0));
        assert!(save_target(&target(Some("chat")), 1, read(false)).is_err());
        // the default's remembered commands are not the chat's to forget,
        // whichever revision is sent
        for revision in [0, 1] {
            assert_eq!(
                refusal(forget_target(&target(Some("chat")), revision, own)),
                "This chat has no remembered commands of its own to forget."
            );
        }
        assert!(forget_target(&target(None), 1, own).is_err());

        // the chat gets its own entry elsewhere: revision 1 again
        workspace::save_mode(&home, &written, stored, Mode::FullAccess, None).unwrap();
        let stale = save_target(&target(Some("chat")), 1, read(true)).unwrap_err();
        assert_eq!(
            stale.message,
            workspace::SelectionError::Stale.to_string(),
            "a write that read the default must not replace the chat's entry"
        );
        assert_eq!(
            save_target(&target(Some("chat")), 1, read(false)).unwrap(),
            (written.clone(), 1)
        );
        assert_eq!(
            forget_target(&target(Some("chat")), 1, own).unwrap(),
            written
        );
        assert!(forget_target(&target(Some("chat")), 2, own).is_err());
        // another chat still follows the default
        assert!(forget_target(&target(Some("other")), 1, own).is_err());
    }

    #[test]
    fn a_chat_write_needs_a_chat() {
        let request = |session: Option<&str>| WorkspacePermissionsRequest {
            node_did: "did:key:node".into(),
            agent_did: "engineer".into(),
            workspace_path: "/work".into(),
            session_id: session.map(ToOwned::to_owned),
        };
        assert_eq!(chat(&request(Some(" chat "))).unwrap(), "chat");
        for missing in [None, Some(""), Some("  ")] {
            assert_eq!(
                chat(&request(missing)).unwrap_err().message,
                "Start the chat before choosing its permissions."
            );
        }
    }
}
