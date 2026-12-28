use std::time::Duration;

use nuclei::sync::{mpsc, oneshot, watch};

use super::hand_over_before_sleep;
use crate::test_support::sleep_signals::{scripted_sleep, SleepEvent};

type Leave = futures::future::BoxFuture<'static, ()>;

/// Shorter than every scripted system's allowance unless a test says
/// otherwise.
const ALLOWANCE: Duration = Duration::from_secs(5);

/// Each call of a hand-over: its budget, and the sender that lets it end.
type Calls = mpsc::UnboundedReceiver<(Duration, oneshot::Sender<()>)>;

/// A hand-over the test finishes: each call reports its budget and waits for
/// the test to let it end.
fn held_leave() -> (impl FnMut(Duration) -> Leave, Calls) {
    let (calls, called) = mpsc::unbounded_channel();
    let leave = move |budget| -> Leave {
        let (finish, finished) = oneshot::channel();
        let _ = calls.send((budget, finish));
        Box::pin(async move {
            let _ = finished.await;
        })
    };
    (leave, called)
}

#[nuclei::test]
async fn sleep_waits_for_the_hand_over_and_the_lock_is_taken_again_on_waking() {
    let (signals, mut system) = scripted_sleep(Duration::from_secs(30), 0);
    let (leave, mut called) = held_leave();
    let (_stop, shutdown) = watch::channel(false);
    let watcher = nuclei::spawn(hand_over_before_sleep(signals, ALLOWANCE, leave, shutdown));

    assert_eq!(system.event().await, Some(SleepEvent::Locked));
    system.suspend();
    let (budget, finish) = called.recv().await.expect("the hand-over ran");
    assert_eq!(budget, ALLOWANCE);
    assert_eq!(
        system.seen(),
        None,
        "the lock is held while the hand-over runs"
    );
    finish.send(()).expect("the hand-over waits");
    assert_eq!(system.event().await, Some(SleepEvent::Released));
    system.wake();
    assert_eq!(system.event().await, Some(SleepEvent::Locked));

    let mut events = system.end();
    watcher.await;
    assert_eq!(events.recv().await, Some(SleepEvent::Released));
    assert_eq!(events.recv().await, None);
}

#[nuclei::test(start_paused = true)]
async fn a_hand_over_that_does_not_finish_releases_the_lock_within_the_allowance() {
    let allowance = Duration::from_secs(2);
    let (signals, mut system) = scripted_sleep(allowance, 0);
    let (leave, mut called) = held_leave();
    let (_stop, shutdown) = watch::channel(false);
    let watcher = nuclei::spawn(hand_over_before_sleep(signals, ALLOWANCE, leave, shutdown));

    assert_eq!(system.event().await, Some(SleepEvent::Locked));
    system.suspend();
    let (budget, finish) = called.recv().await.expect("the hand-over ran");
    assert_eq!(budget, allowance, "the budget is the lock's allowance");
    assert_eq!(system.event().await, Some(SleepEvent::Released));
    finish
        .send(())
        .expect("the handover survives expiration of the sleep lock");
    system.wake();
    assert_eq!(system.event().await, Some(SleepEvent::Locked));
    let mut events = system.end();
    watcher.await;
    assert_eq!(events.recv().await, Some(SleepEvent::Released));
}

#[nuclei::test]
async fn without_a_lock_the_system_sleeps_unheld_and_the_lock_is_asked_again_on_waking() {
    let (signals, mut system) = scripted_sleep(Duration::from_secs(5), 1);
    let (leave, mut called) = held_leave();
    let (_stop, shutdown) = watch::channel(false);
    let watcher = nuclei::spawn(hand_over_before_sleep(signals, ALLOWANCE, leave, shutdown));

    assert_eq!(system.event().await, Some(SleepEvent::Refused));
    system.suspend();
    system.wake();
    assert_eq!(system.event().await, Some(SleepEvent::Locked));
    let mut events = system.end();
    watcher.await;
    assert_eq!(events.recv().await, Some(SleepEvent::Released));
    assert!(
        called.try_recv().is_err(),
        "no hand-over runs for a sleep the device could not delay"
    );
}

#[nuclei::test]
async fn shutdown_during_a_hand_over_releases_the_lock() {
    let (signals, mut system) = scripted_sleep(Duration::from_secs(30), 0);
    let (leave, mut called) = held_leave();
    let (stop, shutdown) = watch::channel(false);
    let watcher = nuclei::spawn(hand_over_before_sleep(signals, ALLOWANCE, leave, shutdown));

    assert_eq!(system.event().await, Some(SleepEvent::Locked));
    system.suspend();
    let (_, finish) = called.recv().await.expect("the hand-over ran");
    stop.send_replace(true);
    assert_eq!(system.event().await, Some(SleepEvent::Released));
    finish.send(()).expect("the handover survives shutdown");
    watcher.await;
}
