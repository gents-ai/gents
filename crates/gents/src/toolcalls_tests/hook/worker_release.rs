use super::*;
use crate::runtime::agent::worker_capacity::{RequestGuard, WorkerCapacity, WorkerTicket};
use futures::FutureExt;
use tokio_util::sync::CancellationToken;

/// A worker belongs to its request, not to the last holder of a handle to it:
/// a hook clone a background owner keeps past the request's end holds no
/// worker, so a level of one worker still admits the next request
/// (Lean `WorkerCapacity.release`).
#[tokio::test]
async fn a_background_owner_keeping_the_hook_past_the_request_holds_no_worker() {
    let node_db = gents_store::test_support::TestStore::start(
        "background-owner-keeping-the-hook-",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node = node_db.node.clone();
    let capacity = WorkerCapacity::new(1, 1);
    let ticket = WorkerTicket::new("request-a", "generation-a");
    let mut request = Some(RequestGuard::Unbound(
        capacity
            .acquire_unbound(&CancellationToken::new())
            .await
            .expect("the level's only worker is free"),
    ));
    RequestGuard::bind_claim(&mut request, ticket.clone()).expect("the claim binds the ticket");
    let lease = request
        .as_ref()
        .and_then(RequestGuard::lease)
        .cloned()
        .expect("a running request holds its lease");
    let hook = signed_hook(&node, FailurePolicy::default())
        .await
        .with_request_worker(Some(
            lease.clone() as Arc<dyn gents_loop::session_hook::RequestWorker>
        ));
    assert!(capacity.holds_a_worker(&ticket), "the request works");

    // The background owner keeps a hook clone, as the foreground handoff and
    // the background dispatcher do, and the request ends: only the clone is
    // left holding anything.
    let background_owner = hook.clone();
    drop(request);
    drop(lease);
    assert!(
        !capacity.holds_a_worker(&ticket),
        "the request's end, not the last handle to it, gives the worker back"
    );

    let next = WorkerTicket::new("request-b", "generation-b");
    let mut admitted = Some(RequestGuard::Unbound(
        capacity
            .acquire_unbound(&CancellationToken::new())
            .now_or_never()
            .expect("the level admits its next request")
            .expect("an uncancelled acquisition is never cancelled"),
    ));
    RequestGuard::bind_claim(&mut admitted, next.clone()).expect("the claim binds the ticket");
    assert!(
        capacity.holds_a_worker(&next),
        "the next request on the level takes the worker the backgrounded one gave back"
    );

    drop(background_owner);
    node.shutdown().await.expect("shut down test node");
}
