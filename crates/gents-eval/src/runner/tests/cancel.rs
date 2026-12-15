use std::sync::atomic::AtomicUsize;

use super::*;
use crate::test_support::doubles::{
    CancelOnFirstExecute, MarkAfterComplete, MarkOnFirstExecute, MarksDuringTimeoutTeardown,
    MarksThenWaits, TimeoutAfterCompletedCheckFailure, TimeoutAfterDecidedFailure,
    TimeoutFirstThenPass,
};

#[nuclei::test]
async fn cancel_stops_launching_and_leaves_in_flight_rows_null() {
    let (launching, pack) = launching("captured_rows_count").await;
    let mut request = request(&launching, &pack, "run-1");
    request.cells.truncate(1);
    request.trials_per_case = 1;

    let cancel = CancellationToken::new();
    let executor = CancelOnFirstExecute {
        run: cancel.clone(),
    };
    let outcome = run(
        &launching.access,
        &request,
        &executor,
        &CheckRegistry::builtin(),
        cancel,
        &options(),
    )
    .await
    .unwrap();
    assert_eq!((outcome.completed, outcome.abandoned), (0, 1));

    let trials = load_trials(&launching.access, launching.owner(), "run-1")
        .await
        .unwrap();
    assert_eq!(trials.len(), 1, "the second slot is never launched");
    assert!(trials[0].completion.is_none());
    assert!(load_verdicts(&launching.access, launching.owner(), "run-1")
        .await
        .unwrap()
        .is_empty());
}

#[nuclei::test]
async fn a_cancel_marker_stops_the_loop_at_its_next_launch_and_resume_clears_it() {
    let (launching, pack) = launching("captured_rows_count").await;
    let mut request = request(&launching, &pack, "run-marker");
    request.cells.truncate(1);
    request.trials_per_case = 1;
    let caller = CancellationToken::new();
    let executor = MarkOnFirstExecute {
        inner: ScriptedExecutor::new().with_default(passed()),
        runs_dir: launching.runs_dir(),
        run_id: "run-marker".into(),
        marked: AtomicBool::new(false),
    };
    let outcome = run(
        &launching.access,
        &request,
        &executor,
        &CheckRegistry::builtin(),
        caller.clone(),
        &options(),
    )
    .await
    .unwrap();
    assert_eq!(
        (outcome.completed, outcome.abandoned),
        (1, 0),
        "the trial that was running finishes; the next is never launched"
    );
    assert!(outcome.cancelled, "the pass says why it stopped");
    assert!(
        !caller.is_cancelled(),
        "the marker stops this run, never the caller's other work"
    );
    let marker = launching.runs_dir().join("run-marker").join(CANCEL_MARKER);
    assert!(marker.exists());
    assert_eq!(
        load_trials(&launching.access, launching.owner(), "run-marker")
            .await
            .unwrap()
            .len(),
        1
    );

    let resumed = resume(
        &launching.access,
        RunLocation {
            owner: launching.owner(),
            run_id: "run-marker",
            runs_dir: &launching.runs_dir(),
        },
        &ScriptedExecutor::new().with_default(passed()),
        &CheckRegistry::builtin(),
        CancellationToken::new(),
        &options(),
    )
    .await
    .unwrap();
    assert_eq!(resumed.completed, 1);
    assert!(
        !marker.exists(),
        "resume removes the marker before it plans"
    );
    assert_eq!(
        load_trials(&launching.access, launching.owner(), "run-marker")
            .await
            .unwrap()
            .len(),
        2
    );
}

#[nuclei::test]
async fn a_marker_written_before_the_loop_starts_launches_nothing() {
    let (launching, pack) = launching("captured_rows_count").await;
    let mut request = request(&launching, &pack, "run-early");
    one_slot(&mut request);
    let frozen = freeze(&launching.access, &request, Isolation::Embedded)
        .await
        .unwrap();
    request_cancel(&launching.runs_dir(), "run-early").unwrap();
    let outcome = execute_frozen(
        &frozen,
        &DocumentRecorder::new(&launching.access),
        &ScriptedExecutor::new().with_default(passed()),
        &CheckRegistry::builtin(),
        CancellationToken::new(),
        &options(),
    )
    .await
    .unwrap();
    assert_eq!(
        outcome,
        RunOutcome {
            run_id: "run-early".into(),
            cancelled: true,
            ..RunOutcome::default()
        }
    );
    assert!(
        load_trials(&launching.access, launching.owner(), "run-early")
            .await
            .unwrap()
            .is_empty()
    );
}

#[nuclei::test]
async fn a_marker_written_after_the_last_completion_is_not_a_cancelled_run() {
    let (launching, pack) = launching("captured_rows_count").await;
    let mut request = request(&launching, &pack, "run-late");
    one_slot(&mut request);
    let frozen = freeze(&launching.access, &request, Isolation::Embedded)
        .await
        .unwrap();
    let recorder = MarkAfterComplete {
        inner: DocumentRecorder::new(&launching.access),
        runs_dir: launching.runs_dir(),
    };
    let outcome = execute_frozen(
        &frozen,
        &recorder,
        &ScriptedExecutor::new().with_default(passed()),
        &CheckRegistry::builtin(),
        CancellationToken::new(),
        &options(),
    )
    .await
    .unwrap();
    assert!(
        launching
            .runs_dir()
            .join("run-late")
            .join(CANCEL_MARKER)
            .exists(),
        "the marker landed"
    );
    assert_eq!(outcome.completed, 1);
    assert!(!outcome.cancelled, "the run owes nothing: {outcome:?}");
}

#[nuclei::test]
async fn run_on_an_existing_run_id_clears_the_marker_like_resume() {
    let (launching, pack) = launching("captured_rows_count").await;
    let mut request = request(&launching, &pack, "run-again");
    one_slot(&mut request);
    freeze(&launching.access, &request, Isolation::Embedded)
        .await
        .unwrap();
    let marker = request_cancel(&launching.runs_dir(), "run-again").unwrap();
    let outcome = run(
        &launching.access,
        &request,
        &ScriptedExecutor::new().with_default(passed()),
        &CheckRegistry::builtin(),
        CancellationToken::new(),
        &options(),
    )
    .await
    .unwrap();
    assert_eq!(outcome.completed, 1);
    assert!(!outcome.cancelled);
    assert!(!marker.exists());
}

#[nuclei::test]
async fn a_cancelled_slot_is_planned_again_under_no_infrastructure_retries() {
    let (launching, pack) = launching("captured_rows_count").await;
    let mut request = request(&launching, &pack, "run-abandoned");
    one_slot(&mut request);
    request.max_infra_retries = 0;
    let cancel = CancellationToken::new();
    let outcome = run(
        &launching.access,
        &request,
        &CancelOnFirstExecute {
            run: cancel.clone(),
        },
        &CheckRegistry::builtin(),
        cancel,
        &options(),
    )
    .await
    .unwrap();
    assert_eq!((outcome.completed, outcome.abandoned), (0, 1));

    let resumed = resume(
        &launching.access,
        RunLocation {
            owner: launching.owner(),
            run_id: "run-abandoned",
            runs_dir: &launching.runs_dir(),
        },
        &ScriptedExecutor::new().with_default(passed()),
        &CheckRegistry::builtin(),
        CancellationToken::new(),
        &options(),
    )
    .await
    .unwrap();
    assert_eq!(resumed.completed, 1, "the abandoned attempt spent no retry");
    let mut attempts: Vec<(u32, bool)> =
        load_trials(&launching.access, launching.owner(), "run-abandoned")
            .await
            .unwrap()
            .iter()
            .map(|trial| (trial.identity.attempt, trial.completion.is_some()))
            .collect();
    attempts.sort();
    assert_eq!(attempts, vec![(1, false), (2, true)]);
}

#[nuclei::test]
async fn a_marker_written_mid_trial_interrupts_the_trial_in_flight() {
    let (launching, pack) = launching("captured_rows_count").await;
    let mut request = request(&launching, &pack, "run-mid");
    one_slot(&mut request);
    let executor = MarksThenWaits {
        runs_dir: launching.runs_dir(),
        run_id: "run-mid".into(),
        interrupted: AtomicBool::new(false),
    };
    let outcome = run(
        &launching.access,
        &request,
        &executor,
        &CheckRegistry::builtin(),
        CancellationToken::new(),
        &options(),
    )
    .await
    .unwrap();
    assert!(
        executor.interrupted.load(Ordering::SeqCst),
        "the trial saw its token cancelled"
    );
    assert_eq!((outcome.completed, outcome.abandoned), (0, 1));
    let trials = load_trials(&launching.access, launching.owner(), "run-mid")
        .await
        .unwrap();
    assert_eq!(trials.len(), 1);
    assert!(trials[0].completion.is_none(), "left open for a resume");
}

#[nuclei::test]
async fn per_trial_timeout_cancels_only_timed_out_trial_records_not_evidence_and_continues() {
    let (launching, pack) = launching("captured_rows_count").await;
    let mut request = request(&launching, &pack, "run-timeout");
    request.cells.truncate(1);
    request.trials_per_case = 2;
    request.max_infra_retries = 0;
    request.breaker_threshold = 2;

    // Three consecutive timeouts (> breaker_threshold = 2) must NOT trip the
    // no-evidence breaker; the 4th slot still runs and passes.
    let executor = TimeoutFirstThenPass {
        timeout_count: 3,
        cancelled_count: AtomicUsize::new(0),
        calls: AtomicUsize::new(0),
    };
    let caller = CancellationToken::new();
    let mut opts = options();
    opts.trial_timeout_secs = Some(0);

    let outcome = run(
        &launching.access,
        &request,
        &executor,
        &CheckRegistry::builtin(),
        caller.clone(),
        &opts,
    )
    .await
    .unwrap();

    assert!(
        !caller.is_cancelled(),
        "a per-trial timeout must never cancel the enclosing run"
    );
    assert_eq!(executor.cancelled_count.load(Ordering::SeqCst), 3);
    assert_eq!(
        executor.calls.load(Ordering::SeqCst),
        4,
        "remaining trials must still execute even when consecutive timeouts exceed breaker_threshold"
    );
    assert_eq!(
        (
            outcome.completed,
            outcome.abandoned,
            outcome.not_evidence,
            outcome.breaker_tripped,
            outcome.cancelled
        ),
        (4, 0, 3, false, false),
    );

    let trials = load_trials(&launching.access, launching.owner(), "run-timeout")
        .await
        .unwrap();
    assert_eq!(trials.len(), 4);
    assert!(trials.iter().all(|trial| trial.completion.is_some()));

    let verdicts = load_verdicts(&launching.access, launching.owner(), "run-timeout")
        .await
        .unwrap();
    let infra: Vec<_> = verdicts
        .iter()
        .filter(|verdict| verdict.kind == OutcomeKind::Infrastructure)
        .collect();
    let passed_rows: Vec<_> = verdicts
        .iter()
        .filter(|verdict| verdict.kind == OutcomeKind::Passed)
        .collect();
    assert_eq!(infra.len(), 3, "{verdicts:?}");
    assert!(infra.iter().all(|row| row.score_bp.is_none()));
    assert!(infra.iter().all(|row| row.raw["detail"]
        .as_str()
        .is_some_and(|detail| detail.contains("trial exceeded wall-clock timeout"))));
    assert_eq!(passed_rows.len(), 1, "{verdicts:?}");
}

#[nuclei::test]
async fn teardown_timeout_does_not_overwrite_decided_subject_failure() {
    let (launching, pack) = launching("captured_rows_count").await;
    let mut request = request(&launching, &pack, "run-timeout-decided-fail");
    one_slot(&mut request);
    request.max_infra_retries = 2;

    let mut opts = options();
    opts.trial_timeout_secs = Some(0);
    let outcome = run(
        &launching.access,
        &request,
        &TimeoutAfterDecidedFailure,
        &CheckRegistry::builtin(),
        CancellationToken::new(),
        &opts,
    )
    .await
    .unwrap();
    assert_eq!(
        (outcome.completed, outcome.abandoned, outcome.not_evidence),
        (1, 0, 0),
        "a decided subject failure must be graded and never retried as not_evidence"
    );
    let verdicts = load_verdicts(
        &launching.access,
        launching.owner(),
        "run-timeout-decided-fail",
    )
    .await
    .unwrap();
    assert_eq!(verdicts.len(), 1);
    assert_eq!(verdicts[0].kind, OutcomeKind::ModelAcceptance);
    assert_eq!(verdicts[0].score_bp, Some(0));
}

#[nuclei::test]
async fn cancel_marker_written_during_timeout_teardown_takes_precedence_over_timeout() {
    let (launching, pack) = launching("captured_rows_count").await;
    let mut request = request(&launching, &pack, "run-timeout-marker");
    one_slot(&mut request);
    request.max_infra_retries = 0;

    let executor = MarksDuringTimeoutTeardown {
        runs_dir: launching.runs_dir(),
        run_id: "run-timeout-marker".into(),
    };
    let mut opts = options();
    opts.trial_timeout_secs = Some(0);
    let outcome = run(
        &launching.access,
        &request,
        &executor,
        &CheckRegistry::builtin(),
        CancellationToken::new(),
        &opts,
    )
    .await
    .unwrap();
    assert_eq!(
        (outcome.completed, outcome.abandoned, outcome.cancelled),
        (0, 1, true),
        "a cancel marker written before finalization must abandon for resume rather than recording a timeout"
    );
    let trials = load_trials(&launching.access, launching.owner(), "run-timeout-marker")
        .await
        .unwrap();
    assert_eq!(trials.len(), 1);
    assert!(trials[0].completion.is_none());
}

#[nuclei::test]
async fn teardown_timeout_preserves_completed_acceptance_check_failure() {
    let (launching, pack) = launching("captured_rows_count").await;
    let mut request = request(&launching, &pack, "run-timeout-check-fail");
    one_slot(&mut request);
    request.max_infra_retries = 2;

    let mut opts = options();
    opts.trial_timeout_secs = Some(0);
    let outcome = run(
        &launching.access,
        &request,
        &TimeoutAfterCompletedCheckFailure,
        &CheckRegistry::builtin(),
        CancellationToken::new(),
        &opts,
    )
    .await
    .unwrap();
    assert_eq!(
        (outcome.completed, outcome.abandoned, outcome.not_evidence),
        (1, 0, 0),
        "a completed stage that already failed a registered acceptance check must not be overwritten as retryable not_evidence"
    );
    let verdicts = load_verdicts(
        &launching.access,
        launching.owner(),
        "run-timeout-check-fail",
    )
    .await
    .unwrap();
    assert_eq!(verdicts.len(), 1);
    assert_eq!(
        crate::classify(verdicts[0].kind, verdicts[0].provider_reason),
        crate::EvidenceClass::Fail
    );
    assert_eq!(verdicts[0].score_bp, Some(0));
}
