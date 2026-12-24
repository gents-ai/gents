//! Turn starts and ends since a cursor, from one observer per adapter.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::Result;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::row::AgentRequestRow;
use gents_session::views::requests::{RequestOrder, RequestRows, RequestStateRow, RequestStates};
use gents_session::views::transcript::Scope;
use gents_store::config_client::ConfigAccess;
use rapidhash::{RapidHashMap, RapidHashSet};
use serde::Serialize;

use super::decision::{change, resume, Event, Log, Resume, Turn};

const CAPACITY: u64 = 1000;
const OBSERVE_EVERY: Duration = Duration::from_secs(2);
const RECENT_REQUESTS: u64 = 200;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionEvent {
    pub session_id: String,
    pub request_id: String,
    pub event: &'static str,
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EventPage {
    /// Whether the caller's cursor could not be continued, so events before
    /// this page may be missing: read `status` for where things stand.
    pub restarted: bool,
    pub events: Vec<SessionEvent>,
    pub cursor: String,
}

struct State {
    /// Names the log in its cursors, so another log's cursor restarts.
    id: String,
    log: Log,
    events: VecDeque<SessionEvent>,
    seen: Option<RapidHashMap<String, Turn>>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            id: uuid::Uuid::new_v4().simple().to_string(),
            log: Log::default(),
            events: VecDeque::new(),
            seen: None,
        }
    }
}

#[derive(Default)]
pub struct EventLog {
    /// Observations are read and recorded one at a time, so an older read never
    /// follows a newer one.
    observing: nuclei::sync::Mutex<()>,
    state: Mutex<State>,
}

/// The request a session's turn state is read from: the one running, else the
/// next one waiting, else the last one that ended. A request folded into
/// another carries no turn of its own. `rows` are newest first.
pub(super) fn current_turn<'a>(
    rows: impl IntoIterator<Item = &'a AgentRequestRow>,
) -> Option<&'a AgentRequestRow> {
    let (mut running, mut waiting, mut ended) = (None, None, None);
    for row in rows {
        match row.lifecycle_state {
            Some(RequestLifecycleState::Superseded) | None => {}
            Some(state) if state.is_terminal() => ended = ended.or(Some(row)),
            Some(state) if state.is_active_runtime() && state != RequestLifecycleState::Pending => {
                running = running.or(Some(row));
            }
            Some(_) => waiting = Some(row),
        }
    }
    running.or(waiting).or(ended)
}

pub(super) struct StopOrder<'a> {
    pub stop: Vec<&'a AgentRequestRow>,
    pub preparing: Vec<&'a AgentRequestRow>,
}

/// Queued requests first, then the running one. The request lifecycle has no
/// interrupt before a request's workspace is bound, so one still preparing
/// cannot be stopped and would start later.
pub(super) fn stop_order(rows: &[AgentRequestRow]) -> StopOrder<'_> {
    let (preparing, mut stop): (Vec<_>, Vec<_>) = rows
        .iter()
        .filter(|row| !row.is_terminal())
        .partition(|row| {
            row.lifecycle_state == Some(RequestLifecycleState::WorkspaceBindingPending)
        });
    let running = current_turn(rows).map(|row| row.request_id.as_str());
    stop.sort_by_key(|row| Some(row.request_id.as_str()) == running);
    StopOrder { stop, preparing }
}

fn turn_of(state: RequestLifecycleState) -> Turn {
    match state {
        RequestLifecycleState::Pending | RequestLifecycleState::WorkspaceBindingPending => {
            Turn::None
        }
        RequestLifecycleState::Superseded => Turn::Superseded,
        state if state.is_terminal() => Turn::Ended,
        _ => Turn::Active,
    }
}

pub(super) fn state_name(row: &AgentRequestRow) -> &'static str {
    row.lifecycle_state
        .map_or("unknown", RequestLifecycleState::as_str)
}

impl EventLog {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Records what changed since the last observation, from the newest
    /// requests and `others`. The first one is the baseline and reports
    /// nothing. So does one whose full newest page holds nothing seen before:
    /// requests may have come and gone unseen, so it starts another log.
    fn record(&self, newest: &[RequestStateRow], others: &[RequestStateRow]) {
        let mut state = self.state();
        let overtaken = newest.len() as u64 >= RECENT_REQUESTS
            && state
                .seen
                .as_ref()
                .is_some_and(|seen| newest.iter().all(|row| !seen.contains_key(&row.request_id)));
        if overtaken {
            *state = State::default();
        }
        let before = state.seen.take();
        let mut seen = RapidHashMap::default();
        let mut changed = Vec::new();
        for row in newest.iter().chain(others) {
            let (Some(session_id), Some(lifecycle)) =
                (row.session_id.as_deref(), row.lifecycle_state)
            else {
                continue;
            };
            if seen.contains_key(&row.request_id) {
                continue;
            }
            let turn = turn_of(lifecycle);
            if let Some(before) = &before {
                let last = before.get(&row.request_id).copied().unwrap_or(Turn::None);
                if let Some(event) = change(last, turn) {
                    changed.push((
                        row.created_at.as_deref(),
                        SessionEvent {
                            session_id: session_id.to_owned(),
                            request_id: row.request_id.clone(),
                            event: match event {
                                Event::Started => "started",
                                Event::Ended => "ended",
                            },
                            state: lifecycle.as_str().to_owned(),
                        },
                    ));
                }
            }
            seen.insert(row.request_id.clone(), turn);
        }
        changed.sort_by(|left, right| {
            (left.0, &left.1.request_id).cmp(&(right.0, &right.1.request_id))
        });
        for (_, event) in changed {
            state.log = state.log.append(CAPACITY);
            state.events.push_back(event);
            while state.events.len() as u64 > state.log.next - state.log.oldest {
                state.events.pop_front();
            }
        }
        state.seen = Some(seen);
    }

    fn unfinished(&self) -> Vec<String> {
        self.state()
            .seen
            .iter()
            .flatten()
            .filter(|(_, turn)| matches!(turn, Turn::None | Turn::Active))
            .map(|(request_id, _)| request_id.clone())
            .collect()
    }

    pub fn since(&self, cursor: Option<&str>) -> EventPage {
        let state = self.state();
        let next = format!("{}:{}", state.id, state.log.next);
        let (same_log, from) = cursor
            .and_then(|cursor| cursor.trim().split_once(':'))
            .and_then(|(id, from)| Some((id == state.id, from.parse::<u64>().ok()?)))
            .unwrap_or((false, 0));
        match resume(same_log, from, state.log) {
            Resume::Restart => EventPage {
                restarted: true,
                events: Vec::new(),
                cursor: next,
            },
            Resume::Since => EventPage {
                restarted: false,
                events: state
                    .events
                    .iter()
                    .skip(usize::try_from(from - state.log.oldest).unwrap_or(usize::MAX))
                    .cloned()
                    .collect(),
                cursor: next,
            },
        }
    }

    /// Reads the node's requests that have not ended, then its newest ones,
    /// then those last seen unfinished that neither read returned, so an end is
    /// not missed however old its request.
    pub async fn observe(&self, access: &ConfigAccess, node_did: &str) -> Result<()> {
        let _observing = self.observing.lock().await;
        let node = || {
            RequestRows::new(Scope::Node(node_did.to_owned()))
                .public()
                .order(RequestOrder::Newest)
        };
        let mut others = access
            .read_view(&RequestStates(node().nonterminal()))
            .await?;
        let newest = access
            .read_view(&RequestStates(node().limit(RECENT_REQUESTS)))
            .await?;
        let mut unread = self.unfinished();
        let read: RapidHashSet<&str> = newest
            .iter()
            .chain(&others)
            .map(|row| row.request_id.as_str())
            .collect();
        unread.retain(|id| !read.contains(id.as_str()));
        if !unread.is_empty() {
            others.extend(
                access
                    .read_view(&RequestStates(node().request_ids(unread)))
                    .await?,
            );
        }
        self.record(&newest, &others);
        Ok(())
    }

    pub async fn follow(&self, access: &ConfigAccess, node_did: &str) {
        let mut failing = false;
        loop {
            match self.observe(access, node_did).await {
                Ok(()) => failing = false,
                Err(error) if !failing => {
                    failing = true;
                    tracing::warn!("the MCP adapter cannot read the runtime's requests: {error:#}");
                }
                Err(_) => {}
            }
            nuclei::time::sleep(OBSERVE_EVERY).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row<T>(session: &str, request: &str, created: &str, state: &str) -> T
    where
        T: serde::de::DeserializeOwned,
    {
        serde_json::from_value(serde_json::json!({
            "request_id": request, "session_id": session, "created_at": created,
            "lifecycle_state": state,
        }))
        .unwrap()
    }

    fn told(page: &EventPage) -> Vec<(&str, &str)> {
        page.events
            .iter()
            .map(|event| (event.request_id.as_str(), event.event))
            .collect()
    }

    #[test]
    fn a_cursor_resumes_without_missing_or_repeating_a_turn() {
        let log = EventLog::default();
        log.record(&[row("s", "old", "1", "completed")], &[]);
        let start = log.since(None);
        assert!(start.restarted && start.events.is_empty());

        log.record(&[row("s", "a", "2", "processing")], &[]);
        let first = log.since(Some(&start.cursor));
        assert_eq!(told(&first), [("a", "started")]);

        log.record(&[row("s", "a", "2", "completed")], &[]);
        log.record(&[row("s", "a", "2", "completed")], &[]);
        let second = log.since(Some(&first.cursor));
        assert_eq!(told(&second), [("a", "ended")]);
        assert_eq!(told(&log.since(Some(&second.cursor))), []);
        assert_eq!(
            told(&log.since(Some(&start.cursor))),
            [("a", "started"), ("a", "ended")]
        );
        assert!(EventLog::default().since(Some(&start.cursor)).restarted);
        assert!(log.since(Some("not a cursor")).restarted);
    }

    #[test]
    fn a_queued_message_does_not_hide_the_end_of_the_turn_before_it() {
        let log = EventLog::default();
        let queued: RequestStateRow = row("s", "queued", "2", "pending");
        log.record(&[], &[]);
        let start = log.since(None).cursor;
        log.record(&[queued.clone(), row("s", "first", "1", "processing")], &[]);
        log.record(&[queued, row("s", "first", "1", "completed")], &[]);
        log.record(&[], &[row("s", "queued", "2", "processing")]);
        log.record(&[], &[row("s", "queued", "2", "interrupted")]);
        assert_eq!(
            told(&log.since(Some(&start))),
            [
                ("first", "started"),
                ("first", "ended"),
                ("queued", "started"),
                ("queued", "ended")
            ]
        );
    }

    #[test]
    fn a_close_stops_the_running_turn_last_and_names_what_it_cannot_stop() {
        let rows = [
            row("s", "preparing", "4", "workspaceBindingPending"),
            row("s", "queued", "3", "pending"),
            row("s", "running", "2", "processing"),
            row("s", "done", "1", "completed"),
        ];
        let ids = |rows: Vec<&AgentRequestRow>| -> Vec<String> {
            rows.iter().map(|row| row.request_id.clone()).collect()
        };
        let order = stop_order(&rows);
        assert_eq!(ids(order.stop), ["queued", "running"]);
        assert_eq!(ids(order.preparing), ["preparing"]);
    }

    #[test]
    fn a_replaced_request_ends_only_a_turn_it_started() {
        let log = EventLog::default();
        log.record(&[], &[]);
        let start = log.since(None).cursor;
        let requests = |running: &str, waiting: &str| {
            [
                row("s", "running", "1", running),
                row("s", "waiting", "2", waiting),
            ]
        };
        log.record(&requests("processing", "workspaceBindingPending"), &[]);
        log.record(&requests("processing", "pending"), &[]);
        log.record(&requests("superseded", "superseded"), &[]);
        log.record(&requests("superseded", "superseded"), &[]);
        assert_eq!(
            told(&log.since(Some(&start))),
            [("running", "started"), ("running", "ended")]
        );
        assert!(log.unfinished().is_empty());
    }

    #[test]
    fn a_full_page_of_unseen_requests_restarts_the_reader() {
        let page = |from: u64| -> Vec<_> {
            (from..from + RECENT_REQUESTS)
                .map(|turn| row("s", &format!("r{turn}"), "1", "completed"))
                .collect()
        };
        let log = EventLog::default();
        log.record(&page(0), &[]);
        let start = log.since(None).cursor;
        log.record(&page(1), &[]);
        let next = log.since(Some(&start));
        assert_eq!(told(&next).len(), 1);
        let replaced: Vec<_> = (0..RECENT_REQUESTS)
            .map(|turn| row("s", &format!("replaced{turn}"), "2", "superseded"))
            .collect();
        log.record(&replaced, &[]);
        let restarted = log.since(Some(&next.cursor));
        assert!(restarted.restarted);
        log.record(&replaced, &[]);
        assert!(!log.since(Some(&restarted.cursor)).restarted);
    }

    #[test]
    fn a_queued_message_does_not_hide_the_running_turn() {
        let rows = [
            row("s", "newer", "4", "pending"),
            row("s", "older", "3", "pending"),
            row("s", "running", "2", "processing"),
            row("s", "done", "1", "completed"),
        ];
        assert_eq!(current_turn(&rows).unwrap().request_id, "running");
        assert_eq!(current_turn(&rows[..2]).unwrap().request_id, "older");
        let folded = [
            row("s", "folded", "3", "superseded"),
            row("s", "done", "1", "completed"),
        ];
        assert_eq!(current_turn(&folded).unwrap().request_id, "done");
    }

    #[test]
    fn a_full_log_drops_its_oldest_and_restarts_a_reader_it_left_behind() {
        let log = EventLog::default();
        log.record(&[], &[]);
        let start = log.since(None).cursor;
        for turn in 0..=CAPACITY {
            log.record(&[row("s", &format!("r{turn}"), "1", "completed")], &[]);
        }
        assert_eq!(log.state().events.len() as u64, CAPACITY);
        assert!(log.since(Some(&start)).restarted);
        let kept = format!("{}:1", log.state().id);
        assert_eq!(log.since(Some(&kept)).events.len() as u64, CAPACITY);
    }
}
