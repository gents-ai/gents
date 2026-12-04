use crate::types::{ManagedServerStatus, ManagedServerToolCeiling};
use gents_store::client_error::BridgeError;
use gents_store::client_error::BridgeErrorCode;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct EffectiveManagedAuthority {
    pub(super) tool_ceiling: ManagedServerToolCeiling,
    pub(super) tool_root: Option<PathBuf>,
}

impl EffectiveManagedAuthority {
    pub(super) fn from_request(
        tool_ceiling: ManagedServerToolCeiling,
        tool_root: Option<&str>,
    ) -> Result<Self, BridgeError> {
        let tool_root = match tool_ceiling {
            ManagedServerToolCeiling::MetaOnly => {
                if tool_root.is_some_and(|root| !root.trim().is_empty()) {
                    return Err(BridgeError::new(
                        BridgeErrorCode::InvalidArgument,
                        "toolRoot must be omitted when toolCeiling is meta-only",
                    ));
                }
                None
            }
            ManagedServerToolCeiling::Readonly | ManagedServerToolCeiling::Readwrite => {
                let root = tool_root
                    .filter(|root| !root.trim().is_empty())
                    .ok_or_else(|| {
                        BridgeError::new(
                            BridgeErrorCode::InvalidArgument,
                            "toolRoot is required when filesystem access is enabled",
                        )
                    })?;
                Some(validate_tool_root(Path::new(root))?)
            }
        };
        Ok(Self {
            tool_ceiling,
            tool_root,
        })
    }

    pub(super) fn stored(&self) -> (ManagedServerToolCeiling, Option<String>) {
        (
            self.tool_ceiling,
            self.tool_root
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
        )
    }
}

pub(super) fn validate_tool_root(path: &Path) -> Result<PathBuf, BridgeError> {
    if !path.is_absolute() {
        return Err(BridgeError::new(
            BridgeErrorCode::InvalidArgument,
            "Choose an absolute directory path.",
        ));
    }
    let canonical = std::fs::canonicalize(path).map_err(|error| {
        BridgeError::new(
            BridgeErrorCode::InvalidArgument,
            format!("Cannot access {}: {error}", path.display()),
        )
    })?;
    if !canonical.is_dir() {
        return Err(BridgeError::new(
            BridgeErrorCode::InvalidArgument,
            format!("{} is not a directory.", canonical.display()),
        ));
    }
    let user_home = dirs::home_dir().and_then(|home| std::fs::canonicalize(home).ok());
    gents_tools::surface::refuse_too_broad_root(&canonical, user_home.as_deref())
        .map_err(|error| BridgeError::new(BridgeErrorCode::InvalidArgument, error.to_string()))?;
    std::fs::read_dir(&canonical).map_err(|error| {
        BridgeError::new(
            BridgeErrorCode::InvalidArgument,
            format!("Cannot read {}: {error}", canonical.display()),
        )
    })?;
    Ok(canonical)
}

pub(super) fn runtime_tool_ceiling(
    value: ManagedServerToolCeiling,
) -> gents_service::args::ToolCeilingArg {
    use gents_service::args::ToolCeilingArg;
    match value {
        ManagedServerToolCeiling::MetaOnly => ToolCeilingArg::MetaOnly,
        ManagedServerToolCeiling::Readonly => ToolCeilingArg::Readonly,
        ManagedServerToolCeiling::Readwrite => ToolCeilingArg::Readwrite,
    }
}

pub(super) fn validate_ready_runtime(
    status: &ManagedServerStatus,
    authority: &EffectiveManagedAuthority,
    node_home: &Path,
) -> anyhow::Result<()> {
    let expected_did = std::fs::read(node_home.join("init.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|value| {
            value
                .get("node_did")
                .and_then(serde_json::Value::as_str)
                .filter(|did| !did.trim().is_empty())
                .map(str::to_owned)
        });
    if status.agent_configuration_required == Some(true) {
        let stored = gents_service::home_state::read_finished_init_config(node_home)?;
        anyhow::ensure!(
            authority.tool_ceiling == ManagedServerToolCeiling::MetaOnly
                && authority.tool_root.is_none()
                && stored.is_some_and(|stored| {
                    Some(stored.node_did.as_str()) == status.node_did.as_deref()
                        && stored.tool_ceiling == gents_service::args::ToolCeilingArg::MetaOnly
                        && stored.tool_root.is_none()
                        && !stored.document_acp.is_local()
                }),
            "The waiting Vera backup does not match the reviewed local setup."
        );
        return Ok(());
    }
    let expected_root = authority
        .tool_root
        .as_ref()
        .map(|path| path.to_string_lossy().into_owned());
    if expected_did.is_none()
        || status.node_did.as_deref() != expected_did.as_deref()
        || status.effective_tool_ceiling != Some(authority.tool_ceiling)
        || status.effective_tool_root.as_deref() != expected_root.as_deref()
    {
        anyhow::bail!(
            "native runtime readiness did not match the initialized identity and reviewed host authority (live did={:?} ceiling={:?} root={:?}; expected did={:?} ceiling={:?} root={:?})",
            status.node_did,
            status.effective_tool_ceiling,
            status.effective_tool_root,
            expected_did,
            Some(authority.tool_ceiling),
            expected_root
        );
    }
    Ok(())
}

pub(super) fn suggested_tool_root() -> Option<String> {
    dirs::home_dir()
        .and_then(|path| std::fs::canonicalize(path).ok())
        .map(|path| path.to_string_lossy().into_owned())
}
