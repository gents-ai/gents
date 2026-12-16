//! Returning one reviewed file to the version before the edits under review.

use std::io::{Read as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use anyhow::{Context, Result};
use base64::Engine as _;
use gents_fs_runner::beneath::{
    Access, Aside, BeneathError, Intent, Located, Placed, RootDir, Swapped,
};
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
#[cfg_attr(
    test,
    derive(serde::Deserialize, serde::Serialize),
    serde(rename_all = "snake_case")
)]
pub enum Disk {
    Missing,
    Recorded,
    Other,
}

/// Lean `ReviewUndo.observe`.
pub fn observe(found: bool, same_bytes: bool, same_mode: bool) -> Disk {
    if !found {
        Disk::Missing
    } else if same_bytes && same_mode {
        Disk::Recorded
    } else {
        Disk::Other
    }
}

/// Lean `ReviewUndo.Settle`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(serde::Serialize), serde(rename_all = "snake_case"))]
pub enum Settle {
    Discard,
    PutBack,
}

/// Lean `ReviewUndo.pulled`.
pub fn pulled(expected: bool, place_taken: bool) -> Settle {
    if expected || place_taken {
        Settle::Discard
    } else {
        Settle::PutBack
    }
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
    let before = retained(access, &request.node_did, first, Side::Before).await?;
    let last_version = match &last.change.after {
        FileImageMetadata::File { content_hash } => Expected::File {
            content_hash: content_hash.clone(),
            unix_mode: retained(access, &request.node_did, last, Side::After)
                .await?
                .and_then(|after| after.unix_mode),
        },
        _ => Expected::Missing,
    };
    let mut input = UndoInput {
        on_this_device,
        agent_working: review.working,
        shown_latest: last.tool_call_doc_id == request.through,
        continuous: continuous(access, &request.node_did, &edits).await?,
        before: recorded(&first.change.before),
        after: recorded(&last.change.after),
        disk: Disk::Other,
    };
    let (root, path) = (last.change.root.clone(), last.change.path.clone());
    let decision = nuclei::task::spawn_blocking(move || {
        let target = on_this_device.then(|| locate(&root, &path).ok()).flatten();
        if let Some(target) = &target {
            input.disk = disk(target, &last_version);
        }
        let decision = decide(input);
        let done = match (decision, &target, &before) {
            (UndoDecision::Restore, Some(target), Some(before)) => {
                restore(target, before, &last_version)?
            }
            (UndoDecision::Remove, Some(target), _) => remove(target, &last_version)?,
            _ => true,
        };
        Ok::<_, BeneathError>(if done {
            decision
        } else {
            UndoDecision::RefuseChangedSince
        })
    })
    .await?;
    match decision {
        UndoDecision::Restore => Ok(ReviewUndone::Restored),
        UndoDecision::Remove => Ok(ReviewUndone::Removed),
        UndoDecision::Nothing => Ok(ReviewUndone::Unchanged),
        refused => Err(refusal(refused).into()),
    }
}

/// Whether each edit began at the version the one before it left, bytes and
/// permission bits both: a mode a person set between two edits is their change.
async fn continuous(
    access: &ConfigAccess,
    node_did: &str,
    edits: &[&ReviewedEdit],
) -> Result<bool> {
    for pair in edits.windows(2) {
        if pair[0].change.after != pair[1].change.before {
            return Ok(false);
        }
        if matches!(pair[0].change.after, FileImageMetadata::File { .. }) {
            let left = retained(access, node_did, pair[0], Side::After).await?;
            let right = retained(access, node_did, pair[1], Side::Before).await?;
            if left.and_then(|image| image.unix_mode) != right.and_then(|image| image.unix_mode) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

struct Retained {
    bytes: Vec<u8>,
    unix_mode: Option<u32>,
}

/// The version the last edit under review left.
enum Expected {
    Missing,
    File {
        content_hash: String,
        unix_mode: Option<u32>,
    },
}

#[derive(Clone, Copy)]
enum Side {
    Before,
    After,
}

async fn retained(
    access: &ConfigAccess,
    node_did: &str,
    edit: &ReviewedEdit,
    side: Side,
) -> Result<Option<Retained>> {
    let metadata = match side {
        Side::Before => &edit.change.before,
        Side::After => &edit.change.after,
    };
    let FileImageMetadata::File { content_hash: seen } = metadata else {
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
    .map(|change| match side {
        Side::Before => change.before,
        Side::After => change.after,
    });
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
    RootDir::open(Path::new(root))?
        .without_links()
        .locate_relative(Path::new(path), Intent::Create)
}

fn read_with_mode(file: &mut std::fs::File) -> std::io::Result<(Vec<u8>, u32)> {
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok((bytes, file.metadata()?.permissions().mode() & 0o7777))
}

/// Whether `version` is `expected`; an entry that cannot be read as a regular
/// file, such as a link put in the file's place, is not.
fn holds(version: &Aside, expected: &Expected) -> bool {
    version.read().is_ok_and(|found| is(&found, expected))
}

fn is(found: &(Vec<u8>, u32), expected: &Expected) -> bool {
    match expected {
        Expected::File {
            content_hash: hash,
            unix_mode,
        } => content_hash(&found.0) == *hash && unix_mode.is_none_or(|mode| mode == found.1),
        Expected::Missing => false,
    }
}

fn disk(target: &Located, expected: &Expected) -> Disk {
    let found = target.open(Access::Read).and_then(|mut file| {
        read_with_mode(&mut file).map_err(|source| BeneathError::Io {
            path: target.path(),
            source,
        })
    });
    match found {
        Err(error) if error.is_not_found() => observe(false, false, false),
        Ok(found) => match expected {
            Expected::File {
                content_hash: hash,
                unix_mode,
            } => observe(
                true,
                content_hash(&found.0) == *hash,
                unix_mode.is_none_or(|mode| mode == found.1),
            ),
            Expected::Missing => observe(true, false, false),
        },
        Err(_) => observe(true, false, false),
    }
}

/// Puts `before` in the file's place where the place still holds `last`
/// (Lean `ReviewUndo.pulled`, `tla/ReviewUndoReplace.tla`); false when
/// someone changed the file, which is then left as they left it.
fn restore(target: &Located, before: &Retained, last: &Expected) -> Result<bool, BeneathError> {
    let mode = before.unix_mode.or(match last {
        Expected::File { unix_mode, .. } => *unix_mode,
        Expected::Missing => None,
    });
    let ours = target.stage(|file| {
        file.write_all(&before.bytes)
            .and_then(|()| match mode {
                Some(mode) => file.set_permissions(std::fs::Permissions::from_mode(mode)),
                None => Ok(()),
            })
            .map_err(|source| BeneathError::Io {
                path: target.path(),
                source,
            })
    })?;
    if matches!(last, Expected::Missing) {
        return place_or_discard(target, ours);
    }
    let ours_seen = (ours.identity()?, ours.read()?);
    match target.swap_in(ours)? {
        Swapped::Out(previous) => {
            if pulled(holds(&previous, last), false) == Settle::Discard {
                previous.discard()?;
                return Ok(true);
            }
            let mut held = Vec::new();
            let mut taken = false;
            match target.take()? {
                None => taken = true,
                Some(back) => {
                    let unchanged = back.identity().is_ok_and(|id| id == ours_seen.0)
                        && back.read().is_ok_and(|found| found == ours_seen.1);
                    match pulled(unchanged, false) {
                        Settle::Discard => back.discard()?,
                        Settle::PutBack => held.push(back),
                    }
                }
            }
            held.push(previous);
            put_back(target, held, taken)?;
            Ok(false)
        }
        Swapped::Empty(ours) => {
            ours.discard()?;
            Ok(false)
        }
        Swapped::Unsupported(ours) => {
            let Some(previous) = target.take()? else {
                ours.discard()?;
                return Ok(false);
            };
            if pulled(holds(&previous, last), false) == Settle::Discard {
                previous.discard()?;
                return place_or_discard(target, ours);
            }
            ours.discard()?;
            put_back(target, vec![previous], false)?;
            Ok(false)
        }
    }
}

/// Removes the file where it still holds `last`; false when someone changed
/// it, which is then left as they left it.
fn remove(target: &Located, last: &Expected) -> Result<bool, BeneathError> {
    let Some(previous) = target.take()? else {
        return Ok(false);
    };
    if pulled(holds(&previous, last), false) == Settle::Discard {
        previous.discard()?;
        return Ok(true);
    }
    put_back(target, vec![previous], false)?;
    Ok(false)
}

fn place_or_discard(target: &Located, version: Aside) -> Result<bool, BeneathError> {
    match target.place(version)? {
        Placed::Placed => Ok(true),
        Placed::Taken(version) => {
            version.discard()?;
            Ok(false)
        }
    }
}

/// Returns the versions Undo pulled out, newest first, each only into an
/// empty place.
fn put_back(target: &Located, held: Vec<Aside>, mut taken: bool) -> Result<(), BeneathError> {
    for version in held {
        match pulled(false, taken) {
            Settle::Discard => version.discard()?,
            Settle::PutBack => {
                place_or_discard(target, version)?;
                taken = true;
            }
        }
    }
    Ok(())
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
    fn disk_observations_match_the_lean_model() {
        gents_lean_vocab::families::review_undo_observe::replay(|case| {
            observe(case.found, case.same_bytes, case.same_mode)
        });
    }

    #[test]
    fn pulled_versions_are_settled_as_the_lean_model_does() {
        gents_lean_vocab::families::review_undo_pulled::replay(|case| {
            pulled(case.expected, case.place_taken)
        });
    }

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
