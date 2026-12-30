use super::*;
use crate::runtime::agent::ProcessLifecycleState;
use crate::test_support::observers::RecordingProcessObserver;
use crate::test_support::readiness::{AcceptingReadinessWriter, PendingReadyWriter};
use nuclei::sync::{Notify, Semaphore};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

#[nuclei::test]
async fn generated_startup_admission_opens_only_after_a_durable_ready() {
    use gents_lean_vocab::families::runtime_startup_admission_become_ready as family;
    for case in family::cases() {
        let db = gents_store::test_support::TestStore::start(
            "startup-ready-family",
            gents_observe::lifecycle_hooks::composition(),
        )
        .await;
        let writer = Arc::new(PendingReadyWriter {
            retry_first: AtomicBool::new(case.input.retry_first),
            entered: Notify::new(),
            release: Semaphore::new(0),
        });
        let (status_owner, status) = RuntimeStatusHandle::start_with_readiness_writer(
            db.node.clone(),
            "did:test:startup-ready",
            writer.clone(),
            std::time::Duration::from_millis(1),
            crate::runtime::storage_fault::StorageFaultObservation::new(),
        );
        status.initialize_startup("general").await.unwrap();
        let gate = super::super::router::RuntimeAdmissionGate::closed();
        let observer = Arc::new(RecordingProcessObserver::default());
        let coordinator = Arc::new(RuntimeLifecycleCoordinator::new(
            gate.clone(),
            status.clone(),
            Some(observer.clone()),
        ));
        if case.input.closing {
            coordinator.begin_shutdown().await.unwrap();
        }
        let task = {
            let coordinator = coordinator.clone();
            nuclei::spawn(async move { coordinator.become_ready().await })
        };
        let (pending_before_write, gate_before_write) = if case.input.closing {
            (false, gate.is_open().await)
        } else {
            writer.entered.notified().await;
            let pending = !task.is_finished();
            let gate = gate.is_open().await;
            writer.release.add_permits(1);
            (pending, gate)
        };
        let applied = task.await.unwrap();
        case.check(family::ReadyObservation {
            pending_before_write,
            gate_before_write,
            applied,
            gate_after_write: gate.is_open().await,
            process: status
                .readiness()
                .observation()
                .process_state()
                .as_str()
                .into(),
            notifications: observer
                .states()
                .iter()
                .map(|state| state.as_str().to_owned())
                .collect(),
        });
        coordinator.begin_shutdown().await.unwrap();
        coordinator.finish_shutdown().await.unwrap();
        status_owner.close().await.unwrap();
        db.node.shutdown().await.unwrap();
    }
}

#[derive(Clone, Copy, Debug)]
enum Run {
    StuckStartThenOrderedStop,
    StopBeforeReady,
    TeardownCutAfterAdmission,
}

/// What each run leaves durable and tells the observer: Recovering only when
/// startup recovery found stuck work, and Shutdown only once nothing this
/// process admitted can still be active.
#[nuclei::test]
async fn the_durable_process_state_and_the_observer_tell_the_same_story() {
    use gents_protocol::node_readiness::NodeReadinessProcessState as Durable;
    let db = gents_store::test_support::TestStore::start(
        "process-lifecycle-runs",
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    for run in [
        Run::StuckStartThenOrderedStop,
        Run::StopBeforeReady,
        Run::TeardownCutAfterAdmission,
    ] {
        let (status_owner, status) = RuntimeStatusHandle::start_with_readiness_writer(
            db.node.clone(),
            "did:test:process-lifecycle",
            Arc::new(AcceptingReadinessWriter),
            std::time::Duration::from_millis(1),
            crate::runtime::storage_fault::StorageFaultObservation::new(),
        );
        status.initialize_startup("general").await.unwrap();
        let observer = Arc::new(RecordingProcessObserver::default());
        let coordinator = RuntimeLifecycleCoordinator::new(
            super::super::router::RuntimeAdmissionGate::closed(),
            status.clone(),
            Some(observer.clone()),
        );
        let (durable, story) = match run {
            Run::StuckStartThenOrderedStop => {
                coordinator.startup_recovered(true).await.unwrap();
                let recovering = status.readiness().observation().process_state();
                assert!(coordinator.become_ready().await.unwrap());
                coordinator.begin_shutdown().await.unwrap();
                coordinator.finish_shutdown().await.unwrap();
                coordinator.finish_run().await.unwrap();
                assert_eq!(recovering, Durable::Recovering, "{run:?}");
                (
                    Durable::Shutdown,
                    vec![
                        ProcessLifecycleState::Recovering,
                        ProcessLifecycleState::Ready,
                        ProcessLifecycleState::ShuttingDown,
                        ProcessLifecycleState::Shutdown,
                    ],
                )
            }
            Run::StopBeforeReady => {
                coordinator.startup_recovered(false).await.unwrap();
                coordinator.finish_run().await.unwrap();
                (
                    Durable::Shutdown,
                    vec![
                        ProcessLifecycleState::ShuttingDown,
                        ProcessLifecycleState::Shutdown,
                    ],
                )
            }
            Run::TeardownCutAfterAdmission => {
                coordinator.startup_recovered(false).await.unwrap();
                assert!(coordinator.become_ready().await.unwrap());
                coordinator.begin_shutdown().await.unwrap();
                coordinator.finish_run().await.unwrap();
                (
                    Durable::ShuttingDown,
                    vec![
                        ProcessLifecycleState::Ready,
                        ProcessLifecycleState::ShuttingDown,
                    ],
                )
            }
        };
        assert_eq!(
            status.readiness().observation().process_state(),
            durable,
            "{run:?}"
        );
        assert_eq!(observer.states(), story, "{run:?}");
        status_owner.close().await.unwrap();
    }
    db.node.shutdown().await.unwrap();
}

/// A router restart reopens admission only while the runtime is not closing.
/// Shutdown closes the gate under the lifecycle lock; the restart's reopen takes
/// that lock too, so once shutdown has begun the gate stays closed.
#[nuclei::test]
async fn a_router_restart_never_reopens_admission_once_shutdown_has_begun() {
    let db = gents_store::test_support::TestStore::start(
        "router-restart-admission",
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    let (status_owner, status) = RuntimeStatusHandle::start_with_readiness_writer(
        db.node.clone(),
        "did:test:router-restart-admission",
        Arc::new(AcceptingReadinessWriter),
        std::time::Duration::from_millis(1),
        crate::runtime::storage_fault::StorageFaultObservation::new(),
    );
    status.initialize_startup("general").await.unwrap();
    let gate = super::super::router::RuntimeAdmissionGate::closed();
    let coordinator = RuntimeLifecycleCoordinator::new(gate.clone(), status.clone(), None);

    // While running, a restarted router may reopen admission.
    coordinator.reopen_admission_for_router_restart().await;
    assert!(
        gate.is_open().await,
        "a restart reopens admission while running"
    );

    // Shutdown closes the gate. A restart that lands after it must not reopen.
    coordinator.begin_shutdown().await.unwrap();
    assert!(!gate.is_open().await);
    coordinator.reopen_admission_for_router_restart().await;
    assert!(
        !gate.is_open().await,
        "a restart must not reopen admission once shutdown has begun"
    );

    coordinator.finish_shutdown().await.unwrap();
    status_owner.close().await.unwrap();
    db.node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn recovery_mode_keeps_admission_closed_and_shuts_down_cleanly() {
    use gents_protocol::node_readiness::NodeReadinessProcessState as Durable;
    let db = gents_store::test_support::TestStore::start(
        "recovery-mode-lifecycle",
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    let (status_owner, status) = RuntimeStatusHandle::start_with_readiness_writer(
        db.node.clone(),
        "did:test:recovery-mode-lifecycle",
        Arc::new(AcceptingReadinessWriter),
        std::time::Duration::from_millis(1),
        crate::runtime::storage_fault::StorageFaultObservation::new(),
    );
    status.initialize_startup("general").await.unwrap();
    let gate = super::super::router::RuntimeAdmissionGate::closed();
    let observer = Arc::new(RecordingProcessObserver::default());
    let coordinator =
        RuntimeLifecycleCoordinator::new(gate.clone(), status.clone(), Some(observer.clone()));

    // Open admission first so entering recovery mode proves it actively closes the gate.
    coordinator.reopen_admission_for_router_restart().await;
    assert!(
        gate.is_open().await,
        "precondition: admission gate must be open before enter_recovery_mode"
    );

    coordinator.startup_recovered(false).await.unwrap();
    coordinator.enter_recovery_mode().await.unwrap();
    assert_eq!(
        status.readiness().observation().process_state(),
        Durable::Recovering,
        "fenced recovery mode must durably publish Recovering"
    );
    assert!(
        !gate.is_open().await,
        "fenced recovery mode must close request admission"
    );

    // Once fenced in recovery mode, neither router restarts nor become_ready
    // may reopen admission.
    coordinator.reopen_admission_for_router_restart().await;
    assert!(
        !gate.is_open().await,
        "router restart must not reopen admission while recovery-fenced"
    );
    assert!(
        !coordinator.become_ready().await.unwrap(),
        "become_ready must be refused while recovery-fenced"
    );
    assert!(!gate.is_open().await);

    coordinator.finish_run().await.unwrap();
    assert_eq!(
        status.readiness().observation().process_state(),
        Durable::Shutdown
    );
    assert_eq!(
        observer.states(),
        vec![
            ProcessLifecycleState::Recovering,
            ProcessLifecycleState::ShuttingDown,
            ProcessLifecycleState::Shutdown,
        ]
    );

    status_owner.close().await.unwrap();
    db.node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn recovery_mode_deduplicates_recovering_and_ignores_closing_state() {
    let db = gents_store::test_support::TestStore::start(
        "recovery-mode-notify-dedup",
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    let (status_owner, status) = RuntimeStatusHandle::start_with_readiness_writer(
        db.node.clone(),
        "did:test:recovery-mode-notify-dedup",
        Arc::new(AcceptingReadinessWriter),
        std::time::Duration::from_millis(1),
        crate::runtime::storage_fault::StorageFaultObservation::new(),
    );
    status.initialize_startup("general").await.unwrap();

    // Case 1: stuck_requests=true followed by enter_recovery_mode emits Recovering once.
    let observer = Arc::new(RecordingProcessObserver::default());
    let coordinator = RuntimeLifecycleCoordinator::new(
        super::super::router::RuntimeAdmissionGate::closed(),
        status.clone(),
        Some(observer.clone()),
    );
    coordinator.startup_recovered(true).await.unwrap();
    coordinator.enter_recovery_mode().await.unwrap();
    coordinator.finish_run().await.unwrap();
    assert_eq!(
        observer.states(),
        vec![
            ProcessLifecycleState::Recovering,
            ProcessLifecycleState::ShuttingDown,
            ProcessLifecycleState::Shutdown,
        ]
    );
    status_owner.close().await.unwrap();

    // Case 2: begin_shutdown followed by enter_recovery_mode emits no spurious Recovering.
    let (status_owner_2, status_2) = RuntimeStatusHandle::start_with_readiness_writer(
        db.node.clone(),
        "did:test:recovery-mode-closing-guard",
        Arc::new(AcceptingReadinessWriter),
        std::time::Duration::from_millis(1),
        crate::runtime::storage_fault::StorageFaultObservation::new(),
    );
    status_2.initialize_startup("general").await.unwrap();
    let observer_2 = Arc::new(RecordingProcessObserver::default());
    let coordinator_2 = RuntimeLifecycleCoordinator::new(
        super::super::router::RuntimeAdmissionGate::closed(),
        status_2.clone(),
        Some(observer_2.clone()),
    );
    coordinator_2.begin_shutdown().await.unwrap();
    coordinator_2.enter_recovery_mode().await.unwrap();
    coordinator_2.finish_shutdown().await.unwrap();
    assert_eq!(
        observer_2.states(),
        vec![
            ProcessLifecycleState::ShuttingDown,
            ProcessLifecycleState::Shutdown,
        ]
    );

    status_owner_2.close().await.unwrap();
    db.node.shutdown().await.unwrap();
}
