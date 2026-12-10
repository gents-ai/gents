//! The interleavings of TLA+ `HeldAudienceReads`, driven step by step on one
//! thread: a gated status read stays unanswered until the test opens it, and
//! the other readers run until they can make no progress.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use gents_protocol::delegation_audience::{CredentialAnswer, ReportedDelegationAudience};
use nuclei::sync::Notify;

use crate::config_client::GraphqlEndpoint;
use crate::test_support::doubles::{
    test_delegation_audience as audience, ScriptedAudienceAnswer as Answer,
    ScriptedAudienceResolver as Scripted,
};

async fn home(answers: Vec<Answer>) -> Arc<Scripted> {
    Arc::new(Scripted {
        node: nuclei::task::spawn_blocking(|| crate::test_support::test_identity("ordered-home"))
            .join()
            .await
            .unwrap(),
        answers: Mutex::new(answers.into()),
        entered: Notify::new(),
        reads: AtomicUsize::new(0),
    })
}

async fn endpoint(home: &Arc<Scripted>, held: u64) -> GraphqlEndpoint {
    let user = nuclei::task::spawn_blocking(|| crate::test_support::test_identity("ordered-user"))
        .join()
        .await
        .unwrap();
    let capability = crate::identity::NodeIdentity::client_signing_capability(&user).unwrap();
    GraphqlEndpoint::as_principal("http://127.0.0.1:9/api/v0/graphql", capability.did())
        .with_client_signing_capability(capability)
        .unwrap()
        .with_reported_delegation_audience(ReportedDelegationAudience::Named(audience(held)))
        .unwrap()
        .with_audience_resolver(crate::identity::NodeIdentity::did(&home.node), home.clone())
        .with_device_clock_for_test(Arc::new(|| 1_000))
}

/// Lets every other task on this thread run until none can go on.
async fn settle() {
    for _ in 0..64 {
        nuclei::task::yield_now().await;
    }
}

fn refused() -> CredentialAnswer {
    CredentialAnswer::of_status(403)
}

#[nuclei::test(threads = 0)]
async fn a_read_answered_late_never_replaces_a_read_that_started_after_it() {
    let gate = Arc::new(Notify::new());
    let home = home(vec![
        Answer {
            audience: 2,
            provider_time: None,
            gate: Some(gate.clone()),
        },
        Answer {
            audience: 3,
            provider_time: None,
            gate: None,
        },
    ])
    .await;
    let endpoint = endpoint(&home, 1).await;
    let first = nuclei::spawn({
        let endpoint = endpoint.clone();
        let presented = endpoint.delegation_audience.record();
        async move { endpoint.recovers(refused(), &presented).await }
    });
    home.entered.notified().await;
    let second = nuclei::spawn({
        let endpoint = endpoint.clone();
        let presented = endpoint.delegation_audience.record();
        async move { endpoint.recovers(refused(), &presented).await }
    });
    settle().await;
    assert_eq!(
        home.reads.load(Ordering::SeqCst),
        1,
        "the second read waits for the first to be kept"
    );
    gate.notify_one();
    assert!(
        first.join().await.unwrap().unwrap(),
        "the first request resends"
    );
    assert!(
        second.join().await.unwrap().unwrap(),
        "the second request resends"
    );
    assert_eq!(home.reads.load(Ordering::SeqCst), 2);
    assert_eq!(
        endpoint.delegation_audience.get(),
        Some(audience(3)),
        "the newest status is the one kept, and what both resends mint for"
    );
}

#[nuclei::test(threads = 0)]
async fn a_clock_read_answered_late_never_replaces_a_later_one() {
    let gate = Arc::new(Notify::new());
    let home = home(vec![
        Answer {
            audience: 1,
            provider_time: Some(100),
            gate: Some(gate.clone()),
        },
        Answer {
            audience: 1,
            provider_time: Some(50_000),
            gate: None,
        },
    ])
    .await;
    let endpoint = endpoint(&home, 1).await;
    let dating = nuclei::spawn({
        let endpoint = endpoint.clone();
        async move { endpoint.home_time().await }
    });
    home.entered.notified().await;
    let recovering = nuclei::spawn({
        let endpoint = endpoint.clone();
        let presented = endpoint.delegation_audience.record();
        async move { endpoint.recovers(refused(), &presented).await }
    });
    settle().await;
    gate.notify_one();
    assert_eq!(
        dating.join().await.unwrap(),
        100,
        "dated at the status it read"
    );
    recovering.join().await.unwrap().unwrap();
    let (clock, _) = endpoint.delegation_audience.minting_clock();
    assert_eq!(
        clock.map(|clock| clock.provider_at_read),
        Some(50_000),
        "the clock of the later read is kept"
    );
}

#[nuclei::test(threads = 0)]
async fn a_dropped_read_keeps_nothing_and_frees_the_status_lock() {
    let gate = Arc::new(Notify::new());
    let home = home(vec![
        Answer {
            audience: 2,
            provider_time: None,
            gate: Some(gate.clone()),
        },
        Answer {
            audience: 3,
            provider_time: None,
            gate: None,
        },
    ])
    .await;
    let endpoint = endpoint(&home, 1).await;
    let dropped = nuclei::spawn({
        let endpoint = endpoint.clone();
        let presented = endpoint.delegation_audience.record();
        async move { endpoint.recovers(refused(), &presented).await }
    });
    home.entered.notified().await;
    dropped.abort();
    assert!(dropped.join().await.unwrap_err().is_cancelled());
    let presented = endpoint.delegation_audience.record();
    assert!(endpoint.recovers(refused(), &presented).await.unwrap());
    assert_eq!(endpoint.delegation_audience.get(), Some(audience(3)));
    gate.notify_one();
    settle().await;
    assert_eq!(
        endpoint.delegation_audience.get(),
        Some(audience(3)),
        "the dropped read's late answer is kept by no one"
    );
}

/// TLA+ `HeldAudienceReads` `Queued`: two requests minted for the audience the
/// home left are refused; the second waits while the first reads and keeps
/// the new audience, so its own read changes nothing. It is sent again all
/// the same, since what it presented is not what is kept.
#[nuclei::test(threads = 0)]
async fn a_refusal_queued_behind_another_is_sent_again_with_the_newest_audience() {
    let gate = Arc::new(Notify::new());
    let home = home(vec![
        Answer {
            audience: 2,
            provider_time: None,
            gate: Some(gate.clone()),
        },
        Answer {
            audience: 2,
            provider_time: None,
            gate: None,
        },
        Answer {
            audience: 2,
            provider_time: None,
            gate: None,
        },
    ])
    .await;
    let endpoint = endpoint(&home, 1).await;
    let first = nuclei::spawn({
        let endpoint = endpoint.clone();
        let presented = endpoint.delegation_audience.record();
        async move { endpoint.recovers(refused(), &presented).await }
    });
    home.entered.notified().await;
    let second = nuclei::spawn({
        let endpoint = endpoint.clone();
        let presented = endpoint.delegation_audience.record();
        async move { endpoint.recovers(refused(), &presented).await }
    });
    settle().await;
    gate.notify_one();
    assert!(
        first.join().await.unwrap().unwrap(),
        "the first request resends"
    );
    assert!(
        second.join().await.unwrap().unwrap(),
        "the request queued behind it resends"
    );
    assert_eq!(home.reads.load(Ordering::SeqCst), 2);
    assert_eq!(endpoint.delegation_audience.get(), Some(audience(2)));
    let presented = endpoint.delegation_audience.record();
    assert!(
        !endpoint.recovers(refused(), &presented).await.unwrap(),
        "a request minted for the audience kept is told"
    );
}
