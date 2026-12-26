use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use events::{DocumentChange, DocumentChangeBatch};
use nuclei::sync::{oneshot, watch, Mutex};

use super::{
    observe_request_interrupt, observer_step, InterruptIntent, InterruptMarker, ObserverStep,
    OBSERVER_POLL_INTERVAL, OBSERVER_RETRY_INTERVAL, OBSERVER_SUBSCRIBED_FALLBACK_INTERVAL,
};
use crate::test_support::doubles::TestInterruptFeed;

const REQUEST: &str = "bae-request";
const AT: &str = "2026-09-23T03:03:34Z";

fn marker(passed: bool) -> Option<InterruptMarker> {
    Some(InterruptMarker {
        doc_id: REQUEST.into(),
        generation: i64::from(passed),
        interrupted_at: passed.then(|| AT.to_owned()),
    })
}

fn batch(doc_id: &str) -> DocumentChangeBatch {
    DocumentChangeBatch {
        changes: vec![DocumentChange {
            collection_id: "AgentRequest".into(),
            doc_id: doc_id.into(),
            has_local_write: true,
        }],
        resync_required: false,
        updates: 1,
    }
}

#[nuclei::test(start_paused = true)]
async fn initial_read_is_not_starved_by_an_always_ready_feed() {
    let delivered = Arc::new(AtomicUsize::new(0));
    let (tx, rx) = watch::channel::<Option<InterruptIntent>>(None);
    let (_shutdown_tx, mut shutdown) = watch::channel(false);
    observe_request_interrupt(
        Some(0),
        Some(TestInterruptFeed::Flood {
            delivered: delivered.clone(),
            limit: 1000,
            doc_id: "bae-unrelated",
        }),
        || async { marker(true) },
        &tx,
        &mut shutdown,
    )
    .await;
    assert!(rx.borrow().is_some());
    assert_eq!(delivered.load(Ordering::SeqCst), 0);
}

#[nuclei::test(start_paused = true)]
async fn fallback_tick_reads_while_unrelated_changes_keep_arriving() {
    let reads = Arc::new(AtomicUsize::new(0));
    let (tx, rx) = watch::channel::<Option<InterruptIntent>>(None);
    let (_shutdown_tx, mut shutdown) = watch::channel(false);
    let start = nuclei::time::Instant::now();
    let counter = reads.clone();
    observe_request_interrupt(
        Some(0),
        Some(TestInterruptFeed::AdvancingFlood("bae-unrelated")),
        move || {
            let n = counter.fetch_add(1, Ordering::SeqCst);
            async move { marker(n > 0) }
        },
        &tx,
        &mut shutdown,
    )
    .await;
    assert!(rx.borrow().is_some());
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    assert!(start.elapsed() >= OBSERVER_SUBSCRIBED_FALLBACK_INTERVAL);
}

#[nuclei::test(start_paused = true)]
async fn a_change_to_this_request_is_read_before_the_fallback_tick() {
    let value = Arc::new(Mutex::new(marker(false)));
    let (change_tx, change_rx) = oneshot::channel();
    let (tx, mut rx) = watch::channel::<Option<InterruptIntent>>(None);
    let (_shutdown_tx, mut shutdown) = watch::channel(false);
    let reader = value.clone();
    let observer = nuclei::spawn(async move {
        observe_request_interrupt(
            Some(0),
            Some(TestInterruptFeed::Once(Some(change_rx))),
            move || {
                let reader = reader.clone();
                async move { reader.lock().await.clone() }
            },
            &tx,
            &mut shutdown,
        )
        .await;
    });

    nuclei::time::advance(Duration::from_millis(500)).await;
    assert!(rx.borrow().is_none());
    let start = nuclei::time::Instant::now();
    *value.lock().await = marker(true);
    change_tx.send(batch(REQUEST)).unwrap();
    rx.changed().await.unwrap();
    assert!(start.elapsed().is_zero());
    observer.await;
}

#[nuclei::test(start_paused = true)]
async fn missing_change_feed_polls_at_poll_interval() {
    let reads = Arc::new(AtomicUsize::new(0));
    let (tx, rx) = watch::channel::<Option<InterruptIntent>>(None);
    let (_shutdown_tx, mut shutdown) = watch::channel(false);
    let start = nuclei::time::Instant::now();
    let counter = reads.clone();
    observe_request_interrupt(
        Some(0),
        None::<TestInterruptFeed>,
        move || {
            let n = counter.fetch_add(1, Ordering::SeqCst);
            async move { marker(n > 0) }
        },
        &tx,
        &mut shutdown,
    )
    .await;
    assert!(rx.borrow().is_some());
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    let elapsed = start.elapsed();
    assert!(elapsed >= OBSERVER_POLL_INTERVAL, "elapsed={elapsed:?}");
    assert!(
        elapsed < OBSERVER_SUBSCRIBED_FALLBACK_INTERVAL,
        "elapsed={elapsed:?}"
    );
}

#[nuclei::test(start_paused = true)]
async fn closed_change_feed_falls_back_to_poll_interval() {
    let reads = Arc::new(AtomicUsize::new(0));
    let (change_tx, change_rx) = oneshot::channel();
    let (tx, rx) = watch::channel::<Option<InterruptIntent>>(None);
    let (_shutdown_tx, mut shutdown) = watch::channel(false);
    let start = nuclei::time::Instant::now();
    let counter = reads.clone();
    let observer = nuclei::spawn(async move {
        observe_request_interrupt(
            Some(0),
            Some(TestInterruptFeed::Once(Some(change_rx))),
            move || {
                let n = counter.fetch_add(1, Ordering::SeqCst);
                async move { marker(n > 0) }
            },
            &tx,
            &mut shutdown,
        )
        .await;
    });

    nuclei::task::yield_now().await;
    nuclei::time::advance(Duration::from_millis(500)).await;
    drop(change_tx);
    observer.await;
    assert!(rx.borrow().is_some());
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    let elapsed = start.elapsed();
    assert!(elapsed >= OBSERVER_POLL_INTERVAL, "elapsed={elapsed:?}");
    assert!(
        elapsed < OBSERVER_SUBSCRIBED_FALLBACK_INTERVAL,
        "elapsed={elapsed:?}"
    );
}

#[test]
fn observer_scheduling_matches_lean() {
    use gents_lean_vocab::families::session_queue_interrupt_generation_observer_step as family;
    family::replay::<String>(|input| {
        match observer_step(input.readable, input.passed, input.subscribed) {
            ObserverStep::Retry => "retry",
            ObserverStep::Listen => "listen",
            ObserverStep::Poll => "poll",
            ObserverStep::Signal => "signal",
        }
        .to_owned()
    });
}

#[nuclei::test(start_paused = true)]
async fn a_quiet_feed_cannot_strand_a_failed_marker_lookup() {
    let trace: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../gents/proofs/tla/generated/traces/MCInterruptDeliveryQuiet.json"
    ))
    .unwrap();
    assert_eq!(trace["steps"][0]["action"], "FailRead");
    let (tx, rx) = watch::channel(None);
    let (_shutdown_tx, mut shutdown) = watch::channel(false);
    let start = nuclei::time::Instant::now();
    let mut reads = 0;
    observe_request_interrupt(
        Some(0),
        Some(TestInterruptFeed::Once(None)),
        || {
            reads += 1;
            let read = match reads {
                1 => None,
                2 => Some(InterruptMarker {
                    doc_id: REQUEST.into(),
                    generation: 1,
                    interrupted_at: None,
                }),
                _ => marker(true),
            };
            async move { read }
        },
        &tx,
        &mut shutdown,
    )
    .await;
    assert!(rx.borrow().is_some());
    assert_eq!(reads, 3);
    assert_eq!(start.elapsed(), OBSERVER_RETRY_INTERVAL * 3);
}

#[nuclei::test(start_paused = true)]
async fn a_transient_read_failure_keeps_the_marker_subscription() {
    let (tx, rx) = watch::channel(None);
    let (_shutdown_tx, mut shutdown) = watch::channel(false);
    let mut reads = [marker(false), None, marker(true)].into_iter();
    let start = nuclei::time::Instant::now();
    observe_request_interrupt(
        Some(0),
        Some(TestInterruptFeed::Flood {
            delivered: Arc::new(AtomicUsize::new(0)),
            limit: 1000,
            doc_id: REQUEST,
        }),
        || std::future::ready(reads.next().unwrap()),
        &tx,
        &mut shutdown,
    )
    .await;
    assert!(rx.borrow().is_some());
    assert!(start.elapsed().is_zero());
}
