use std::sync::{Arc, Mutex};

use rapidhash::{HashMapExt, RapidHashMap};
use tracing::field::{Field, Visit};
use tracing::Level;
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::{Layer, Registry};

use gents_automation::triggers::runtime_snapshot::UnavailableAgent;
use gents_protocol::node_readiness::AgentReadinessUnavailableReason;

use super::surface_failure_log::{FailureReport, SurfaceFailureLog};

const ERROR_MSG: &str = "agent_config tool surface unavailable; running without it";
const RECOVERED_MSG: &str = "tool surface recovered";
const TEXT: &str = "building tool surface: Operation not permitted (os error 1)";

#[derive(Clone, Default)]
struct EventCapture {
    events: Arc<Mutex<Vec<(Level, String)>>>,
}

#[derive(Default)]
struct MessageField(String);

impl Visit for MessageField {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.0 = format!("{value:?}");
        }
    }
}

impl<S> Layer<S> for EventCapture
where
    S: tracing::Subscriber,
{
    fn on_event(&self, event: &tracing::Event<'_>, _context: Context<'_, S>) {
        let mut message = MessageField::default();
        event.record(&mut message);
        self.events
            .lock()
            .expect("event capture")
            .push((*event.metadata().level(), message.0));
    }
}

fn capture() -> (EventCapture, tracing::subscriber::DefaultGuard) {
    let capture = EventCapture::default();
    let guard = tracing::subscriber::set_default(Registry::default().with(capture.clone()));
    (capture, guard)
}

fn take(log: &EventCapture) -> Vec<(Level, String)> {
    std::mem::take(&mut *log.events.lock().expect("event capture"))
}

fn failure(text: &str) -> UnavailableAgent {
    UnavailableAgent::new(
        AgentReadinessUnavailableReason::ToolSurfaceUnavailable,
        text.to_string(),
    )
}

fn busy(text: &str) -> UnavailableAgent {
    failure(text).with_publication_busy(true)
}

fn build_failure(text: &str) -> UnavailableAgent {
    failure(text).with_tool_surface_build_failure(true)
}

fn busy_build_failure(text: &str) -> UnavailableAgent {
    build_failure(text).with_publication_busy(true)
}

fn error_event() -> (Level, String) {
    (Level::ERROR, ERROR_MSG.to_string())
}

#[test]
fn first_failure_logs_error_and_mirrors_once() {
    let (log, _guard) = capture();
    let mut failures = SurfaceFailureLog::new();
    let mut lines = Vec::new();

    let report =
        failures.note_failure("did:a", &failure(TEXT), |line| lines.push(line.to_string()));

    assert_eq!(report, FailureReport::Announce);
    assert_eq!(take(&log), vec![error_event()]);
    assert_eq!(
        lines,
        vec![format!(
            "gents runtime: agent_config did:a unavailable: {TEXT}"
        )]
    );
}

#[test]
fn repeat_failure_logs_debug_only() {
    let (log, _guard) = capture();
    let mut failures = SurfaceFailureLog::new();
    let mut lines = Vec::new();
    failures.note_failure("did:a", &failure(TEXT), |line| lines.push(line.to_string()));
    take(&log);

    let second =
        failures.note_failure("did:a", &failure(TEXT), |line| lines.push(line.to_string()));
    assert_eq!(second, FailureReport::Repeat);
    assert_eq!(take(&log), vec![(Level::DEBUG, ERROR_MSG.to_string())]);

    let third = failures.note_failure("did:a", &failure(TEXT), |line| lines.push(line.to_string()));
    assert_eq!(third, FailureReport::Repeat);
    assert_eq!(lines.len(), 1);
}

#[test]
fn changed_diagnostic_logs_again() {
    let (log, _guard) = capture();
    let mut failures = SurfaceFailureLog::new();
    let mut lines = Vec::new();
    failures.note_failure("did:a", &failure(TEXT), |line| lines.push(line.to_string()));
    take(&log);

    let changed = "building tool surface: No such file or directory (os error 2)";
    let report = failures.note_failure("did:a", &failure(changed), |line| {
        lines.push(line.to_string())
    });
    assert_eq!(report, FailureReport::Announce);
    assert_eq!(take(&log), vec![error_event()]);
    assert_eq!(
        lines.last().map(String::as_str),
        Some(format!("gents runtime: agent_config did:a unavailable: {changed}").as_str())
    );

    let again = failures.note_failure("did:a", &failure(changed), |line| {
        lines.push(line.to_string())
    });
    assert_eq!(again, FailureReport::Repeat);
}

#[test]
fn changed_reason_logs_again() {
    let (log, _guard) = capture();
    let mut failures = SurfaceFailureLog::new();
    let first = UnavailableAgent::new(
        AgentReadinessUnavailableReason::ToolSurfaceUnavailable,
        TEXT.to_string(),
    );
    let second = UnavailableAgent::new(
        AgentReadinessUnavailableReason::WorkspaceRootReaderMissing,
        TEXT.to_string(),
    );

    let a = failures.note_failure("did:a", &first, |_| {});
    take(&log);
    let b = failures.note_failure("did:a", &second, |_| {});

    assert_eq!(a, FailureReport::Announce);
    assert_eq!(b, FailureReport::Announce);
    assert_eq!(take(&log), vec![error_event()]);
}

#[test]
fn recovery_logs_info_mirrors_and_clears() {
    let (log, _guard) = capture();
    let mut failures = SurfaceFailureLog::new();
    let mut lines = Vec::new();
    failures.note_failure("did:a", &failure(TEXT), |line| lines.push(line.to_string()));
    take(&log);

    let recovered = failures.note_built("did:a", |line| lines.push(line.to_string()));

    assert!(recovered);
    assert_eq!(take(&log), vec![(Level::INFO, RECOVERED_MSG.to_string())]);
    assert_eq!(
        lines.last().map(String::as_str),
        Some("gents runtime: agent_config did:a tool surface recovered")
    );
    assert_eq!(lines.len(), 2);

    let after = failures.note_failure("did:a", &failure(TEXT), |_| {});
    assert_eq!(after, FailureReport::Announce);
}

#[test]
fn build_without_prior_failure_is_silent() {
    let (log, _guard) = capture();
    let mut failures = SurfaceFailureLog::new();

    let recovered = failures.note_built("did:a", |_| panic!("mirror ran on a healthy build"));

    assert!(!recovered);
    assert!(take(&log).is_empty());
}

#[test]
fn removed_agent_clears() {
    let (log, _guard) = capture();
    let mut failures = SurfaceFailureLog::new();
    failures.note_failure("did:a", &failure(TEXT), |_| {});
    failures.note_failure("did:b", &failure(TEXT), |_| {});
    take(&log);

    failures.retain_present(&["did:b".to_string()]);

    let a = failures.note_failure("did:a", &failure(TEXT), |_| {});
    let b = failures.note_failure("did:b", &failure(TEXT), |_| {});
    assert_eq!(a, FailureReport::Announce);
    assert_eq!(b, FailureReport::Repeat);
}

#[test]
fn busy_failure_warns_without_mirror_and_is_never_settled() {
    let (log, _guard) = capture();
    let mut failures = SurfaceFailureLog::new();

    let first = failures.note_failure("did:a", &busy(TEXT), |_| panic!("busy was mirrored"));
    let second = failures.note_failure("did:a", &busy(TEXT), |_| panic!("busy was mirrored"));

    assert_eq!(first, FailureReport::Announce);
    assert_eq!(second, FailureReport::Announce);
    assert_eq!(
        take(&log),
        vec![
            (Level::WARN, ERROR_MSG.to_string()),
            (Level::WARN, ERROR_MSG.to_string()),
        ]
    );
    assert!(!failures.note_built("did:a", |_| panic!("recovery mirrored with no failure")));
}

#[test]
fn busy_after_settled_failure_keeps_the_entry() {
    let (log, _guard) = capture();
    let mut failures = SurfaceFailureLog::new();
    let mut lines = Vec::new();

    let a = failures.note_failure("did:a", &failure(TEXT), |line| lines.push(line.to_string()));
    take(&log);
    let busy_report = failures.note_failure("did:a", &busy(TEXT), |_| panic!("busy was mirrored"));
    assert_eq!(take(&log), vec![(Level::WARN, ERROR_MSG.to_string())]);
    let again = failures.note_failure("did:a", &failure(TEXT), |line| lines.push(line.to_string()));

    assert_eq!(a, FailureReport::Announce);
    assert_eq!(busy_report, FailureReport::Announce);
    assert_eq!(again, FailureReport::Repeat);
    assert_eq!(take(&log), vec![(Level::DEBUG, ERROR_MSG.to_string())]);
    assert_eq!(lines.len(), 1);
}

#[test]
fn busy_after_settled_failure_then_clean_build_logs_recovery_once() {
    let (log, _guard) = capture();
    let mut failures = SurfaceFailureLog::new();
    let mut lines = Vec::new();

    failures.note_failure("did:a", &failure(TEXT), |line| lines.push(line.to_string()));
    take(&log);
    failures.note_failure("did:a", &busy(TEXT), |_| panic!("busy was mirrored"));
    take(&log);

    let recovered = failures.note_built("did:a", |line| lines.push(line.to_string()));

    assert!(recovered);
    assert_eq!(take(&log), vec![(Level::INFO, RECOVERED_MSG.to_string())]);
    assert_eq!(
        lines.last().map(String::as_str),
        Some("gents runtime: agent_config did:a tool surface recovered")
    );
    assert_eq!(lines.len(), 2);
}

#[test]
fn agents_are_independent() {
    let (_log, _guard) = capture();
    let mut failures = SurfaceFailureLog::new();

    let a = failures.note_failure("did:a", &failure(TEXT), |_| {});
    let b = failures.note_failure("did:b", &failure(TEXT), |_| {});

    assert_eq!(a, FailureReport::Announce);
    assert_eq!(b, FailureReport::Announce);
}

#[test]
fn seeded_failure_repeats_on_first_call() {
    let (log, _guard) = capture();
    let mut unavailable = RapidHashMap::new();
    unavailable.insert("did:a".to_string(), build_failure(TEXT));
    let mut failures = SurfaceFailureLog::seeded_from(&unavailable);

    let report = failures.note_failure("did:a", &failure(TEXT), |_| {
        panic!("seeded repeat mirrored")
    });

    assert_eq!(report, FailureReport::Repeat);
    assert_eq!(take(&log), vec![(Level::DEBUG, ERROR_MSG.to_string())]);
}

#[test]
fn seeded_busy_entry_is_not_carried_over() {
    let (log, _guard) = capture();
    let mut unavailable = RapidHashMap::new();
    unavailable.insert("did:a".to_string(), busy_build_failure(TEXT));
    let mut lines = Vec::new();
    let mut failures = SurfaceFailureLog::seeded_from(&unavailable);

    let report =
        failures.note_failure("did:a", &failure(TEXT), |line| lines.push(line.to_string()));

    assert_eq!(report, FailureReport::Announce);
    assert_eq!(take(&log), vec![error_event()]);
    assert_eq!(
        lines,
        vec![format!(
            "gents runtime: agent_config did:a unavailable: {TEXT}"
        )]
    );
}

#[test]
fn disabled_startup_entry_is_not_seeded() {
    let (log, _guard) = capture();
    let mut unavailable = RapidHashMap::new();
    unavailable.insert(
        "did:a".to_string(),
        UnavailableAgent::new(
            AgentReadinessUnavailableReason::AgentDisabled,
            "agent is disabled".to_string(),
        ),
    );
    let mut failures = SurfaceFailureLog::seeded_from(&unavailable);
    let mut lines = Vec::new();

    let recovered = failures.note_built("did:a", |line| lines.push(line.to_string()));

    assert!(!recovered);
    assert!(take(&log).is_empty());
    assert!(lines.is_empty());
}

#[test]
fn resolution_time_surface_entry_is_not_seeded() {
    let (log, _guard) = capture();
    let mut unavailable = RapidHashMap::new();
    unavailable.insert(
        "did:a".to_string(),
        UnavailableAgent::new(
            AgentReadinessUnavailableReason::ToolSurfaceUnavailable,
            "some resolve error".to_string(),
        ),
    );
    let mut failures = SurfaceFailureLog::seeded_from(&unavailable);
    let mut lines = Vec::new();

    let recovered = failures.note_built("did:a", |line| lines.push(line.to_string()));

    assert!(!recovered);
    assert!(take(&log).is_empty());
    assert!(lines.is_empty());
}

#[test]
fn build_failure_entries_of_both_reasons_are_seeded() {
    let (log, _guard) = capture();
    let mut unavailable = RapidHashMap::new();
    unavailable.insert(
        "did:a".to_string(),
        UnavailableAgent::new(
            AgentReadinessUnavailableReason::ToolSurfaceUnavailable,
            TEXT.to_string(),
        )
        .with_tool_surface_build_failure(true),
    );
    unavailable.insert(
        "did:b".to_string(),
        UnavailableAgent::new(
            AgentReadinessUnavailableReason::WorkspaceRootReaderMissing,
            TEXT.to_string(),
        )
        .with_tool_surface_build_failure(true),
    );
    let mut failures = SurfaceFailureLog::seeded_from(&unavailable);

    let reader_missing = UnavailableAgent::new(
        AgentReadinessUnavailableReason::WorkspaceRootReaderMissing,
        TEXT.to_string(),
    )
    .with_tool_surface_build_failure(true);

    let a = failures.note_failure("did:a", &build_failure(TEXT), |_| {
        panic!("seeded repeat mirrored")
    });
    let b = failures.note_failure("did:b", &reader_missing, |_| {
        panic!("seeded repeat mirrored")
    });

    assert_eq!(a, FailureReport::Repeat);
    assert_eq!(b, FailureReport::Repeat);
    assert_eq!(
        take(&log),
        vec![
            (Level::DEBUG, ERROR_MSG.to_string()),
            (Level::DEBUG, ERROR_MSG.to_string()),
        ]
    );
}
