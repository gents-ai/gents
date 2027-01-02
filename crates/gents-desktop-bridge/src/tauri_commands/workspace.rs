use gents_store::client_error::BridgeError;
use std::path::Path;

use serde::Serialize;
use tauri::State;

use crate::state::{local_node, DesktopAppState};

const MAX_ENTRIES: usize = 500;

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceEntryView {
    pub name: String,
    #[cfg_attr(feature = "typegen", ts(type = "\"dir\" | \"file\""))]
    pub kind: &'static str,
    pub size: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceListingView {
    pub root: String,
    pub subpath: String,
    pub entries: Vec<WorkspaceEntryView>,
    pub truncated: bool,
}

#[tauri::command]
pub fn desktop_workspace_list(
    node_did: String,
    subpath: Option<String>,
    state: State<'_, DesktopAppState>,
) -> Result<WorkspaceListingView, BridgeError> {
    let (config, _) = local_node(&state, &node_did)?;
    let root = config
        .tool_root
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            BridgeError::untyped("this agent has no tool root configured (meta-only ceiling)")
        })?;
    let root = Path::new(root).canonicalize().map_err(|error| {
        BridgeError::untyped(format!("tool root {root} is not accessible: {error}"))
    })?;
    let subpath = subpath.unwrap_or_default();
    let requested = if subpath.trim().is_empty() {
        root.clone()
    } else {
        root.join(subpath.trim_matches('/'))
    };
    let target = requested.canonicalize().map_err(|error| {
        BridgeError::untyped(format!("cannot open {}: {error}", requested.display()))
    })?;
    if !target.starts_with(&root) {
        return Err(BridgeError::untyped("path escapes the workspace root"));
    }

    let mut entries = Vec::new();
    let mut truncated = false;
    let read_dir = std::fs::read_dir(&target).map_err(|error| {
        BridgeError::untyped(format!("cannot list {}: {error}", target.display()))
    })?;
    for entry in read_dir.flatten() {
        if entries.len() >= MAX_ENTRIES {
            truncated = true;
            break;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let kind = if file_type.is_dir() { "dir" } else { "file" };
        let size = (kind == "file")
            .then(|| entry.metadata().ok().map(|meta| meta.len()))
            .flatten();
        entries.push(WorkspaceEntryView { name, kind, size });
    }
    entries.sort_by(|left, right| {
        (left.kind != "dir", left.name.to_lowercase())
            .cmp(&(right.kind != "dir", right.name.to_lowercase()))
    });

    let display_subpath = target
        .strip_prefix(&root)
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    Ok(WorkspaceListingView {
        root: root.display().to_string(),
        subpath: display_subpath,
        entries,
        truncated,
    })
}
