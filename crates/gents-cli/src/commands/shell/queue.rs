//! The person's queued messages in each open session, read with the session's other reads.

use gents_observe::client_projection::store::ClientStore;
use gents_protocol::request_admission::AgentRequestAdmissionRecord;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_session::request::lifecycle::{
    pending_steer_edit, pending_user_queue, submit_pending_user_edit, submit_pending_user_steer,
    PendingMessageEdit, PendingQueueEdit, PendingQueueSnapshot, SteeredMessage,
};
use gents_shell::source::{QueueChange, Queued};
use gents_store::config_client::ConfigAccess;

/// A change asked before the session's queue was read.
pub(super) const NOT_READ: &str = "The queue is still loading. Try again.";

/// A read of a session's queue: the queue as its owner holds it, which a change is fenced on, and
/// the entries the shell shows.
pub(super) type Read = (PendingQueueSnapshot, Vec<Queued>);

/// The session's queue, read once the node shows a request of it waiting behind a running or
/// starting turn, and again on each change of the sessions while the tab was last told some or a
/// request waits. `told` is whether the tab was last told any, none before the first read.
pub(super) async fn read(
    access: &ConfigAccess,
    node: &str,
    observed: &ClientStore,
    session: &str,
    requester: Option<&str>,
    told: Option<bool>,
    sessions: bool,
) -> Option<Result<Read, String>> {
    let requests = observed.requests_for_session_for_node(session, node);
    let mut states = requests.iter().filter_map(|row| row.lifecycle_state);
    let running = states.any(RequestLifecycleState::is_unsettled_execution);
    let pending = requests
        .iter()
        .filter(|row| row.lifecycle_state == Some(RequestLifecycleState::Pending))
        .count();
    let waiting = pending > usize::from(!running);
    let due = match told {
        None => waiting,
        Some(shown) => sessions && (waiting || shown),
    };
    if !due {
        return None;
    }
    let read = pending_user_queue(access, node, session, requester?).await;
    let read = read.map(|snapshot| {
        let shown = shown(&snapshot, running);
        (snapshot, shown)
    });
    Some(read.map_err(|error| format!("{error:#}")))
}

/// The entries the person may change. With no execution holding the session, the head is
/// starting, not waiting.
fn shown(snapshot: &PendingQueueSnapshot, running: bool) -> Vec<Queued> {
    let waiting = snapshot.entries.iter().skip(usize::from(!running));
    waiting
        .filter(|entry| entry.editable)
        .map(|entry| Queued {
            request_doc_id: entry.request_doc_id.clone(),
            request_id: entry.request_id.clone(),
            text: entry.content.clone(),
            skills: entry.selected_skill_ids.clone(),
            attachments: entry.attachments.len(),
            steering: !entry.steerable,
        })
        .collect()
}

/// `change` of the queued message `request_doc_id`, made against `known`, the queue its tab was
/// told: the owner refuses it once the queue changed since.
pub(super) async fn change(
    access: &ConfigAccess,
    node: &str,
    session: &str,
    known: &PendingQueueSnapshot,
    request_doc_id: &str,
    change: &QueueChange,
) -> Result<(), String> {
    let failed = |error: anyhow::Error| format!("{error:#}");
    let signer = crate::request_helpers::client_signer(access).map_err(failed)?;
    let admission = AgentRequestAdmissionRecord::client(signer.did());
    let expected = known
        .entries
        .iter()
        .map(|entry| entry.request_doc_id.clone());
    let expected: Vec<_> = expected.collect();
    let edit = |messages| PendingQueueEdit {
        expected_request_doc_ids: expected.clone(),
        selected_request_doc_ids: vec![request_doc_id.to_string()],
        messages,
    };
    let receipt = match change {
        QueueChange::Rewrite(content) => {
            let message = PendingMessageEdit {
                authored_input: None,
                request_doc_id: request_doc_id.to_string(),
                content: content.clone(),
            };
            let edit = edit(vec![message]);
            submit_pending_user_edit(access, &signer, admission, node, session, edit).await
        }
        QueueChange::Remove => {
            let edit = edit(Vec::new());
            submit_pending_user_edit(access, &signer, admission, node, session, edit).await
        }
        QueueChange::SteerNow => {
            let edit =
                pending_steer_edit(known, expected.clone(), request_doc_id).map_err(failed)?;
            let steered = SteeredMessage {
                expected_turn_doc_id: None,
                request_doc_id,
                request_id: None,
            };
            submit_pending_user_steer(access, &signer, admission, node, session, edit, steered)
                .await
        }
    };
    receipt.map(drop).map_err(failed)
}
