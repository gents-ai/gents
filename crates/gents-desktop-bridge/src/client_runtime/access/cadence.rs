use super::{next_recheck, Recheck, ACCESS_RECHECK, ACCESS_RECHECK_CAP};
use gents_observe::client_projection::observe::RuntimeConnectionStatus::{Connected, Refused};
use gents_protocol::client_access::ClientAccessState::{Approved, Pending, Rejected};
use nuclei::time::Instant;
use std::time::Duration;

/// Asks `count` times in a row, each when the last one fell due, while the
/// node keeps answering `saved`; the intervals in order.
fn unchanged_intervals(
    status: gents_observe::client_projection::observe::RuntimeConnectionStatus,
    saved: gents_protocol::client_access::ClientAccessState,
    count: usize,
) -> Vec<u64> {
    let mut now = Instant::now();
    let mut last: Option<Recheck> = None;
    (0..count)
        .map(|_| {
            let next = next_recheck(
                last.map(|last| last.interval),
                Some(status),
                Some(saved),
                Some(saved),
                now,
            );
            now = next.due_at();
            last = Some(next);
            next.interval.as_secs()
        })
        .collect()
}

#[test]
fn a_refused_waiting_request_is_asked_every_few_seconds() {
    assert_eq!(unchanged_intervals(Refused, Pending, 4), vec![5, 5, 5, 5]);
}

#[test]
fn an_unchanged_answer_backs_off_by_doubling_up_to_the_cap() {
    let expected = vec![5, 10, 20, 40, 80, 160, 300, 300];
    assert_eq!(unchanged_intervals(Refused, Approved, 8), expected);
    assert_eq!(unchanged_intervals(Connected, Pending, 8), expected);
    assert_eq!(ACCESS_RECHECK_CAP, Duration::from_secs(300));
}

#[test]
fn a_change_resets_the_cadence() {
    let now = Instant::now();
    let slow = next_recheck(
        Some(Duration::from_secs(160)),
        Some(Refused),
        Some(Approved),
        Some(Approved),
        now,
    );
    assert_eq!(slow.interval, ACCESS_RECHECK_CAP);
    // a changed connection or saved answer no longer covers the last ask
    assert!(slow.covers(false, Some(Approved)));
    assert!(!slow.covers(true, Some(Approved)));
    assert!(!slow.covers(false, Some(Pending)));
    // a changed answer starts again at the first interval and is saved
    let changed = next_recheck(
        Some(slow.interval),
        Some(Refused),
        Some(Approved),
        Some(Rejected),
        now,
    );
    assert_eq!(changed.interval, ACCESS_RECHECK);
    assert_eq!(changed.saved, Some(Rejected));
    // no answer changes nothing and backs off even while waiting
    let unanswered = next_recheck(
        Some(Duration::from_secs(10)),
        Some(Connected),
        Some(Pending),
        None,
        now,
    );
    assert_eq!(unanswered.interval, Duration::from_secs(20));
    assert_eq!(unanswered.saved, Some(Pending));
    let waiting_timeout = next_recheck(
        Some(ACCESS_RECHECK),
        Some(Refused),
        Some(Pending),
        None,
        now,
    );
    assert_eq!(waiting_timeout.interval, Duration::from_secs(10));
    let waiting_recovered = next_recheck(
        Some(waiting_timeout.interval),
        Some(Refused),
        Some(Pending),
        Some(Pending),
        now,
    );
    assert_eq!(waiting_recovered.interval, ACCESS_RECHECK);
}
