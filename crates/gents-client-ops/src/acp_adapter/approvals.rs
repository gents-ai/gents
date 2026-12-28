//! Local `plugin_approval` listener heartbeat and `session/request_permission`
//! bridge. Fail-closed under Lean `AcpAdapter.resolvePermission`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gents_protocol::operations::pack::BindAccess;
use gents_session::plugin_approval::{self as approval, workspace::BindingAction, Answer, Request};
use nuclei::sync::{mpsc, oneshot, watch};
use rapidhash::RapidHashSet;

use super::decision::{resolve_permission, PermissionOutcome, ToolStatus};
use super::turn::ActiveTurnControl;
use super::wire::{
    PermissionOption, PermissionOptionKind, PermissionResponseOutcome, PermissionToolCall,
    RequestPermissionParams, RequestPermissionResult, ToolKind,
};

const APPROVAL_HEARTBEAT: Duration = Duration::from_secs(5);
const APPROVAL_POLL: Duration = Duration::from_millis(50);

pub(super) struct PermissionDispatch {
    pub(super) session_id: String,
    pub(super) turn_gen: u64,
    pub(super) params: RequestPermissionParams,
    pub(super) reply: oneshot::Sender<Result<RequestPermissionResult, String>>,
}

/// Renews `.listening` in `home` on a 5s heartbeat for the adapter's lifetime
/// so `plugin_approval::ask` does not time out while a user reads a permission
/// prompt. Cancelled when dropped.
pub(super) struct ApprovalHeartbeat {
    _task: nuclei::Task<()>,
}

impl ApprovalHeartbeat {
    pub(super) fn start(home: PathBuf) -> Self {
        let task = nuclei::spawn(async move {
            let mut ticker = nuclei::time::interval(APPROVAL_HEARTBEAT);
            ticker.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                let home_mark = home.clone();
                let res =
                    nuclei::task::spawn_blocking(move || approval::mark_listening(&home_mark))
                        .await;
                if let Err(error) = res {
                    tracing::warn!(%error, "ACP approval listener mark failed");
                }
            }
        });
        Self { _task: task }
    }
}

async fn wait_flag(rx: &mut watch::Receiver<bool>) {
    let _ = rx.wait_for(|value| *value).await;
}

/// Watches `home`'s approval queue for requests strictly scoped to `session_id`
/// while a prompt turn runs, decoupled from `request::wait`. Stops when
/// `turn_ended` becomes true, when cancelled (after denying any in-flight
/// prompt), or when the permission channel closes.
pub(super) async fn run_turn_approvals(
    home: PathBuf,
    session_id: String,
    control: Arc<ActiveTurnControl>,
    mut cancel_rx: watch::Receiver<bool>,
    mut turn_ended_rx: watch::Receiver<bool>,
    permission_tx: mpsc::Sender<PermissionDispatch>,
) {
    let mut asked: RapidHashSet<String> = RapidHashSet::default();
    let mut poll = nuclei::time::interval(APPROVAL_POLL);
    poll.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Skip);

    loop {
        if *turn_ended_rx.borrow() {
            return;
        }
        let home_read = home.clone();
        let pending = match nuclei::task::spawn_blocking(move || {
            approval::pending_requests(&home_read)
        })
        .await
        {
            Ok(requests) => requests,
            Err(error) => {
                tracing::warn!(%error, "ACP approval queue read failed");
                Vec::new()
            }
        };

        for req in pending {
            if req.session_id.as_deref() != Some(session_id.as_str()) {
                continue;
            }
            if !asked.insert(req.id.clone()) {
                continue;
            }
            handle_one_approval(
                &home,
                &session_id,
                &req,
                &control,
                &mut cancel_rx,
                &mut turn_ended_rx,
                &permission_tx,
            )
            .await;
        }

        nuclei::select! {
            _ = poll.tick() => {}
            () = wait_flag(&mut turn_ended_rx) => return,
        }
    }
}

async fn handle_one_approval(
    home: &Path,
    session_id: &str,
    req: &Request,
    control: &Arc<ActiveTurnControl>,
    cancel_rx: &mut watch::Receiver<bool>,
    turn_ended_rx: &mut watch::Receiver<bool>,
    permission_tx: &mpsc::Sender<PermissionDispatch>,
) {
    if control.is_cancelled() {
        write_decision(home, &req.id, Answer::Deny).await;
        return;
    }

    let offered = req.answers();
    let params = RequestPermissionParams {
        session_id: session_id.to_owned(),
        tool_call: PermissionToolCall {
            tool_call_id: format!("approval:{}", req.id),
            title: req.prompt(),
            kind: approval_tool_kind(req),
            status: ToolStatus::Pending,
        },
        options: build_permission_options(&offered),
    };

    let (reply_tx, reply_rx) = oneshot::channel();
    let outcome = if permission_tx
        .send(PermissionDispatch {
            session_id: session_id.to_owned(),
            turn_gen: control.turn_gen(),
            params,
            reply: reply_tx,
        })
        .await
        .is_err()
    {
        PermissionOutcome::TransportError
    } else {
        let remaining = remaining_until_expiry(req.expires_at_ms);
        nuclei::select! {
            response = reply_rx => match response {
                Ok(Ok(result)) => classify_permission_response(result.outcome),
                Ok(Err(_)) | Err(_) => PermissionOutcome::TransportError,
            },
            () = wait_flag(cancel_rx) => PermissionOutcome::Cancelled,
            () = wait_flag(turn_ended_rx) => PermissionOutcome::Cancelled,
            _ = nuclei::time::sleep(remaining) => PermissionOutcome::Cancelled,
        }
    };

    // Re-check cancellation right before committing a decision so a racing
    // client reply can never grant permission after `session/cancel` or EOF.
    let outcome = if control.is_cancelled() {
        PermissionOutcome::Cancelled
    } else {
        outcome
    };
    let option_offered = outcome
        .requested_answer()
        .is_some_and(|answer| req.allows_answer(answer));
    let decided: Answer = resolve_permission(outcome, option_offered).into();
    write_decision(home, &req.id, decided).await;
}

async fn write_decision(home: &Path, approval_id: &str, answer: Answer) {
    let home_decide = home.to_path_buf();
    let id = approval_id.to_owned();
    let res =
        nuclei::task::spawn_blocking(move || approval::decide(&home_decide, &id, answer)).await;
    if let Err(error) = res {
        tracing::warn!(approval_id, ?answer, %error, "ACP approval decision write failed");
    }
}

fn remaining_until_expiry(expires_at_ms: u64) -> Duration {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        });
    Duration::from_millis(expires_at_ms.saturating_sub(now_ms))
}

fn approval_tool_kind(req: &Request) -> ToolKind {
    if req.command().is_some() {
        return ToolKind::Execute;
    }
    if matches!(
        req.binding().map(|binding| &binding.action),
        Some(BindingAction::FileMutation { .. })
    ) {
        return ToolKind::Edit;
    }
    match req.filesystem().map(|file| file.access) {
        Some(BindAccess::Read) => ToolKind::Read,
        Some(BindAccess::ReadWrite) => ToolKind::Edit,
        None => ToolKind::Other,
    }
}

fn build_permission_options(offered: &[Answer]) -> Vec<PermissionOption> {
    offered
        .iter()
        .map(|answer| match answer {
            Answer::Once => PermissionOption {
                option_id: "once".to_owned(),
                name: "Allow once".to_owned(),
                kind: PermissionOptionKind::AllowOnce,
            },
            Answer::AlwaysPath => PermissionOption {
                option_id: "always_path".to_owned(),
                name: "Always allow this path".to_owned(),
                kind: PermissionOptionKind::AllowAlways,
            },
            Answer::AlwaysFolder => PermissionOption {
                option_id: "always_folder".to_owned(),
                name: "Always allow this folder".to_owned(),
                kind: PermissionOptionKind::AllowAlways,
            },
            Answer::AlwaysInvocation => PermissionOption {
                option_id: "always_invocation".to_owned(),
                name: "Always allow this command".to_owned(),
                kind: PermissionOptionKind::AllowAlways,
            },
            Answer::Deny => PermissionOption {
                option_id: "deny".to_owned(),
                name: "Reject".to_owned(),
                kind: PermissionOptionKind::RejectOnce,
            },
        })
        .collect()
}

fn classify_permission_response(outcome: PermissionResponseOutcome) -> PermissionOutcome {
    match outcome {
        PermissionResponseOutcome::Cancelled => PermissionOutcome::Cancelled,
        PermissionResponseOutcome::Selected { option_id } => match option_id.as_str() {
            "once" => PermissionOutcome::SelectedOnce,
            "always_path" => PermissionOutcome::SelectedAlwaysPath,
            "always_folder" => PermissionOutcome::SelectedAlwaysFolder,
            "always_invocation" => PermissionOutcome::SelectedAlwaysInvocation,
            "deny" => PermissionOutcome::SelectedDeny,
            _ => PermissionOutcome::SelectedUnknown,
        },
    }
}
