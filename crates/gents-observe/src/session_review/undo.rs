//! Returning one reviewed file to the version before the edits under review.

use std::io::Write as _;
use std::path::Path;

use anyhow::{Context, Result};
use base64::Engine as _;
use gents_fs_runner::beneath::{BeneathError, Intent, Located, RootDir};
use gents_protocol::file_changes::{content_hash, FileImage};
use gents_protocol::file_inventory::FileImageMetadata;
use gents_protocol::session_review::{ReviewUndoRequest, ReviewUndone, ReviewedEdit};
use gents_store::client_error::{BridgeError, BridgeErrorCode};
use gents_store::config_client::ConfigAccess;

/// Lean `ReviewUndo.Recorded`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(serde::Deserialize), serde(rename_all = "snake_case"))]
pub enum Recorded {
    Missing,
    File,
    Unavailable,
}

/// Lean `ReviewUndo.Disk`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(serde::Deserialize), serde(rename_all = "snake_case"))]
pub enum Disk {
    Missing,
    Recorded,
    Other,
}

/// Lean `ReviewUndo.Input`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UndoInput {
    pub on_this_device: bool,
    pub agent_working: bool,
    pub shown_latest: bool,
    pub continuous: bool,
    pub before: Recorded,
    pub after: Recorded,
    pub disk: Disk,
}

/// Lean `ReviewUndo.Decision`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(serde::Serialize), serde(rename_all = "snake_case"))]
pub enum UndoDecision {
    Restore,
    Remove,
    Nothing,
    RefuseAnotherDevice,
    RefuseAgentWorking,
    RefuseNewerEdit,
    RefuseChangedBetween,
    RefuseNotRecorded,
    RefuseChangedSince,
}

/// Lean `ReviewUndo.undo`.
pub fn decide(input: UndoInput) -> UndoDecision {
    let untouched = matches!(
        (input.after, input.disk),
        (Recorded::File, Disk::Recorded) | (Recorded::Missing, Disk::Missing)
    );
    if !input.on_this_device {
        UndoDecision::RefuseAnotherDevice
    } else if input.agent_working {
        UndoDecision::RefuseAgentWorking
    } else if !input.shown_latest {
        UndoDecision::RefuseNewerEdit
    } else if !input.continuous {
        UndoDecision::RefuseChangedBetween
    } else if [input.before, input.after].contains(&Recorded::Unavailable) {
        UndoDecision::RefuseNotRecorded
    } else if !untouched {
        UndoDecision::RefuseChangedSince
    } else {
        match (input.before, input.after) {
            (Recorded::File, _) => UndoDecision::Restore,
            (_, Recorded::File) => UndoDecision::Remove,
            _ => UndoDecision::Nothing,
        }
    }
}

/// Undoes one file's edits from `request.from` onward. Every fact is read again
/// here; the request only names the first and last edit the person was shown.
pub async fn undo_file(
    access: &ConfigAccess,
    on_this_device: bool,
    request: &ReviewUndoRequest,
) -> Result<ReviewUndone> {
    let review = super::load_session_review(access, &request.node_did, &request.session_id).await?;
    let file = review
        .files
        .into_iter()
        .find(|file| file.path == request.path)
        .context(BridgeError::new(
            BridgeErrorCode::NotFound,
            "No recorded changes to this file were found.",
        ))?;
    let edits = file
        .edits
        .iter()
        .skip_while(|edit| edit.tool_call_doc_id != request.from)
        .collect::<Vec<_>>();
    let (Some(first), Some(last)) = (edits.first(), edits.last()) else {
        return Err(BridgeError::new(
            BridgeErrorCode::NotFound,
            "These changes to the file are no longer recorded.",
        )
        .into());
    };
    let before = retained_before(access, &request.node_did, first).await?;
    let mut input = UndoInput {
        on_this_device,
        agent_working: review.working,
        shown_latest: last.tool_call_doc_id == request.through,
        continuous: edits
            .windows(2)
            .all(|pair| pair[0].change.after == pair[1].change.before),
        before: recorded(&first.change.before),
        after: recorded(&last.change.after),
        disk: Disk::Other,
    };
    let after = last.change.after.clone();
    let (root, path) = (last.change.root.clone(), last.change.path.clone());
    let decision = nuclei::task::spawn_blocking(move || {
        let target = on_this_device.then(|| locate(&root, &path).ok()).flatten();
        if let Some(target) = &target {
            input.disk = disk(target, &after);
        }
        let decision = decide(input);
        match (decision, &target, &before) {
            (UndoDecision::Restore, Some(target), Some(before)) => write(target, before)?,
            (UndoDecision::Remove, Some(target), _) => target.remove()?,
            _ => {}
        }
        Ok::<_, BeneathError>(decision)
    })
    .await?;
    match decision {
        UndoDecision::Restore => Ok(ReviewUndone::Restored),
        UndoDecision::Remove => Ok(ReviewUndone::Removed),
        UndoDecision::Nothing => Ok(ReviewUndone::Unchanged),
        refused => Err(refusal(refused).into()),
    }
}

struct Retained {
    bytes: Vec<u8>,
    unix_mode: Option<u32>,
}

async fn retained_before(
    access: &ConfigAccess,
    node_did: &str,
    edit: &ReviewedEdit,
) -> Result<Option<Retained>> {
    let FileImageMetadata::File { content_hash: seen } = &edit.change.before else {
        return Ok(None);
    };
    let before = crate::client_file_review::tool_file_changes_on(
        access,
        node_did,
        &edit.session_id,
        &edit.request_id,
        &edit.tool_call_doc_id,
    )
    .await?
    .and_then(|recorded| {
        recorded
            .changes
            .into_iter()
            .find(|change| change.root == edit.change.root && change.path == edit.change.path)
    })
    .map(|change| change.before);
    let Some(FileImage::File {
        content_hash: stored,
        data,
        permissions,
        ..
    }) = before
    else {
        anyhow::bail!("the recorded version of this file is unavailable");
    };
    let bytes = base64::engine::general_purpose::STANDARD.decode(data)?;
    anyhow::ensure!(
        stored == *seen && content_hash(&bytes) == stored,
        "the recorded version of this file does not match its content"
    );
    Ok(Some(Retained {
        bytes,
        unix_mode: permissions.unix_mode,
    }))
}

fn recorded(image: &FileImageMetadata) -> Recorded {
    match image {
        FileImageMetadata::Missing {} => Recorded::Missing,
        FileImageMetadata::File { .. } => Recorded::File,
        FileImageMetadata::Unavailable { .. } => Recorded::Unavailable,
    }
}

fn locate(root: &str, path: &str) -> Result<Located, BeneathError> {
    RootDir::open(Path::new(root))?.locate_relative(Path::new(path), Intent::Create)
}

fn disk(target: &Located, after: &FileImageMetadata) -> Disk {
    match (target.read(), after) {
        (Err(error), _) if error.is_not_found() => Disk::Missing,
        (Ok(bytes), FileImageMetadata::File { content_hash: last })
            if content_hash(&bytes) == *last =>
        {
            Disk::Recorded
        }
        _ => Disk::Other,
    }
}

fn write(target: &Located, before: &Retained) -> Result<(), BeneathError> {
    use std::os::unix::fs::PermissionsExt as _;
    target.replace_with(|file| {
        file.write_all(&before.bytes)
            .and_then(|()| match before.unix_mode {
                Some(mode) => file.set_permissions(std::fs::Permissions::from_mode(mode)),
                None => Ok(()),
            })
            .map_err(|source| BeneathError::Io {
                path: target.path(),
                source,
            })
    })
}

fn refusal(decision: UndoDecision) -> BridgeError {
    let (code, message) = match decision {
        UndoDecision::RefuseAnotherDevice => (
            BridgeErrorCode::Unsupported,
            "These files are on another computer. Undo works only where the agent runs.",
        ),
        UndoDecision::RefuseAgentWorking => (
            BridgeErrorCode::InvalidArgument,
            "The agent is still working. Undo when it finishes.",
        ),
        UndoDecision::RefuseNewerEdit => (
            BridgeErrorCode::InvalidArgument,
            "The agent changed this file again. Review the new changes first.",
        ),
        UndoDecision::RefuseChangedBetween => (
            BridgeErrorCode::InvalidArgument,
            "Something else changed this file between the agent's edits. Undo would lose that work.",
        ),
        UndoDecision::RefuseNotRecorded => (
            BridgeErrorCode::InvalidArgument,
            "Gents has no saved copy of this file from before the edit.",
        ),
        _ => (
            BridgeErrorCode::InvalidArgument,
            "This file changed after the agent's last edit. Undo would lose that work.",
        ),
    };
    BridgeError::new(code, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_decisions_match_the_lean_model() {
        gents_lean_vocab::families::review_undo_undo_decision::replay(|case| {
            decide(UndoInput {
                on_this_device: case.on_this_device,
                agent_working: case.agent_working,
                shown_latest: case.shown_latest,
                continuous: case.continuous,
                before: case.before,
                after: case.after,
                disk: case.disk,
            })
        });
    }
}
