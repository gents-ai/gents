use crate::node_scope::ContextCalls as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crypto::keys::PrivateKey;
use defra_core::signing::{RemoteSigner, SigningAuthorization, SigningConfig, SigningKeyType};
use defra_node::Node as EmbeddedNode;
use identity::{Identity as _, RawIdentity};
use nuclei::sync::Notify;

use super::{
    mutation_write_gate, ConfigAccess, ConfigApplyTxn, NativeOperationTracker, TxnBackend,
    EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT,
};
use crate::config_client::write_telemetry::WriteOperation;

fn gate_owns_operation(gate: &super::MutationWriteGate, operation: &str) -> bool {
    gate.owners
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .values()
        .any(|owner| owner.operation.as_str() == operation)
}

struct BlockingSigner {
    private_key: Vec<u8>,
    armed: AtomicBool,
    entered: Notify,
    released: Mutex<bool>,
    resume: Condvar,
}

impl BlockingSigner {
    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.resume.notify_all();
    }
}

impl RemoteSigner for BlockingSigner {
    fn sign_sync(
        &self,
        data: &[u8],
        _authorization: Option<&SigningAuthorization>,
    ) -> defra_core::Result<Vec<u8>> {
        if self.armed.swap(false, Ordering::AcqRel) {
            self.entered.notify_one();
            let mut released = self.released.lock().unwrap();
            while !*released {
                released = self.resume.wait(released).unwrap();
            }
        }
        let key = crypto::Secp256k1PrivateKey::from_bytes(&self.private_key)
            .map_err(|error| defra_core::signing::SignFailure::refused(error.to_string()))?;
        key.sign(data)
            .map_err(|error| defra_core::signing::SignFailure::refused(error.to_string()).into())
    }
}

/// An assertion failure must also unblock DefraDB's real signing thread before
/// the test runtime shuts down and joins its workers.
struct ReleaseSignerOnDrop(Arc<BlockingSigner>);

impl Drop for ReleaseSignerOnDrop {
    fn drop(&mut self) {
        self.0.release();
    }
}

async fn signed_node() -> (Arc<EmbeddedNode>, Arc<BlockingSigner>, ReleaseSignerOnDrop) {
    let identity = RawIdentity::from_secp256k1(crypto::generate_secp256k1().unwrap()).unwrap();
    let did = identity.did().unwrap().to_string();
    let signer = Arc::new(BlockingSigner {
        private_key: identity.private_key_bytes(),
        armed: AtomicBool::new(false),
        entered: Notify::new(),
        released: Mutex::new(false),
        resume: Condvar::new(),
    });
    defra_core::signing::store_identity(
        &did,
        SigningConfig {
            key_type: SigningKeyType::Secp256k1,
            private_key_bytes: Vec::new(),
            public_key_bytes: identity.public_key_bytes(),
            public_key_hex: String::new(),
            remote_signer: Some(signer.clone()),
            signing_authorization: None,
        },
    )
    .expect("the signing identity registers");
    let release = ReleaseSignerOnDrop(signer.clone());
    let node = Arc::new(
        EmbeddedNode::builder()
            .with_node_identity_did(did)
            .build()
            .await
            .unwrap(),
    );
    ConfigAccess::local(node.clone())
        .add_collection("type NativeCompletionProbe { value: String }")
        .await
        .unwrap();
    (node, signer, release)
}

#[nuclei::test(builder = "crate::test_support::test_runtime_builder")]
async fn slow_execute_follows_the_lean_deadline_and_delivers_one_result() {
    for case in gents_lean_vocab::families::native_completion_execute_deadline::cases::<String>() {
        let (node, _signer, _release_on_panic) = signed_node().await;
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let txn = if case.input.periodic_renewal {
            ConfigApplyTxn::begin_execution_renewal_for_test(&node).await
        } else {
            ConfigApplyTxn::begin_local(&node, None).await
        }
        .unwrap();
        let deadline = {
            let execute = ConfigApplyTxn::with_native_operation_pause(
                entered.clone(),
                release.clone(),
                txn.execute(
                    r#"mutation { create_NativeCompletionProbe(input: {value: "slow"}) {_docID} }"#,
                ),
            );
            let mut execute = std::pin::pin!(execute);
            nuclei::select! {
                () = entered.notified() => {}
                result = &mut execute => panic!("statement returned before dispatch: {result:?}"),
            }
            nuclei::time::pause();
            nuclei::time::advance(EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT).await;
            let result = futures::poll!(execute.as_mut());
            nuclei::time::resume();
            release.notify_one();
            match result {
                std::task::Poll::Pending => {
                    execute.await.unwrap();
                    "callback"
                }
                std::task::Poll::Ready(result) => {
                    let error = result.expect_err("held statement cannot have succeeded");
                    assert!(crate::config_client::is_transaction_step_unavailable(
                        &error
                    ));
                    "storage_step"
                }
            }
        };
        case.check(deadline.to_owned());
        if txn.embedded_poisoned() {
            let TxnBackend::Embedded {
                native_operations, ..
            } = &txn.backend
            else {
                unreachable!()
            };
            native_operations.wait_idle().await;
            drop(txn);
        } else {
            txn.commit().await.unwrap();
            let rows = ConfigAccess::local(node.clone())
                .execute("{ NativeCompletionProbe { value } }")
                .await
                .unwrap();
            assert_eq!(
                rows["data"]["NativeCompletionProbe"],
                serde_json::json!([{"value":"slow"}])
            );
        }
        node.shutdown().await.unwrap();
    }
}

#[nuclei::test(builder = "crate::test_support::test_runtime_builder")]
async fn lean_auto_commit_completion_owns_the_real_signed_worker() {
    for case in
        gents_lean_vocab::families::native_completion_auto_commit_scenario::cases::<String>()
    {
        let mut observed = Vec::new();
        let (node, signer, _release_on_panic) = signed_node().await;
        let gate = mutation_write_gate(&node);
        let mut capacity_fillers = Vec::new();
        let mut caller = None;
        for event in &case.input.events {
            match event.as_str() {
                "native_started" => {
                    signer.armed.store(true, Ordering::Release);
                    let node = node.clone();
                    caller = Some(nuclei::spawn(async move {
                        ConfigAccess::write_local(
                            &node,
                            "test.native_completion.actual_signer",
                            "mutation { create_NativeCompletionProbe(input: {value: \"persisted\"}) {_docID} }",
                        )
                        .await
                    }));
                    nuclei::time::timeout(Duration::from_secs(10), signer.entered.notified())
                        .await
                        .expect("the real signed database worker reaches the signer");
                    for _ in 1..super::MUTATION_WRITE_GATE_CAPACITY {
                        capacity_fillers.push(
                            gate.acquire(
                                WriteOperation::new("test.native_completion.capacity_filler")
                                    .unwrap(),
                            )
                            .await
                            .expect("fill the admission pool while the modeled owner is blocked"),
                        );
                    }
                }
                "caller_timed_out" => {
                    nuclei::time::pause();
                    nuclei::time::advance(EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT).await;
                    let result = caller.take().unwrap().join().await.unwrap();
                    nuclei::time::resume();
                    let error = result.expect_err("caller must observe timeout");
                    assert!(
                        crate::config_client::is_transaction_step_unavailable(&error),
                        "{}: unfinished storage work remains an availability failure",
                        case.input.name
                    );
                }
                "caller_cancelled" => {
                    let task = caller.take().unwrap();
                    task.abort();
                    assert!(task.join().await.unwrap_err().is_cancelled());
                }
                "native_returned" => {
                    signer.release();
                    let acquired = nuclei::time::timeout(
                        Duration::from_secs(10),
                        gate.acquire(
                            WriteOperation::new("test.native_completion.drained").unwrap(),
                        ),
                    )
                    .await
                    .expect("completed native worker releases its gate")
                    .unwrap();
                    drop(acquired);
                    capacity_fillers.clear();
                    continue;
                }
                "gate_release_requested" => {}
                other => panic!("unsupported native auto-commit action {other}"),
            }
            observed.push(gate_owns_operation(
                &gate,
                "test.native_completion.actual_signer",
            ));
        }
        assert!(
            caller.is_none(),
            "{} must account for its caller",
            case.input.name
        );
        let data = ConfigAccess::local(node.clone())
            .execute("{ NativeCompletionProbe { value } }")
            .await
            .unwrap();
        assert_eq!(
            data["data"]["NativeCompletionProbe"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            data["data"]["NativeCompletionProbe"][0]["value"],
            "persisted"
        );
        node.shutdown().await.expect("node shutdown");
        case.check(observed);
    }
}

async fn wait_for_native_count(tracker: &NativeOperationTracker, expected: usize) {
    nuclei::time::timeout(Duration::from_secs(10), async {
        loop {
            let count = tracker.state.lock().unwrap().in_flight;
            if count == expected {
                return;
            }
            nuclei::task::yield_now().await;
        }
    })
    .await
    .expect("native operation count reaches the modeled observation");
}

#[nuclei::test(builder = "crate::test_support::test_runtime_builder")]
async fn lean_abandoned_registry_retains_gate_until_every_native_operation_drains() {
    for case in gents_lean_vocab::families::native_completion_registry_scenario::cases::<String>() {
        case.check(abandoned_registry_observations(&case.input.events).await);
    }
}

async fn abandoned_registry_observations(
    events: &[String],
) -> gents_lean_vocab::families::native_completion_registry_scenario::RegistryOutput {
    let operation_count = events
        .iter()
        .filter(|event| event.as_str() == "native_started")
        .count();
    let mut checkpoints = Vec::new();
    let (node, _signer, _release_on_panic) = signed_node().await;
    let txn = ConfigApplyTxn::begin_local(&node, None).await.unwrap();
    txn.execute(
        r#"mutation { create_NativeCompletionProbe(input: { value: "uncommitted" }) { _docID } }"#,
    )
    .await
    .unwrap();
    let (tracker, handle) = match &txn.backend {
        TxnBackend::Embedded {
            native_operations,
            handle,
            ..
        } => (native_operations.clone(), handle.clone()),
        _ => unreachable!(),
    };
    let gate = mutation_write_gate(&node);
    let mut capacity_fillers = Vec::new();
    for _ in 1..super::MUTATION_WRITE_GATE_CAPACITY {
        capacity_fillers.push(
            gate.acquire(WriteOperation::new("test.native_completion.capacity_filler").unwrap())
                .await
                .expect("fill admission capacity while the modeled transaction owns its lease"),
        );
    }
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let worker_release = release.clone();
    let caller = nuclei::spawn(async move {
        ConfigApplyTxn::with_native_operation_pause(entered, worker_release, async {
            futures::future::join_all((0..operation_count).map(|_| {
                nuclei::time::timeout(
                    super::EMBEDDED_TRANSACTION_CALLBACK_TIMEOUT,
                    txn.execute("{ NativeCompletionProbe { value } }"),
                )
            }))
            .await
        })
        .await
    });
    wait_for_native_count(&tracker, operation_count).await;
    nuclei::time::pause();
    nuclei::time::advance(super::EMBEDDED_TRANSACTION_CALLBACK_TIMEOUT).await;
    let results = caller.join().await.unwrap();
    nuclei::time::resume();
    assert!(results.iter().all(Result::is_err));

    let response = node
        .execute_request_in_txn(
            defra_node::QueryRequest::new("{ NativeCompletionProbe { value } }"),
            &handle,
        )
        .await;
    checkpoints.push(
        gents_lean_vocab::families::native_completion_registry_scenario::RegistryView {
            native_outstanding: tracker.state.lock().unwrap().in_flight as u64,
            gate_held: gate_owns_operation(&gate, "test.begin_local"),
            registry_abandoned: response.has_errors(),
        },
    );

    release.notify_one();
    wait_for_native_count(&tracker, operation_count - 1).await;
    let response = node
        .execute_request_in_txn(
            defra_node::QueryRequest::new("{ NativeCompletionProbe { value } }"),
            &handle,
        )
        .await;
    checkpoints.push(
        gents_lean_vocab::families::native_completion_registry_scenario::RegistryView {
            native_outstanding: tracker.state.lock().unwrap().in_flight as u64,
            gate_held: gate_owns_operation(&gate, "test.begin_local"),
            registry_abandoned: response.has_errors(),
        },
    );

    release.notify_one();
    let acquire_after_drain =
        gate.acquire(WriteOperation::new("test.native_completion.all_drained").unwrap());
    let acquired = nuclei::time::timeout(Duration::from_secs(10), acquire_after_drain)
        .await
        .unwrap()
        .unwrap();
    drop(acquired);
    assert!(!gate_owns_operation(&gate, "test.begin_local"));
    drop(capacity_fillers);
    let native_outstanding = tracker.state.lock().unwrap().in_flight as u64;
    checkpoints.push(
        gents_lean_vocab::families::native_completion_registry_scenario::RegistryView {
            native_outstanding,
            gate_held: gate.permits.available_permits() < super::MUTATION_WRITE_GATE_CAPACITY,
            registry_abandoned: tracker.is_abandoned(),
        },
    );
    let retry_started = tracker.start().is_ok();
    let response = ConfigAccess::local(node.clone())
        .execute("{ NativeCompletionProbe { value } }")
        .await
        .unwrap();
    assert_eq!(
        response["data"]["NativeCompletionProbe"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    node.shutdown().await.expect("node shutdown");
    gents_lean_vocab::families::native_completion_registry_scenario::RegistryOutput {
        checkpoints,
        retry_started,
    }
}

type TransactionTraceView =
    gents_lean_vocab::families::native_completion_transaction_trace::TraceView;

pub(super) async fn native_owner_dropped(
    node: &EmbeddedNode,
    handle: &query::TransactionHandle,
) -> bool {
    node.execute_request_in_txn(
        defra_node::QueryRequest::new("{ NativeCompletionProbe { value } }"),
        handle,
    )
    .await
    .has_errors()
}

async fn release_outstanding_native(tracker: &NativeOperationTracker, release: &Notify) {
    loop {
        let outstanding = tracker.state.lock().unwrap().in_flight;
        if outstanding == 0 {
            return;
        }
        release.notify_one();
        wait_for_native_count(tracker, outstanding - 1).await;
    }
}

#[nuclei::test(builder = "crate::test_support::test_runtime_builder")]
async fn lean_abandoned_transaction_defers_explicit_rollback_to_its_drop() {
    for case in gents_lean_vocab::families::native_completion_transaction_trace::cases::<String>() {
        let observed = abandoned_transaction_trace(&case.input.events).await;
        case.check(observed);
    }
}

async fn abandoned_transaction_trace(events: &[String]) -> Vec<TransactionTraceView> {
    let (node, _signer, _release_on_panic) = signed_node().await;
    let gate = mutation_write_gate(&node);
    let mut txn = Some(Arc::new(
        ConfigApplyTxn::begin_local(&node, None).await.unwrap(),
    ));
    let (tracker, handle) = match &txn.as_ref().unwrap().backend {
        TxnBackend::Embedded {
            native_operations,
            handle,
            ..
        } => (native_operations.clone(), handle.clone()),
        _ => unreachable!(),
    };
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let mut observed = Vec::new();
    let mut caller_timed_out = false;
    let mut rollback_returned = false;
    let mut retry_started = false;
    let mut callers = Vec::new();
    for event in events {
        match event.as_str() {
            "native_started" => {
                let txn = Arc::clone(txn.as_ref().unwrap());
                let mut caller = Box::pin(ConfigApplyTxn::with_native_operation_pause(
                    entered.clone(),
                    release.clone(),
                    async move {
                        nuclei::time::timeout(
                            super::EMBEDDED_TRANSACTION_CALLBACK_TIMEOUT,
                            txn.execute("{ NativeCompletionProbe { value } }"),
                        )
                        .await
                    },
                ));
                let expected = tracker.state.lock().unwrap().in_flight + 1;
                nuclei::select! {
                    _ = caller.as_mut() => panic!("the paused native statement cannot return"),
                    () = wait_for_native_count(&tracker, expected) => {}
                }
                callers.push(caller);
            }
            "caller_timed_out" => {
                nuclei::time::pause();
                nuclei::time::advance(super::EMBEDDED_TRANSACTION_CALLBACK_TIMEOUT).await;
                for caller in callers.drain(..) {
                    caller.await.expect_err("the caller times out");
                }
                nuclei::time::resume();
                caller_timed_out = true;
            }
            "caller_cancelled" => callers.clear(),
            "native_returned" => {
                let outstanding = tracker.state.lock().unwrap().in_flight;
                release.notify_one();
                wait_for_native_count(&tracker, outstanding - 1).await;
            }
            "rollback_returned" => {
                assert!(
                    callers.is_empty(),
                    "an explicit rollback owns the transaction"
                );
                let txn =
                    Arc::get_mut(txn.as_mut().unwrap()).expect("no caller holds the transaction");
                rollback_returned |= txn.rollback_inner().await.is_ok();
            }
            "retry_requested" => {
                retry_started |= tracker.start().is_ok();
            }
            "registry_abandoned" => {
                assert!(
                    callers.is_empty(),
                    "dropping the transaction ends its callers"
                );
                let owned =
                    Arc::into_inner(txn.take().unwrap()).expect("no caller holds the transaction");
                drop(owned);
            }
            "gate_release_requested" => {}
            other => panic!("unsupported native transaction action {other}"),
        }
        let registry_abandoned = native_owner_dropped(&node, &handle).await;
        observed.push(TransactionTraceView {
            caller_abandonment_observed: tracker.is_abandoned() && caller_timed_out,
            native_outstanding: tracker.state.lock().unwrap().in_flight as u64,
            registry_abandoned,
            rollback_returned,
            gate_held: gate_owns_operation(&gate, "test.begin_local"),
            retry_started,
        });
    }
    drop(callers);
    release_outstanding_native(&tracker, &release).await;
    drop(txn);
    node.shutdown().await.expect("node shutdown");
    observed
}
