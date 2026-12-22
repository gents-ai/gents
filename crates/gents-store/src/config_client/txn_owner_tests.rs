use crate::node_scope::ContextCalls as _;
use gents_protocol::error_chain::ErrorChain;
use rapidhash::{HashSetExt, RapidHashSet};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

type TestError = Box<dyn std::error::Error + Send + Sync>;
type Result<T = (), E = TestError> = std::result::Result<T, E>;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use defra_node::Node as EmbeddedNode;
use nuclei::sync::{Barrier, Notify};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::field::{Field, Visit};
use tracing_subscriber::layer::{Context as LayerContext, SubscriberExt};
use tracing_subscriber::{Layer, Registry};

use super::{
    ConfigAccess, ConfigApplyTxn, IdempotentTransactionRetry, TransactionOutcome, TxnBackend,
};
use crate::config_client::write_telemetry::WRITE_ATTEMPT_EVENT_TARGET;
use crate::identity::NodeIdentity;

fn transaction_id(txn: &ConfigApplyTxn<'_>) -> String {
    match &txn.backend {
        TxnBackend::Http { id, .. } => id.clone(),
        TxnBackend::Embedded { handle, .. } => handle.as_str().to_owned(),
    }
}

#[nuclei::test]
async fn tracked_transaction_finality_distinguishes_rejection_from_lost_receipt() {
    let cases =
        nuclei::task::spawn_blocking(|| {
            gents_lean_vocab::families::contracts_pack_installation_finality_transaction::cases::<
                String,
            >()
        })
        .join()
        .await
        .unwrap();
    let node = Arc::new(crate::test_support::node_builder().build().await.unwrap());
    let access = ConfigAccess::local(node.clone());
    access
        .add_collection("type FinalityProbe { value: Int }")
        .await
        .unwrap();
    let created = ConfigAccess::write_local(
        &node,
        "test.finality.probe",
        "mutation { create_FinalityProbe(input: {value: 0}) { _docID } }",
    )
    .await
    .unwrap();
    let probe = crate::graphql::created_doc_id(&created, "FinalityProbe").unwrap();
    for case in cases {
        let unconfirmed = match case.input.attempts.as_slice() {
            [first, second] if first == "no_commit" && second == "no_commit" => {
                let attempts = AtomicUsize::new(0);
                let concurrent = async {
                    ConfigAccess::write_local(
                        &node,
                        "test.finality.concurrent",
                        &format!(
                            "mutation {{ update_FinalityProbe(docID: \"{probe}\", input: {{value: 2}}) {{ _docID }} }}"
                        ),
                    )
                    .await
                    .unwrap();
                };
                let (result, paused) = ConfigApplyTxn::with_concurrent_write_before_commit(
                    access.transact_write_with_finality("test.finality.conflict", |txn| {
                        let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                        let probe = probe.clone();
                        Box::pin(async move {
                            anyhow::ensure!(attempt == 0, "reject the repeated callback");
                            txn.execute(&format!(
                                "mutation {{ update_FinalityProbe(docID: \"{probe}\", input: {{value: 1}}) {{ _docID }} }}"
                            ))
                            .await?;
                            Ok::<(), anyhow::Error>(())
                        })
                    }),
                    concurrent,
                )
                .await;
                assert!(paused, "the first attempt paused before its commit");
                assert_eq!(
                    attempts.load(Ordering::SeqCst),
                    2,
                    "the confirmed conflict abort runs the callback again"
                );
                result.unwrap_err().unconfirmed
            }
            [attempt] if attempt == "no_commit" => {
                access
                    .transact_write_with_finality("test.finality.callback", |_txn| {
                        Box::pin(async {
                            Err::<(), anyhow::Error>(anyhow::anyhow!("reject callback"))
                        })
                    })
                    .await
                    .unwrap_err()
                    .unconfirmed
            }
            [attempt] if attempt == "unknown_commit" => {
                let (lost, fired) = ConfigApplyTxn::with_post_commit_receipt_loss_for_operation(
                    Some("test.finality.receipt"),
                    access.transact_write_with_finality("test.finality.receipt", |_txn| {
                        Box::pin(async { Ok::<(), anyhow::Error>(()) })
                    }),
                )
                .await;
                assert!(fired);
                lost.unwrap_err().unconfirmed
            }
            other => panic!("the finality scenario has no attempt history {other:?}"),
        };
        case.check(
            gents_lean_vocab::families::contracts_pack_installation_finality_transaction::FinalityOutput {
                unconfirmed,
            },
        );
    }
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn http_transaction_cursors_keep_all_pages() {
    let root = tempfile::tempdir().unwrap();
    let key = root.path().join("cursor.key");
    let identity = nuclei::task::spawn_blocking(move || {
        crate::identity::KeyIdentity::load_or_create(key, None)
    })
    .join()
    .await
    .unwrap()
    .unwrap();
    let listener = nuclei::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/api/v0/graphql", listener.local_addr().unwrap());
    let node = Arc::new(
        EmbeddedNode::builder()
            .with_node_identity_did(identity.did())
            .with_node_acp_enabled()
            .with_http(defra_node::HttpConfig::with_listener(listener.into_inner()).unwrap())
            .build()
            .await
            .unwrap(),
    );
    ConfigAccess::local(node.clone())
        .add_collection("type CursorTransportProbe { value: Int }")
        .await
        .unwrap();
    let rows = (0..66)
        .map(|value| format!("{{value:{value}}}"))
        .collect::<Vec<_>>()
        .join(",");
    ConfigAccess::write_local(
        &node,
        "test.cursor_transport.seed",
        &format!("mutation {{ create_CursorTransportProbe(input:[{rows}]) {{ _docID }} }}",),
    )
    .await
    .unwrap();
    let access = ConfigAccess::Graphql(
        super::GraphqlEndpoint::as_principal(endpoint, identity.did())
            .with_client_signing_capability(identity.client_signing_capability().unwrap())
            .unwrap(),
    );
    let rows = access
        .transact_readonly("test.cursor_transport.read", |txn| {
            Box::pin(async move {
                txn.cursor_rows("CursorTransportProbe", "_docID value", "")
                    .await
            })
        })
        .await
        .unwrap();
    assert_eq!(rows.len(), 66);
    let mut values: Vec<_> = rows
        .iter()
        .map(|row| row["value"].as_i64().unwrap())
        .collect();
    values.sort();
    assert_eq!(values, (0..66).collect::<Vec<_>>());
    let lengths = access
        .transact_readonly("test.cursor_transport.pages", |txn| {
            Box::pin(async move {
                let mut lengths = Vec::new();
                let mut cursor = txn.cursor_scan("CursorTransportProbe", "_docID value", "");
                while let Some(page) = cursor.next_page().await? {
                    lengths.push(page.len());
                }
                assert!(cursor.next_page().await?.is_none());
                Ok::<_, super::ConfigClientError>(lengths)
            })
        })
        .await
        .unwrap();
    assert_eq!(lengths, [64, 2]);
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn config_access_entry_admission_matches_lean() {
    let node = Arc::new(EmbeddedNode::builder().build().await.unwrap());
    ConfigAccess::local(Arc::clone(&node))
        .add_collection("type ReadGateProbe { value: String }")
        .await
        .unwrap();
    ConfigAccess::write_local(
        &node,
        "test.read_gate_seed",
        r#"mutation { create_ReadGateProbe(input: {value: "ready"}) {_docID} }"#,
    )
    .await
    .unwrap();
    let gate = super::mutation_write_gate(&node);
    for (case_index, case) in
        gents_lean_vocab::families::storage_write_gate_admission_entry::cases::<String>()
            .into_iter()
            .enumerate()
    {
        let mut held = Vec::new();
        for _ in 0..case.input.held {
            held.push(
                gate.acquire(
                    crate::config_client::write_telemetry::WriteOperation::new(
                        "test.hold_mutation_gate_for_entry",
                    )
                    .unwrap(),
                )
                .await
                .unwrap(),
            );
        }
        let operation_node = Arc::clone(&node);
        let read_only = match case.input.operation.as_str() {
            "read_only" => true,
            "write" => false,
            other => panic!("unknown operation {other}"),
        };
        let mut operation = nuclei::spawn(async move {
            if read_only {
                let access = ConfigAccess::local(operation_node);
                access
                    .transact_readonly("test.config_access_readonly", |txn| {
                        Box::pin(async move {
                            txn.execute(
                                r#"{ ReadGateProbe(filter: {value: {_eq: "ready"}}) { value } }"#,
                            )
                            .await
                        })
                    })
                    .await
                    .map(|response| response["data"]["ReadGateProbe"][0]["value"] == "ready")
                    .map_err(|error| format!("{error:#}"))
            } else {
                ConfigAccess::write_local(
                    &operation_node,
                    "test.config_access_entry_write",
                    &format!(
                        r#"mutation {{ create_ReadGateProbe(input: {{value: "next-{case_index}"}}) {{_docID}} }}"#
                    ),
                )
                .await
                .map(|_| true)
                .map_err(|error| format!("{error:#}"))
            }
        });
        let proceeded = nuclei::select! {
            result = &mut operation => {
                assert!(result.unwrap(), "{:?}", case.input);
                true
            }
            () = wait_for_gate_waiters(&gate, 1) => false,
        };
        drop(held);
        if !proceeded {
            assert!(operation.join().await.unwrap().unwrap(), "{:?}", case.input);
        }
        case.check(proceeded);
    }
    node.shutdown().await.expect("node shutdown");
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

async fn fill_write_gate(
    gate: &Arc<super::MutationWriteGate>,
    first_operation: &'static str,
) -> Vec<super::MutationWriteGuard> {
    let mut guards = Vec::with_capacity(super::MUTATION_WRITE_GATE_CAPACITY);
    for index in 0..super::MUTATION_WRITE_GATE_CAPACITY {
        let operation = if index == 0 {
            first_operation
        } else {
            "test.additional_gate_holder"
        };
        guards.push(
            gate.acquire(
                crate::config_client::write_telemetry::WriteOperation::new(operation).unwrap(),
            )
            .await
            .unwrap(),
        );
    }
    guards
}

#[derive(Clone, Default)]
struct EventCapture {
    events: CapturedEvents,
}

#[derive(Default)]
struct EventFields(BTreeMap<String, String>);

impl Visit for EventFields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_owned(), value.to_owned());
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.0.insert(field.name().to_owned(), value.to_string());
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0.insert(field.name().to_owned(), value.to_string());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }
}

impl<S> Layer<S> for EventCapture
where
    S: tracing::Subscriber,
{
    fn on_event(&self, event: &tracing::Event<'_>, _context: LayerContext<'_, S>) {
        if event.metadata().target() != WRITE_ATTEMPT_EVENT_TARGET {
            return;
        }
        let mut fields = EventFields::default();
        event.record(&mut fields);
        fields.0.insert(
            "level".to_owned(),
            event.metadata().level().as_str().to_owned(),
        );
        lock(&self.events).push(fields.0);
    }
}

type CapturedEvents = Arc<Mutex<Vec<BTreeMap<String, String>>>>;

fn write_attempt_capture() -> (CapturedEvents, tracing::Dispatch) {
    crate::test_support::enable_scoped_event_capture();
    let telemetry = EventCapture::default();
    let events = Arc::clone(&telemetry.events);
    (
        events,
        tracing::Dispatch::new(Registry::default().with(telemetry)),
    )
}

#[test]
fn write_attempt_capture_sees_a_callsite_first_reached_on_an_unsubscribed_thread() {
    fn emit() {
        tracing::info!(target: WRITE_ATTEMPT_EVENT_TARGET, "probe");
    }
    let (events, subscriber) = write_attempt_capture();
    let _subscriber_guard = tracing::dispatcher::set_default(&subscriber);

    std::thread::spawn(emit)
        .join()
        .expect("unsubscribed thread reaches the callsite first");
    emit();

    assert_eq!(lock(&events).len(), 1);
}

/// Property: each write attempt through the transaction owner emits exactly
/// one write-attempt event, in the awaited flow of the attempt, at DEBUG for a
/// clean known no-op commit and INFO for a mutation. Capture relies on
/// `enable_scoped_event_capture`, since tracing's process-wide callsite
/// interest would otherwise depend on which test thread reached it first.
#[nuclei::test]
async fn clean_known_noop_commit_is_debug_but_mutation_is_info() {
    let node = Arc::new(EmbeddedNode::builder().build().await.unwrap());
    node.add_collection("type WriteTelemetryLevelProbe { value: String }")
        .await
        .unwrap();
    let (events, subscriber) = write_attempt_capture();
    let _subscriber_guard = tracing::dispatcher::set_default(&subscriber);

    ConfigAccess::transact_local_write(&node, None, "test.clean_noop", |_| {
        Box::pin(async { Ok::<_, TestError>(()) })
    })
    .await
    .unwrap();
    ConfigAccess::transact_local_write(&node, None, "test.non_noop", |txn| {
        Box::pin(async move {
            txn.execute(r#"mutation { create_WriteTelemetryLevelProbe(input: { value: "changed" }) { _docID } }"#)
                .await?;
            Ok::<_, TestError>(())
        })
    })
    .await
    .unwrap();

    let events = std::mem::take(&mut *lock(&events));
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].get("level").map(String::as_str), Some("DEBUG"));
    assert_eq!(
        events[0].get("outcome").map(String::as_str),
        Some("committed")
    );
    assert_eq!(
        events[0].get("affected_documents").map(String::as_str),
        Some("0")
    );
    assert_eq!(events[1].get("level").map(String::as_str), Some("INFO"));
    assert_eq!(
        events[1].get("affected_documents").map(String::as_str),
        Some("1")
    );
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test(start_paused = true)]
async fn queued_auto_commit_cancellation_is_not_reported_as_native_pending() {
    let node = Arc::new(EmbeddedNode::builder().build().await.unwrap());
    let gate = super::mutation_write_gate(&node);
    let held = fill_write_gate(&gate, "test.hold_auto_commit_gate").await;
    let (events, subscriber) = write_attempt_capture();
    let _subscriber_guard = tracing::dispatcher::set_default(&subscriber);

    let result = nuclei::time::timeout(
        Duration::from_secs(1),
        ConfigAccess::write_local(
            &node,
            "test.queued_auto_commit_cancelled",
            r#"mutation { create_WriteTelemetryLevelProbe(input: { value: "queued" }) { _docID } }"#,
        ),
    )
    .await;
    assert!(
        result.is_err(),
        "the write should remain queued behind the held gate"
    );
    drop(held);

    let events = std::mem::take(&mut *lock(&events));
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].get("outcome").map(String::as_str),
        Some("cancelled")
    );
    assert_eq!(events[0].get("settled").map(String::as_str), Some("true"));
    assert_eq!(
        events[0].get("affected_documents").map(String::as_str),
        Some("0")
    );
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn successful_mutation_pause_is_one_shot_and_task_scoped() {
    let node = Arc::new(EmbeddedNode::builder().build().await.unwrap());
    node.add_collection("type MutationPauseProbe { value: String }")
        .await
        .unwrap();
    let reached = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let completed = Arc::new(AtomicUsize::new(0));
    let completed_for_callback = Arc::clone(&completed);
    let mut paused = Box::pin(ConfigApplyTxn::with_successful_mutation_pause_at(
        2,
        Arc::clone(&reached),
        Arc::clone(&release),
        ConfigAccess::transact_local_write(&node, None, "test.mutation_pause", move |txn| {
            let completed = Arc::clone(&completed_for_callback);
            Box::pin(async move {
                for value in ["first", "second", "third"] {
                    txn.execute(&format!(
                        "mutation {{ create_MutationPauseProbe(input: {{ value: \"{}\" }}) {{ _docID }} }}",
                        crate::graphql::escape_graphql_string(value),
                    ))
                    .await?;
                    completed.fetch_add(1, Ordering::Relaxed);
                }
                Ok::<_, TestError>(())
            })
        }),
    ));

    nuclei::time::timeout(Duration::from_secs(30), async {
        nuclei::select! {
            () = reached.notified() => {}
            result = &mut paused => panic!("transaction finished before selected pause: {result:?}"),
        }
    })
    .await
    .expect("selected mutation did not reach the pause");
    assert_eq!(
        completed.load(Ordering::Relaxed),
        1,
        "the second successful mutation must pause before its callback resumes"
    );
    let capacity_fillers = {
        let gate = super::mutation_write_gate(&node);
        let mut fillers = Vec::new();
        for _ in 1..super::MUTATION_WRITE_GATE_CAPACITY {
            fillers.push(
                gate.acquire(super::WriteOperation::new("test.mutation_pause_filler").unwrap())
                    .await
                    .unwrap(),
            );
        }
        fillers
    };
    let queued = Arc::new(Notify::new());
    let acquired = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut contender = Box::pin(ConfigApplyTxn::with_write_gate_observation(
        Arc::clone(&queued),
        Arc::clone(&acquired),
        ConfigAccess::transact_local_write(&node, None, "test.waiting_for_mutation_gate", |txn| {
            Box::pin(async move {
                txn.execute(r#"mutation { create_MutationPauseProbe(input: { value: "contender" }) { _docID } }"#)
                    .await?;
                Ok::<_, TestError>(())
            })
        }),
    ));
    nuclei::time::timeout(Duration::from_secs(30), async {
        nuclei::select! {
            () = queued.notified() => {}
            result = &mut contender => panic!("contender acquired a held write gate: {result:?}"),
        }
    })
    .await
    .expect("contender did not poll the write-gate lock Pending");
    assert!(
        !acquired.load(Ordering::Acquire),
        "contender acquired the gate before release"
    );
    release.notify_one();
    let (result, fired) = nuclei::time::timeout(Duration::from_secs(30), paused)
        .await
        .expect("paused transaction did not resume after release");
    result.expect("paused transaction commits after release");
    assert!(fired, "selected pause never fired");
    assert_eq!(completed.load(Ordering::Relaxed), 3);
    nuclei::time::timeout(Duration::from_secs(30), contender)
        .await
        .expect("queued contender did not resume")
        .expect("queued contender committed after gate release");
    assert!(
        acquired.load(Ordering::Acquire),
        "actual write-gate lock did not report Ready after release"
    );
    drop(capacity_fillers);

    let dormant_queued = Arc::new(Notify::new());
    let dormant_acquired = Arc::new(std::sync::atomic::AtomicBool::new(false));
    ConfigApplyTxn::with_write_gate_observation(
        dormant_queued,
        Arc::clone(&dormant_acquired),
        async {},
    )
    .await;
    nuclei::time::timeout(
        Duration::from_secs(10),
        ConfigAccess::transact_local_write(&node, None, "test.after_mutation_pause", |txn| {
            Box::pin(async move {
                txn.execute(r#"mutation { create_MutationPauseProbe(input: { value: "outside" }) { _docID } }"#)
                    .await?;
                Ok::<_, TestError>(())
            })
        }),
    )
    .await
    .expect("an out-of-scope write must not wait on the old release")
    .expect("out-of-scope write commits");
    assert!(
        !dormant_acquired.load(Ordering::Acquire),
        "completed observer scope leaked into a later write"
    );

    let (failure, count) = ConfigApplyTxn::with_successful_mutation_failure_at(
        Some(1),
        ConfigAccess::transact_local_write(&node, None, "test.existing_mutation_failure", |txn| {
            Box::pin(async move {
                txn.execute(r#"mutation { create_MutationPauseProbe(input: { value: "fault" }) { _docID } }"#)
                    .await?;
                Ok::<_, TestError>(())
            })
        }),
    )
    .await;
    assert_eq!(count, 1);
    let error = failure.expect_err("existing mutation fault still fires");
    assert!(
        format!("{}", ErrorChain(error.as_ref()))
            .contains("injected failure after successful transaction mutation 1"),
        "{}",
        ErrorChain(error.as_ref())
    );
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn armed_mutation_pause_does_not_consume_an_out_of_scope_write() {
    let node = Arc::new(EmbeddedNode::builder().build().await.unwrap());
    node.add_collection("type ArmedMutationPauseProbe { value: String }")
        .await
        .unwrap();
    let armed = Arc::new(Notify::new());
    let trigger = Arc::new(Notify::new());
    let reached = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let armed_for_scope = Arc::clone(&armed);
    let trigger_for_scope = Arc::clone(&trigger);
    let mut scoped = Box::pin(ConfigApplyTxn::with_successful_mutation_pause_at(
        1,
        Arc::clone(&reached),
        Arc::clone(&release),
        async {
            armed_for_scope.notify_one();
            trigger_for_scope.notified().await;
            ConfigAccess::transact_local_write(&node, None, "test.armed_mutation_pause", |txn| {
                Box::pin(async move {
                    txn.execute(r#"mutation { create_ArmedMutationPauseProbe(input: { value: "scoped" }) { _docID } }"#)
                        .await?;
                    Ok::<_, TestError>(())
                })
            })
            .await
        },
    ));

    nuclei::time::timeout(Duration::from_secs(30), async {
        nuclei::select! {
            () = armed.notified() => {}
            result = &mut scoped => panic!("armed scope completed before its trigger: {result:?}"),
        }
    })
    .await
    .expect("pause scope was not armed");
    nuclei::time::timeout(
        Duration::from_secs(30),
        ConfigAccess::transact_local_write(&node, None, "test.outside_armed_mutation_pause", |txn| {
            Box::pin(async move {
                txn.execute(r#"mutation { create_ArmedMutationPauseProbe(input: { value: "outside" }) { _docID } }"#)
                    .await?;
                Ok::<_, TestError>(())
            })
        }),
    )
    .await
    .expect("out-of-scope write was intercepted by the armed pause")
    .expect("out-of-scope write committed");

    trigger.notify_one();
    nuclei::time::timeout(Duration::from_secs(30), async {
        nuclei::select! {
            () = reached.notified() => {}
            result = &mut scoped => panic!("scoped mutation bypassed its armed pause: {result:?}"),
        }
    })
    .await
    .expect("scoped first mutation did not reach its pause");
    release.notify_one();
    let (result, fired) = nuclei::time::timeout(Duration::from_secs(30), scoped)
        .await
        .expect("scoped transaction did not resume after release");
    result.expect("scoped transaction committed after release");
    assert!(
        fired,
        "outside write consumed the armed first-mutation pause"
    );
    node.shutdown().await.expect("node shutdown");
}

fn gate_owns(gate: &super::MutationWriteGate, operation: &str) -> bool {
    lock(&gate.owners)
        .values()
        .any(|owner| owner.operation.as_str() == operation)
}

async fn registry_abandoned(node: &EmbeddedNode, handle: &query::TransactionHandle) -> bool {
    matches!(
        node.discard_transaction(handle).await,
        Err(query::TransactionError::NotFound(_))
    )
}

fn in_flight(tracker: &super::NativeOperationTracker) -> u64 {
    count_u64(lock(&tracker.state).in_flight)
}

type NativeObservation =
    gents_lean_vocab::families::native_completion_trace_abandonment::Observation<String>;

async fn cancelled_after_begin_trace(steps: usize) -> Vec<NativeObservation> {
    assert_eq!(steps, 1, "a dropped caller is observed once");
    let node = Arc::new(EmbeddedNode::builder().build().await.unwrap());
    let node_ref = Arc::clone(&node);
    let gate = Arc::new(super::MutationWriteGate::new());
    let gate_for_assert = Arc::clone(&gate);
    let registered = Arc::new(Mutex::new(None));
    let registered_for_begin = Arc::clone(&registered);
    let registered_notify = Arc::new(Notify::new());
    let registered_notify_for_begin = Arc::clone(&registered_notify);
    let release = Arc::new(Notify::new());
    let release_for_begin = Arc::clone(&release);
    let tracker = Arc::new(Mutex::new(None));
    let tracker_for_begin = Arc::clone(&tracker);
    let begins = Arc::new(AtomicUsize::new(0));
    let begins_for_begin = Arc::clone(&begins);
    let (events, subscriber) = write_attempt_capture();
    let _subscriber_guard = tracing::dispatcher::set_default(&subscriber);

    let mut transaction = Box::pin(super::transact_owned(
        "test.cancel_after_embedded_begin",
        crate::config_client::write_telemetry::WriteBackend::Embedded,
        super::TransactionMode::ConflictRetry,
        move |operation, rollback_scheduled| {
            let node = Arc::clone(&node_ref);
            let gate = Arc::clone(&gate);
            let registered = Arc::clone(&registered_for_begin);
            let registered_notify = Arc::clone(&registered_notify_for_begin);
            let release = Arc::clone(&release_for_begin);
            let tracker = Arc::clone(&tracker_for_begin);
            begins_for_begin.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                let write_guard = gate.acquire(operation).await?;
                let native_operations = Arc::new(super::NativeOperationTracker::default());
                *lock(&tracker) = Some(Arc::clone(&native_operations));
                let (rollback_on_drop, handle) = super::begin_embedded_owned(
                    super::rollback::EmbeddedOwnerHandles {
                        node: node.clone(),
                        native_gate: Arc::clone(&gate),
                        native_operations: Arc::clone(&native_operations),
                        cancellation_rollback_scheduled: rollback_scheduled,
                    },
                    super::rollback::EmbeddedBegin {
                        read_only: false,
                        operation,
                        write_guard: Some(write_guard),
                    },
                    move |handle| async move {
                        *lock(&registered) = Some(handle);
                        registered_notify.notify_one();
                        release.notified().await;
                    },
                )
                .await?;
                Ok(ConfigApplyTxn {
                    backend: TxnBackend::Embedded {
                        node,
                        handle,
                        identity: None,
                        agent_signer: None,
                        native_operations,
                    },
                    rollback_on_drop: Some(rollback_on_drop),
                    affected_documents: std::sync::atomic::AtomicU64::new(0),
                    operation: Some(operation.as_str()),
                    contends_with_request_siblings: std::sync::atomic::AtomicBool::new(false),
                    client_signed_write_dispatched: std::sync::atomic::AtomicBool::new(false),
                    changed_relationships: std::sync::atomic::AtomicBool::new(false),
                    relationship_fence_epoch: 0,
                    relationship_grant_seq: 0,
                    relationship_grants: std::sync::Mutex::new(Vec::new()),
                    revoked_relationships: std::sync::Mutex::new(Vec::new()),
                    owner_staged_revocations: std::sync::Mutex::new(
                        crate::config_client::txn::OwnerStagedRevocations::Send,
                    ),
                    agent_proof: None,
                    client_authorization: None,
                    planned_replay_authorized: std::sync::atomic::AtomicBool::new(false),
                    publication_observer: None,
                    pack_approval: None,
                    loopback_node: None,
                    presented_delegation: None,
                    stored_creates: Default::default(),
                    owed_deliveries: std::sync::Mutex::new(Vec::new()),
                    rerun_notes: Vec::new(),
                    prior_commit_unconfirmed: false,
                })
            })
        },
        |_| Box::pin(async { Ok::<_, TestError>(()) }),
    ));

    nuclei::select! {
        () = registered_notify.notified() => {}
        result = &mut transaction => panic!("transaction finished before cancellation: {result:?}"),
    }
    let handle = lock(&registered)
        .clone()
        .expect("registered transaction handle was observed");
    let tracker = lock(&tracker)
        .clone()
        .expect("native begin built its tracker");
    drop(transaction);
    let gate_held = gate_owns(&gate_for_assert, "test.cancel_after_embedded_begin");
    let native_outstanding = in_flight(&tracker);
    let abandoned = registry_abandoned(&node, &handle).await;
    let events = std::mem::take(&mut *lock(&events));
    assert_eq!(
        events.len(),
        1,
        "a cancelled transaction reports its outcome once: {events:?}"
    );
    let caller = events
        .last()
        .and_then(|event| event.get("outcome"))
        .cloned()
        .unwrap_or_else(|| "waiting".to_owned());
    assert_eq!(
        events
            .last()
            .and_then(|event| event.get("rollback"))
            .map(String::as_str),
        Some("not_needed"),
        "a transaction abandoned synchronously schedules no rollback owner"
    );
    let observed = vec![NativeObservation {
        caller,
        native_outstanding,
        registry_abandoned: abandoned,
        gate_held,
        retry_started: begins.load(Ordering::SeqCst) > 1,
    }];
    node.shutdown().await.expect("node shutdown");
    observed
}

async fn abandoned_statement_trace(steps: usize) -> Vec<NativeObservation> {
    assert_eq!(
        steps, 3,
        "observe the storage step, callback deadline and native drain"
    );
    let dir = tempfile::tempdir().unwrap();
    let identity = crate::identity::KeyIdentity::load_or_create(dir.path().join("node.key"), None)
        .expect("signing identity");
    let node = Arc::new(
        EmbeddedNode::builder()
            .data_path(dir.path())
            .with_node_identity_did(identity.did())
            .build()
            .await
            .unwrap(),
    );
    node.add_collection("type NativeCompletionProbe { value: String }")
        .await
        .unwrap();

    let reached = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let registered = Arc::new(Mutex::new(None));
    let registered_for_callback = Arc::clone(&registered);
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_callback = Arc::clone(&attempts);
    let node_for_transaction = Arc::clone(&node);
    let reached_for_task = Arc::clone(&reached);
    let release_for_task = Arc::clone(&release);
    let transaction = nuclei::spawn(async move {
        ConfigApplyTxn::with_native_operation_pause(
            reached_for_task,
            release_for_task,
            ConfigAccess::transact_local_idempotent(
                &node_for_transaction,
                None,
                IdempotentTransactionRetry::FiveAttempts,
                "test.native_completion_abandonment",
                move |txn| {
                    let tracker = match &txn.backend {
                        TxnBackend::Embedded {
                            native_operations, ..
                        } => Arc::clone(native_operations),
                        _ => unreachable!("a local transaction"),
                    };
                    *lock(&registered_for_callback) = Some((transaction_handle(txn), tracker));
                    attempts_for_callback.fetch_add(1, Ordering::SeqCst);
                    Box::pin(async move {
                        txn.execute(
                            r#"mutation { create_NativeCompletionProbe(input: { value: "abandoned" }) { _docID } }"#,
                        )
                        .await?;
                        Ok::<_, TestError>(())
                    })
                },
            ),
        )
        .await
    });

    nuclei::time::timeout(crate::test_support::STALL_CEILING, reached.notified())
        .await
        .expect("signed native-operation owner reached its test pause");
    let (handle, tracker) = lock(&registered)
        .clone()
        .expect("native operation has a transaction");
    let gate = super::mutation_write_gate(&node);
    let snapshot = |caller: &str, abandoned| NativeObservation {
        caller: caller.to_owned(),
        native_outstanding: in_flight(&tracker),
        registry_abandoned: abandoned,
        gate_held: gate_owns(&gate, "test.native_completion_abandonment"),
        retry_started: attempts.load(Ordering::SeqCst) > 1,
    };
    nuclei::time::pause();
    nuclei::time::advance(super::EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT).await;
    nuclei::time::resume();
    let mut observed = vec![snapshot(
        if transaction.is_finished() {
            "returned"
        } else {
            "waiting"
        },
        super::native_completion_conformance::native_owner_dropped(&node, &handle).await,
    )];
    nuclei::time::pause();
    nuclei::time::advance(
        super::EMBEDDED_TRANSACTION_CALLBACK_TIMEOUT
            - super::EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT,
    )
    .await;
    let error = transaction
        .join()
        .await
        .expect("transaction caller task")
        .expect_err("abandoned statement must fail its transaction");
    nuclei::time::resume();
    let caller = if crate::config_client::is_transaction_step_unavailable(&error) {
        "timed_out"
    } else {
        panic!(
            "abandoned native work is a storage-unavailable result: {}",
            ErrorChain(error.as_ref())
        )
    };
    observed.push(snapshot(caller, registry_abandoned(&node, &handle).await));

    release.notify_one();
    nuclei::time::timeout(Duration::from_secs(30), async {
        while in_flight(&tracker) > 0 || gate_owns(&gate, "test.native_completion_abandonment") {
            nuclei::task::yield_now().await;
        }
    })
    .await
    .expect("the returned statement drains and its owner releases the gate");
    observed.push(snapshot(caller, registry_abandoned(&node, &handle).await));

    let result = ConfigAccess::local(Arc::clone(&node))
        .execute("{ NativeCompletionProbe { value } }")
        .await
        .unwrap();
    assert_eq!(
        result["data"]["NativeCompletionProbe"],
        json!([]),
        "an abandoned DefraDB transaction discards its writes"
    );
    node.shutdown().await.expect("node shutdown");
    observed
}

#[nuclei::test(builder = "crate::test_support::test_runtime_builder")]
async fn native_abandonment_traces_match_lean() {
    for case in gents_lean_vocab::families::native_completion_trace_abandonment::cases::<
        String,
        String,
        String,
    >() {
        let observed = match case.input.path.as_str() {
            "cancelled_after_begin" => cancelled_after_begin_trace(case.input.steps.len()).await,
            "abandoned_statement" => abandoned_statement_trace(case.input.steps.len()).await,
            other => panic!("unknown native completion path {other}"),
        };
        case.check(observed);
    }
}

#[nuclei::test(builder = "crate::test_support::test_runtime_builder")]
async fn swallowed_abandoned_statement_cannot_start_another_statement_or_commit() {
    let dir = tempfile::tempdir().unwrap();
    let identity = crate::identity::KeyIdentity::load_or_create(dir.path().join("node.key"), None)
        .expect("signing identity");
    let node = Arc::new(
        EmbeddedNode::builder()
            .data_path(dir.path())
            .with_node_identity_did(identity.did())
            .build()
            .await
            .unwrap(),
    );
    node.add_collection("type NativeCompletionSwallowProbe { value: String }")
        .await
        .unwrap();

    let reached = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let attempts = Arc::new(AtomicUsize::new(0));
    let reached_for_task = Arc::clone(&reached);
    let release_for_task = Arc::clone(&release);
    let attempts_for_task = Arc::clone(&attempts);
    let node_for_transaction = Arc::clone(&node);
    let transaction = nuclei::spawn(async move {
        ConfigApplyTxn::with_native_operation_pause(
            reached_for_task,
            release_for_task,
            ConfigAccess::transact_local_idempotent(
                &node_for_transaction,
                None,
                IdempotentTransactionRetry::FiveAttempts,
                "test.native_completion_swallowed_error",
                move |txn| {
                    attempts_for_task.fetch_add(1, Ordering::SeqCst);
                    Box::pin(async move {
                        let first = nuclei::time::timeout(
                            super::EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT,
                            txn.execute(r#"mutation { create_NativeCompletionSwallowProbe(input: { value: "first" }) { _docID } }"#),
                        ).await;
                        assert!(first.is_err(), "the timed-out statement must fail its caller");
                        let second = txn
                            .execute("{ NativeCompletionSwallowProbe { value } }")
                            .await;
                        assert!(
                            second
                                .as_ref()
                                .is_err_and(crate::config_client::is_transaction_step_unavailable),
                            "a poisoned transaction admitted a later statement: {second:?}"
                        );
                        Ok::<_, TestError>(())
                    })
                },
            ),
        )
        .await
    });

    nuclei::time::timeout(Duration::from_secs(5), reached.notified())
        .await
        .expect("signed native operation reached its pause");
    nuclei::time::pause();
    nuclei::time::advance(
        super::EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT + Duration::from_secs(1),
    )
    .await;
    let error = transaction
        .join()
        .await
        .expect("transaction task")
        .expect_err("callback cannot commit after swallowing an abandoned operation");
    assert!(crate::config_client::is_transaction_step_unavailable(
        &error
    ));
    assert_eq!(
        attempts.load(Ordering::SeqCst),
        1,
        "poisoned callback replayed"
    );
    nuclei::time::resume();
    release.notify_one();

    ConfigAccess::write_local(
        &node,
        "test.native_completion_after_swallow",
        r#"mutation { create_NativeCompletionSwallowProbe(input: { value: "after" }) { _docID } }"#,
    )
    .await
    .expect("deferred rollback releases the gate after native completion");
    let read = node
        .execute("{ NativeCompletionSwallowProbe { value } }")
        .await;
    assert!(!read.has_errors(), "{:?}", read.errors);
    assert_eq!(
        read.data.unwrap()["NativeCompletionSwallowProbe"],
        json!([{"value":"after"}]),
        "the swallowed abandoned transaction committed"
    );
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test(start_paused = true)]
async fn cancellation_before_begin_reports_no_scheduled_rollback() {
    let node = Arc::new(EmbeddedNode::builder().build().await.unwrap());
    let gate = super::mutation_write_gate(&node);
    let held = fill_write_gate(&gate, "test.cancel_before_begin").await;
    let (events, subscriber) = write_attempt_capture();
    let _subscriber_guard = tracing::dispatcher::set_default(&subscriber);
    let mut transaction = Box::pin(ConfigAccess::transact_local_write(
        &node,
        None,
        "test.cancel_before_begin",
        |_| Box::pin(async { Ok::<_, TestError>(()) }),
    ));

    nuclei::time::timeout(Duration::from_millis(10), &mut transaction)
        .await
        .expect_err("transaction remains blocked before begin");
    drop(transaction);
    drop(held);

    let events = std::mem::take(&mut *lock(&events));
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].get("outcome").map(String::as_str),
        Some("cancelled")
    );
    assert_eq!(
        events[0].get("rollback").map(String::as_str),
        Some("not_needed")
    );
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test(builder = "crate::test_support::test_runtime_builder")]
async fn stalled_callback_releases_the_embedded_write_gate() {
    let node = Arc::new(EmbeddedNode::builder().build().await.unwrap());
    node.add_collection("type WriteAfterStall { value: String }")
        .await
        .unwrap();
    let entered = Arc::new(Notify::new());
    let entered_for_callback = Arc::clone(&entered);
    let mut stalled = Box::pin(ConfigAccess::transact_local_write(
        &node,
        None,
        "test.stalled_callback",
        move |_| {
            let entered = Arc::clone(&entered_for_callback);
            Box::pin(async move {
                entered.notify_one();
                std::future::pending::<Result<()>>().await
            })
        },
    ));

    nuclei::select! {
        () = entered.notified() => {}
        result = &mut stalled => panic!("transaction finished before callback stalled: {result:?}"),
    }
    nuclei::time::pause();
    nuclei::time::advance(super::EMBEDDED_TRANSACTION_CALLBACK_TIMEOUT).await;
    let error = stalled.await.expect_err("stalled transaction times out");
    nuclei::time::resume();
    assert!(
        error.to_string().contains("callback timed out"),
        "{}",
        ErrorChain(error.as_ref())
    );
    assert!(
        super::retry::is_transaction_storage_failure(&error),
        "callback timeout must use the standard storage-failure retry classification"
    );

    ConfigAccess::write_local(
        &node,
        "test.write_after_stall",
        r#"mutation { create_WriteAfterStall(input: {value: "committed"}) { _docID } }"#,
    )
    .await
    .expect("a later canonical write is not blocked by the stalled transaction");
    let response = node.execute("{ WriteAfterStall { value } }").await;
    assert_eq!(
        response.data.unwrap()["WriteAfterStall"][0]["value"],
        "committed"
    );
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn nested_canonical_write_fails_fast_and_releases_the_embedded_write_gate() {
    let node = Arc::new(EmbeddedNode::builder().build().await.unwrap());
    node.add_collection("type NestedWriteProbe { value: String }")
        .await
        .unwrap();

    let error = ConfigAccess::transact_local_write(&node, None, "test.outer_transaction", |_| {
        Box::pin(async {
            ConfigAccess::write_local(
                &node,
                "test.inner_write",
                r#"mutation { create_NestedWriteProbe(input: {value: "nested"}) { _docID } }"#,
            )
            .await?;
            Ok::<_, crate::config_client::ConfigClientError>(())
        })
    })
    .await
    .expect_err("a canonical write cannot recursively acquire its transaction's gate");
    assert!(matches!(
        error,
        crate::config_client::ConfigClientError::Reentrant(_)
    ));
    let diagnostic = format!("{}", ErrorChain(&error));
    assert!(diagnostic.contains("test.inner_write"), "{diagnostic}");
    assert!(
        diagnostic.contains("test.outer_transaction"),
        "{diagnostic}"
    );
    assert!(
        diagnostic.contains("use the supplied transaction owner"),
        "{diagnostic}"
    );
    assert!(
        !super::retry::is_transaction_storage_failure(&error),
        "an application ownership violation is not a retryable storage failure"
    );

    ConfigAccess::write_local(
        &node,
        "test.write_after_nested_rejection",
        r#"mutation { create_NestedWriteProbe(input: {value: "committed"}) { _docID } }"#,
    )
    .await
    .expect("rejecting the nested write releases the outer transaction gate");
    let response = node.execute("{ NestedWriteProbe { value } }").await;
    assert_eq!(
        response.data.unwrap()["NestedWriteProbe"][0]["value"],
        "committed"
    );

    let outer_attempts = Arc::new(AtomicUsize::new(0));
    let inner_attempts = Arc::new(AtomicUsize::new(0));
    let outer_attempts_for_callback = Arc::clone(&outer_attempts);
    let inner_attempts_for_callback = Arc::clone(&inner_attempts);
    let node_for_callback = Arc::clone(&node);
    let (events, subscriber) = write_attempt_capture();
    let _subscriber_guard = tracing::dispatcher::set_default(&subscriber);

    let error =
        ConfigAccess::transact_local_write(&node, None, "test.outer_transaction", move |_| {
            outer_attempts_for_callback.fetch_add(1, Ordering::SeqCst);
            let inner_attempts = Arc::clone(&inner_attempts_for_callback);
            let node = Arc::clone(&node_for_callback);
            Box::pin(async move {
                ConfigAccess::transact_local_idempotent(
                    &node,
                    None,
                    super::IdempotentTransactionRetry::Standard,
                    "test.inner_idempotent_write",
                    move |_| {
                        inner_attempts.fetch_add(1, Ordering::SeqCst);
                        Box::pin(async { Ok::<_, crate::config_client::ConfigClientError>(()) })
                    },
                )
                .await
            })
        })
        .await
        .expect_err("a nested idempotent write remains an ownership violation");

    let diagnostic = format!("{}", ErrorChain(&error));
    assert!(
        diagnostic.contains("test.inner_idempotent_write"),
        "{diagnostic}"
    );
    assert!(
        diagnostic.contains("test.outer_transaction"),
        "{diagnostic}"
    );
    assert_eq!(outer_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(
        inner_attempts.load(Ordering::SeqCst),
        0,
        "ownership rejection must happen before an inner attempt or retry backoff"
    );
    let events = std::mem::take(&mut *lock(&events));
    let inner_events: Vec<_> = events
        .iter()
        .filter(|event| {
            event.get("operation").map(String::as_str) == Some("test.inner_idempotent_write")
        })
        .collect();
    assert_eq!(
        inner_events.len(),
        1,
        "nested ownership failure was retried"
    );
    assert_eq!(
        inner_events[0].get("outcome").map(String::as_str),
        Some("failed")
    );
    assert_eq!(
        inner_events[0].get("attempt").map(String::as_str),
        Some("1")
    );
    drop(events);
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test(start_paused = true)]
async fn write_gate_timeout_names_waiter_and_current_owner() {
    let gate = Arc::new(super::MutationWriteGate::new());
    let owners = fill_write_gate(&gate, "test.current_owner").await;
    let mut waiting = Box::pin(
        gate.acquire(
            crate::config_client::write_telemetry::WriteOperation::new("test.waiting_operation")
                .unwrap(),
        ),
    );

    nuclei::select! {
        biased;
        _ = &mut waiting => panic!("waiter completed while the owner holds the gate"),
        _ = nuclei::task::yield_now() => {}
    }
    nuclei::time::advance(super::EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT).await;
    let error = match waiting.as_mut().await {
        Ok(_) => panic!("waiting operation acquired a gate that is still owned"),
        Err(error) => error,
    };
    let diagnostic = format!("{}", ErrorChain(&error));
    assert!(
        diagnostic.contains("test.waiting_operation"),
        "{diagnostic}"
    );
    assert!(diagnostic.contains("test.current_owner"), "{diagnostic}");
    assert!(
        super::retry::is_transaction_storage_failure(&error),
        "gate wait timeouts use the standard storage-failure retry classification"
    );
    assert!(gate
        .pending_acquires
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .is_empty());
    drop(owners);
}

#[nuclei::test]
async fn failed_rollback_abandons_before_transaction_retry_backoff() {
    let node = Arc::new(EmbeddedNode::builder().build().await.unwrap());
    let node_for_begin = &node;
    let registered = Arc::new(Mutex::new(None));
    let registered_for_callback = Arc::clone(&registered);
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_for_transaction = Arc::clone(&attempts);
    let cleanup_scheduled = Arc::new(AtomicBool::new(false));
    let retry_boundary = Arc::new(Notify::new());
    let cancellation_scheduled = Arc::new(Mutex::new(None::<Arc<AtomicBool>>));
    let cancellation_scheduled_for_begin = Arc::clone(&cancellation_scheduled);

    let mut transaction = Box::pin(super::ConfigApplyTxn::with_rollback_failure_retry_boundary(
        Arc::clone(&retry_boundary),
        Arc::clone(&cleanup_scheduled),
        super::transact_owned(
            "test.rollback_before_retry_backoff",
            crate::config_client::write_telemetry::WriteBackend::Embedded,
            super::TransactionMode::Idempotent(IdempotentTransactionRetry::Standard),
            move |operation, cancellation_rollback_scheduled| {
                let node = node_for_begin;
                let attempts = Arc::clone(&attempts_for_transaction);
                let retained = Arc::clone(&cancellation_scheduled_for_begin);
                Box::pin(async move {
                    attempts.fetch_add(1, Ordering::SeqCst);
                    *lock(&retained) = Some(Arc::clone(&cancellation_rollback_scheduled));
                    ConfigApplyTxn::begin_local_owned(
                        node,
                        None,
                        operation,
                        cancellation_rollback_scheduled,
                        super::EmbeddedTransactionPurpose::Mutation,
                    )
                    .await
                })
            },
            move |txn| {
                *lock(&registered_for_callback) = Some(transaction_handle(txn));
                Box::pin(async {
                    Err::<(), _>(super::retry::transaction_storage_failure(
                        crate::config_client::ConfigClientError::InjectedReadStorageFailure,
                    ))
                })
            },
        ),
    ));

    nuclei::time::timeout(Duration::from_secs(30), async {
        nuclei::select! {
            () = retry_boundary.notified() => {}
            result = &mut transaction => panic!("transaction completed before retry backoff: {result:?}"),
        }
    })
    .await
    .expect("transaction did not reach its retry boundary");
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert!(
        !lock(&cancellation_scheduled)
            .as_ref()
            .is_some_and(|scheduled| scheduled.load(Ordering::Acquire)),
        "native abandonment does not schedule rollback"
    );
    assert!(
        !cleanup_scheduled.load(Ordering::Acquire),
        "failed attempt is abandoned synchronously, not by a detached rollback"
    );
    let handle = lock(&registered)
        .clone()
        .expect("callback observed the transaction");
    assert_native_transaction_abandoned(&node, &handle).await;
    assert_eq!(
        super::mutation_write_gate(&node)
            .permits
            .available_permits(),
        super::MUTATION_WRITE_GATE_CAPACITY
    );
    drop(transaction);
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test(start_paused = true)]
async fn stalled_cancellation_cleanup_releases_the_embedded_write_gate() {
    let gate = Arc::new(super::MutationWriteGate::new());
    let mut owners = fill_write_gate(&gate, "test.stalled_cleanup_owner").await;
    let guard = owners.remove(0);
    let cleanup = nuclei::spawn(super::cleanup_while_holding_write_gate(
        Some(guard),
        std::future::pending::<()>(),
    ));

    assert_eq!(gate.permits.available_permits(), 0);
    nuclei::time::advance(super::EMBEDDED_TRANSACTION_ROLLBACK_TIMEOUT).await;
    cleanup
        .join()
        .await
        .expect("cleanup task joins")
        .expect_err("stalled cleanup times out");
    assert_eq!(
        gate.permits.available_permits(),
        1,
        "timed-out cleanup releases exactly its owned permit while other leases remain"
    );
    drop(owners);
    assert_eq!(
        gate.permits.available_permits(),
        super::MUTATION_WRITE_GATE_CAPACITY,
        "remaining leases release their permits"
    );
}

/// Embedded workers run outside the paused clock; real setup and shutdown
/// must complete before and after the modeled cleanup-timeout interval.
#[test]
fn lean_cancelled_rollback_timeout_releases_actual_transaction_gate() {
    use gents_lean_vocab::families::storage_write_gate_contracts_handoff as family;

    crate::test_support::paused_edge(|edge| async move {
        nuclei::time::resume();
        for case in family::cases() {
            let scenario = &case.input;
            assert!(!scenario.independently_scheduled);
            assert!(scenario.cleanup_times_out);

            let node = Arc::new(
                EmbeddedNode::builder()
                    .with_edge(edge.clone())
                    .build()
                    .await
                    .unwrap(),
            );
            let mut extensions = crate::node_extension::Extensions::none();
            extensions.attach(Arc::new(edge.clone())).unwrap();
            crate::test_support::attach_node_extensions(&node, &extensions);
            let started = Arc::new(Notify::new());
            let release = Arc::new(Notify::new());
            let mut txn = ConfigApplyTxn::begin_local(&node, None).await.unwrap();
            txn.pause_drop_rollback_for_test(Arc::new(super::RollbackDropCleanupPause {
                started: started.clone(),
                release,
            }));
            nuclei::time::pause();
            drop(txn);

            let gate = super::mutation_write_gate(&node);
            started.notified().await;
            let gate_held_after_owner_handoff =
                gate.permits.available_permits() < super::MUTATION_WRITE_GATE_CAPACITY;
            if scenario.cleanup_times_out {
                nuclei::time::advance(super::EMBEDDED_TRANSACTION_ROLLBACK_TIMEOUT).await;
            }
            nuclei::time::resume();
            let released = nuclei::time::timeout(Duration::from_secs(1), async {
                while gate.permits.available_permits() < super::MUTATION_WRITE_GATE_CAPACITY {
                    nuclei::task::yield_now().await;
                }
            })
            .await
            .is_ok();
            case.check(family::HandoffOutput {
                gate_held_after_owner_handoff,
                gate_held: !released,
            });
            node.shutdown().await.expect("node shutdown");
        }
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WriteGateLifecycleEvent {
    SiblingWait,
    Elapsed,
    RollbackOwnerScheduled,
    StorageReturned,
    DeadlineObserved,
    CleanupReturned,
    CleanupDeadlineObserved,
    DropReturned,
    Release,
    ConsumerDrop,
}

fn write_gate_held_by(gate: &super::MutationWriteGate, operation: &str) -> bool {
    let owned = gate_owns(gate, operation);
    let permit_taken = gate.permits.available_permits() < super::MUTATION_WRITE_GATE_CAPACITY;
    assert_eq!(
        owned, permit_taken,
        "gate owner table and semaphore permits must agree for {operation}"
    );
    owned
}

fn boundary_pause() -> super::BoundaryPause {
    super::BoundaryPause {
        reached: Arc::new(Notify::new()),
        release: Arc::new(Notify::new()),
    }
}

async fn wait_for_finalization_boundary<T>(
    label: &str,
    reached: &Notify,
    transaction: &mut nuclei::Task<T>,
) where
    T: std::fmt::Debug,
{
    nuclei::time::timeout(Duration::from_secs(10), async {
        nuclei::select! {
            () = reached.notified() => {}
            result = transaction => panic!("transaction ended before {label}: {result:?}"),
        }
    })
    .await
    .unwrap_or_else(|_| panic!("transaction did not reach {label}"));
}

struct LifecyclePauses {
    before_commit: super::BoundaryPause,
    after_commit: super::BoundaryPause,
    before_rollback: super::BoundaryPause,
    after_rollback: super::BoundaryPause,
    before_rollback_timeout_release: super::BoundaryPause,
}

impl LifecyclePauses {
    fn new() -> Self {
        Self {
            before_commit: boundary_pause(),
            after_commit: boundary_pause(),
            before_rollback: boundary_pause(),
            after_rollback: boundary_pause(),
            before_rollback_timeout_release: boundary_pause(),
        }
    }

    fn controller(
        &self,
        on_rollback_drop: Arc<dyn Fn() + Send + Sync>,
    ) -> Arc<super::EmbeddedFinalizationLifecycle> {
        Arc::new(super::EmbeddedFinalizationLifecycle {
            before_commit: Some(self.before_commit.clone()),
            after_commit: Some(self.after_commit.clone()),
            before_rollback: Some(self.before_rollback.clone()),
            after_rollback: Some(self.after_rollback.clone()),
            before_rollback_timeout_release: Some(self.before_rollback_timeout_release.clone()),
            on_rollback_drop: Some(on_rollback_drop),
        })
    }
}

async fn replay_write_gate_lifecycle_case(
    name: &str,
    events: &[WriteGateLifecycleEvent],
) -> gents_lean_vocab::families::storage_write_gate_contracts_lifecycle::LifecycleOutput {
    const OPERATION: &str = "test.write_gate_lifecycle";
    let node = Arc::new(EmbeddedNode::builder().build().await.unwrap());
    ConfigAccess::local(Arc::clone(&node))
        .add_collection("type WriteGateLifecycleProbe { value: String }")
        .await
        .unwrap();
    let gate = super::mutation_write_gate(&node);
    let pauses = LifecyclePauses::new();
    let drop_gate_held = Arc::new(Mutex::new(None::<bool>));
    let drop_gate = Arc::clone(&gate);
    let drop_slot = Arc::clone(&drop_gate_held);
    let controller = pauses.controller(Arc::new(move || {
        *lock(&drop_slot) = Some(write_gate_held_by(&drop_gate, OPERATION));
    }));

    let tx_node = Arc::clone(&node);
    let mut transaction = nuclei::spawn(super::EMBEDDED_FINALIZATION_LIFECYCLE.scope(
        controller,
        async move {
            ConfigAccess::transact_local_write(&tx_node, None, OPERATION, |txn| {
                Box::pin(async move {
                    txn.execute(
                        r#"mutation { create_WriteGateLifecycleProbe(input: { value: "step" }) { _docID } }"#,
                    )
                    .await?;
                    Ok::<_, TestError>(())
                })
            })
            .await
        },
    ));

    wait_for_finalization_boundary(
        "before_commit",
        &pauses.before_commit.reached,
        &mut transaction,
    )
    .await;
    let initial_gate_held = write_gate_held_by(&gate, OPERATION);
    let mut active_release: Option<&Notify> = None;
    let mut expect_timeout = false;
    let mut gate_held_after_step = Vec::with_capacity(events.len());

    for &event in events {
        let held = match event {
            WriteGateLifecycleEvent::Elapsed => {
                nuclei::time::pause();
                nuclei::time::advance(Duration::from_secs(1)).await;
                nuclei::task::yield_now().await;
                nuclei::time::resume();
                assert!(
                    !transaction.is_finished(),
                    "{name}: elapsed time alone must not end the storage phase"
                );
                write_gate_held_by(&gate, OPERATION)
            }
            WriteGateLifecycleEvent::StorageReturned => {
                pauses.before_commit.release.notify_one();
                wait_for_finalization_boundary(
                    "after_commit",
                    &pauses.after_commit.reached,
                    &mut transaction,
                )
                .await;
                active_release = Some(&pauses.after_commit.release);
                write_gate_held_by(&gate, OPERATION)
            }
            WriteGateLifecycleEvent::DeadlineObserved => {
                expect_timeout = true;
                nuclei::time::pause();
                nuclei::time::advance(
                    super::EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT + Duration::from_secs(1),
                )
                .await;
                nuclei::time::resume();
                wait_for_finalization_boundary(
                    "before_rollback",
                    &pauses.before_rollback.reached,
                    &mut transaction,
                )
                .await;
                write_gate_held_by(&gate, OPERATION)
            }
            WriteGateLifecycleEvent::CleanupReturned => {
                pauses.before_rollback.release.notify_one();
                wait_for_finalization_boundary(
                    "after_rollback",
                    &pauses.after_rollback.reached,
                    &mut transaction,
                )
                .await;
                active_release = Some(&pauses.after_rollback.release);
                write_gate_held_by(&gate, OPERATION)
            }
            WriteGateLifecycleEvent::CleanupDeadlineObserved => {
                nuclei::time::pause();
                nuclei::time::advance(
                    super::EMBEDDED_TRANSACTION_ROLLBACK_TIMEOUT + Duration::from_secs(1),
                )
                .await;
                nuclei::time::resume();
                wait_for_finalization_boundary(
                    "before_rollback_timeout_release",
                    &pauses.before_rollback_timeout_release.reached,
                    &mut transaction,
                )
                .await;
                active_release = Some(&pauses.before_rollback_timeout_release.release);
                lock(&drop_gate_held)
                    .expect("cleanup deadline must drop the timed-out cleanup future")
            }
            WriteGateLifecycleEvent::DropReturned => {
                assert!(
                    lock(&drop_gate_held).is_some(),
                    "{name}: drop_returned requires cleanup drop observation first"
                );
                write_gate_held_by(&gate, OPERATION)
            }
            WriteGateLifecycleEvent::Release => {
                active_release
                    .take()
                    .expect("release follows a releasable finalization boundary")
                    .notify_one();
                let outcome = nuclei::time::timeout(Duration::from_secs(10), &mut transaction)
                    .await
                    .unwrap_or_else(|_| panic!("{name}: transaction did not finish after release"));
                if expect_timeout {
                    let error = outcome.expect_err("timed-out storage commit must fail");
                    assert!(
                        crate::config_client::is_transaction_step_unavailable(&error),
                        "{name}: expected storage timeout failure, got {}",
                        ErrorChain(error.as_ref())
                    );
                } else {
                    outcome.expect("storage-return commit succeeded");
                }
                write_gate_held_by(&gate, OPERATION)
            }
            other => panic!("{name}: unexpected lifecycle event {other:?}"),
        };
        gate_held_after_step.push(held);
    }

    node.shutdown().await.expect("node shutdown");
    gents_lean_vocab::families::storage_write_gate_contracts_lifecycle::LifecycleOutput {
        initial_gate_held,
        gate_held_after_step,
    }
}

#[nuclei::test(builder = "crate::test_support::test_runtime_builder")]
async fn lean_storage_write_gate_lifecycle_matches_transaction_owner() {
    use gents_lean_vocab::families::storage_write_gate_contracts_lifecycle as family;

    for case in family::cases::<WriteGateLifecycleEvent>() {
        let output = replay_write_gate_lifecycle_case(&case.input.name, &case.input.events).await;
        case.check(output);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WriteAdmissionStepKind {
    Request,
    Observe,
    Release,
}

fn count_u64(count: usize) -> u64 {
    u64::try_from(count).expect("count fits in u64")
}

async fn wait_for_gate_waiters(gate: &super::MutationWriteGate, expected: usize) {
    nuclei::time::timeout(Duration::from_secs(5), async {
        loop {
            if lock(&gate.pending_acquires).len() == expected {
                return;
            }
            nuclei::task::yield_now().await;
        }
    })
    .await
    .expect("native gate waiter registrations match the Lean trace");
}

async fn settle_gate(gate: &super::MutationWriteGate, outstanding: usize) -> usize {
    nuclei::time::timeout(Duration::from_secs(5), async {
        loop {
            let waiting = lock(&gate.pending_acquires).len();
            let active = lock(&gate.owners).len();
            let permits_in_use =
                super::MUTATION_WRITE_GATE_CAPACITY - gate.permits.available_permits();
            if permits_in_use == active && waiting + active == outstanding {
                return active;
            }
            nuclei::task::yield_now().await;
        }
    })
    .await
    .expect("native gate settles with every outstanding lease active or waiting")
}

#[nuclei::test]
async fn lean_write_admission_traces_match_native_independent_leases_and_capacity() {
    use gents_lean_vocab::families::storage_write_gate_admission_lease_trace as family;

    for case in family::cases::<String, WriteAdmissionStepKind>() {
        let scenario = &case.input;
        let home = tempfile::tempdir().unwrap();
        let data = home.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let node = Arc::new(
            EmbeddedNode::builder()
                .data_path(&data)
                .build()
                .await
                .unwrap(),
        );
        let access = if scenario.initial_claimed {
            Some(
                ConfigAccess::claimed_local(
                    Arc::clone(&node),
                    crate::local::home::lock_store(home.path(), &data).unwrap(),
                )
                .unwrap(),
            )
        } else {
            None
        };
        let gate = super::mutation_write_gate(&node);
        let mut held = BTreeMap::new();
        let mut pending: Vec<u64> = Vec::new();
        let mut outstanding = 0_usize;
        let mut acquiring = nuclei::task::JoinSet::new();
        let mut snapshots = Vec::new();

        for step in &scenario.actions {
            let owner = step.owner;
            match step.kind {
                WriteAdmissionStepKind::Request => {
                    pending.push(owner);
                    outstanding += 1;
                    let gate = Arc::clone(&gate);
                    acquiring.spawn(async move {
                        let operation = crate::config_client::write_telemetry::WriteOperation::new(
                            "test.write_admission.trace",
                        )?;
                        Ok::<_, TestError>((owner, gate.acquire(operation).await?))
                    });
                }
                WriteAdmissionStepKind::Observe => {
                    assert!(
                        held.contains_key(&owner),
                        "{}: observed lease is not admitted",
                        scenario.name
                    );
                    assert!(
                        matches!(step.event.as_deref(), Some("storage_returned" | "release")),
                        "{}: unexpected modeled event {:?}",
                        scenario.name,
                        step.event
                    );
                }
                WriteAdmissionStepKind::Release => {
                    drop(
                        held.remove(&owner)
                            .expect("Lean only releases an admitted lease"),
                    );
                    outstanding -= 1;
                }
            }

            let active = settle_gate(&gate, outstanding).await;
            while held.len() < active {
                let acquired = nuclei::time::timeout(Duration::from_secs(5), acquiring.join_next())
                    .await
                    .expect("native write permit admission made progress")
                    .expect("one lease acquisition remains to be joined")
                    .expect("lease task did not panic")
                    .expect("native lease acquisition succeeded");
                pending.retain(|waiting| *waiting != acquired.0);
                assert!(held.insert(acquired.0, acquired.1).is_none());
            }

            assert_eq!(
                lock(&gate.owners).len(),
                held.len(),
                "{}: native owner metadata",
                scenario.name
            );
            assert_eq!(
                gate.permits.available_permits(),
                super::MUTATION_WRITE_GATE_CAPACITY - held.len(),
                "{}: native permits",
                scenario.name
            );
            assert_eq!(
                lock(&gate.pending_acquires).len(),
                pending.len(),
                "{}: native waiters",
                scenario.name
            );
            snapshots.push(family::Snapshot {
                active_count: count_u64(held.len()),
                active_owners: held.keys().copied().collect(),
                waiting: pending.clone(),
                store_claim_held: gate.store_claim().is_some(),
            });
        }

        case.check(family::Output {
            capacity: count_u64(super::MUTATION_WRITE_GATE_CAPACITY),
            snapshots,
        });
        acquiring.abort_all();
        while acquiring.join_next().await.is_some() {}
        held.clear();
        drop(access);
        drop(gate);
        node.shutdown().await.expect("node shutdown");
    }
}

#[nuclei::test]
async fn embedded_conflict_replays_complete_callback_with_fresh_snapshot() {
    let node = Arc::new(defra_node::Node::builder().build().await.unwrap());
    node.add_collection("type OwnedWriteFact { value: String }")
        .await
        .unwrap();
    ConfigAccess::write_local(
        &node,
        "test.seed_embedded_replay",
        r#"mutation { create_OwnedWriteFact(input: {value: "initial"}) { _docID } }"#,
    )
    .await
    .unwrap();

    let attempts = Arc::new(AtomicUsize::new(0));
    let handles = Arc::new(Mutex::new(Vec::new()));
    let snapshots = Arc::new(Mutex::new(Vec::new()));
    let attempts_for_callback = Arc::clone(&attempts);
    let handles_for_callback = Arc::clone(&handles);
    let snapshots_for_callback = Arc::clone(&snapshots);
    let node_ref = &node;

    ConfigAccess::transact_local_write(&node, None, "test.embedded_replay", move |txn| {
        let attempt = attempts_for_callback.fetch_add(1, Ordering::SeqCst);
        let handles = Arc::clone(&handles_for_callback);
        let snapshots = Arc::clone(&snapshots_for_callback);
        Box::pin(async move {
            lock(&handles).push(transaction_id(txn));
            let response = txn
                .execute("{ OwnedWriteFact { value } }")
                .await?;
            let observed = response["data"]["OwnedWriteFact"][0]["value"]
                .as_str()
                .expect("stored value")
                .to_owned();
            lock(&snapshots).push(observed.clone());

            if attempt == 0 {
                let competing = node_ref
                    .execute(
                        r#"mutation { update_OwnedWriteFact(filter: {value: {_eq: "initial"}}, input: {value: "racer"}) { _docID } }"#,
                    )
                    .await;
                assert!(!competing.has_errors(), "{:?}", competing.errors);
            }

            txn.execute(&format!(
                r#"mutation {{ update_OwnedWriteFact(filter: {{value: {{_eq: "{observed}"}}}}, input: {{value: "canonical"}}) {{ _docID }} }}"#,
            ))
            .await?;
            Ok::<_, TestError>(())
        })
    })
    .await
    .unwrap();

    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    let handles = std::mem::take(&mut *lock(&handles));
    assert_eq!(handles.len(), 2);
    assert_ne!(handles[0], handles[1], "replay reused a transaction handle");
    assert_eq!(&*lock(&snapshots), &["initial", "racer"]);

    let durable = node.execute("{ OwnedWriteFact { value } }").await;
    assert!(!durable.has_errors(), "{:?}", durable.errors);
    assert_eq!(
        durable.data.unwrap()["OwnedWriteFact"][0]["value"],
        "canonical"
    );
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test(threads = 4)]
async fn thirty_two_hot_document_writers_converge_without_event_loss() {
    const WORKERS: usize = 32;

    let node = Arc::new(EmbeddedNode::builder().build().await.unwrap());
    node.add_collection(
        "type HotMutationState { key: String @index(unique: true) @immutable value: Int }",
    )
    .await
    .unwrap();
    ConfigAccess::write_local(
        &node,
        "test.seed_hot_mutation_state",
        r#"mutation { create_HotMutationState(input: {key: "shared", value: 0}) { _docID } }"#,
    )
    .await
    .unwrap();
    let seed = node
        .execute(r#"{ HotMutationState(filter: {key: {_eq: "shared"}}) { _docID } }"#)
        .await;
    assert!(!seed.has_errors(), "{:?}", seed.errors);
    let doc_id = seed.data.unwrap()["HotMutationState"][0]["_docID"]
        .as_str()
        .expect("seeded document id")
        .to_owned();
    let collection_id = node
        .get_collection("HotMutationState")
        .unwrap()
        .expect("hot mutation collection")
        .collection_id;

    let mut changes = node.subscribe_document_changes();
    let start = Arc::new(Barrier::new(WORKERS + 1));
    let mut writers = Vec::with_capacity(WORKERS);
    for value in 1..=WORKERS {
        let node = Arc::clone(&node);
        let start = Arc::clone(&start);
        writers.push(nuclei::spawn(async move {
            start.wait().await;
            let mutation = format!(
                r#"mutation {{ update_HotMutationState(filter: {{key: {{_eq: "shared"}}}}, input: {{value: {value}}}) {{ _docID }} }}"#
            );
            ConfigAccess::write_local(
                &node,
                "test.concurrent_hot_document_update",
                &mutation,
            )
            .await
        }));
    }
    start.wait().await;

    let results =
        nuclei::time::timeout(Duration::from_secs(30), futures::future::join_all(writers))
            .await
            .expect("32 canonical writers complete within the liveness bound");
    for result in results {
        result.expect("writer commits");
    }

    let batch = nuclei::time::timeout(Duration::from_secs(2), changes.recv())
        .await
        .expect("document observer is woken")
        .expect("document observer remains open");
    assert!(!batch.resync_required);
    assert_eq!(batch.updates, WORKERS as u64);
    assert_eq!(batch.changes.len(), 1);
    assert_eq!(batch.changes[0].collection_id, collection_id);
    assert_eq!(batch.changes[0].doc_id, doc_id);
    assert!(batch.changes[0].has_local_write);

    nuclei::time::timeout(
        Duration::from_secs(2),
        ConfigAccess::write_local(
            &node,
            "test.write_after_hot_document_burst",
            r#"mutation { update_HotMutationState(filter: {key: {_eq: "shared"}}, input: {value: 33}) { _docID } }"#,
        ),
    )
    .await
    .expect("a following canonical write is not blocked")
    .expect("the following canonical write commits");
    let durable = node.execute("{ HotMutationState { key value } }").await;
    assert!(!durable.has_errors(), "{:?}", durable.errors);
    assert_eq!(durable.data.unwrap()["HotMutationState"][0]["value"], 33);
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn embedded_transaction_carries_the_supplied_did_to_document_acp() {
    const POLICY: &str = r#"
name: Transaction identity test
resources:
  - name: facts
    relations:
      - name: reader
    permissions:
      - name: read
        expr: reader
      - name: update
      - name: delete
"#;

    let root = tempfile::tempdir().unwrap();
    let key = root.path().join("identity-owner.key");
    let (identity, reader, denied) = nuclei::task::spawn_blocking(move || {
        let identity = crate::identity::KeyIdentity::load_or_create(key, None).unwrap();
        let binding = crate::identity::provision_agent_identity(&identity).unwrap();
        let reader = crate::identity::resolve_agent_identity(&identity, &binding).unwrap();
        let denied_binding = crate::identity::provision_agent_identity(&identity).unwrap();
        let denied = crate::identity::resolve_agent_identity(&identity, &denied_binding).unwrap();
        (identity, reader, denied)
    })
    .join()
    .await
    .unwrap();
    let owner = identity.did();
    let reader_did = reader.did();
    let denied_did = denied.did();
    assert_ne!(owner, reader_did);
    assert_ne!(owner, denied_did);
    assert_ne!(reader_did, denied_did);
    let node = Arc::new(
        EmbeddedNode::builder()
            .with_node_identity_did(owner)
            .with_node_acp_owner(owner)
            .build()
            .await
            .unwrap(),
    );
    // Both managed Agents hold the production Agent baseline, so the DAC
    // relationship alone decides which of them can read the fact.
    let owner_access = ConfigAccess::local_as(node.clone(), identity::Did::new(owner).unwrap());
    for executor in [reader_did, denied_did] {
        crate::identity::GrantSet::AgentBaseline
            .grant(&owner_access, &identity::Did::new(executor).unwrap())
            .await
            .unwrap();
    }
    let policy_id = node
        .add_dac_policy_as(
            &defra_core::RequestContext::default().with_identity(Some(owner.to_owned())),
            POLICY,
        )
        .await
        .unwrap();
    node.add_collection(
        &gents_protocol::schemas::HomePolicyIds::node_store().render(&format!(
        "type IdentityFact @policy(id: \"{policy_id}\", resource: \"facts\") {{ value: String }}"
    )),
    )
    .await
    .unwrap();
    let owner_did = identity::Did::new(owner).unwrap();
    let doc_id = ConfigAccess::transact_local_write(
        &node,
        Some(owner_did),
        "test.identity_owner_create",
        |txn| {
            Box::pin(async move {
                let response = txn
                    .execute(
                        r#"mutation { add_IdentityFact(input: {value: "secret"}) { _docID } }"#,
                    )
                    .await?;
                Ok::<_, TestError>(
                    response["data"]["add_IdentityFact"][0]["_docID"]
                        .as_str()
                        .expect("created document id")
                        .to_owned(),
                )
            })
        },
    )
    .await
    .unwrap();
    node.add_dac_actor_relationship_by(owner, "IdentityFact", &doc_id, "reader", reader_did)
        .await
        .unwrap();
    let reader_access = ConfigAccess::local_managed_agent(
        node.clone(),
        identity::Did::new(reader_did).unwrap(),
        reader.as_ref(),
    )
    .unwrap();
    let denied_access = ConfigAccess::local_managed_agent(
        node.clone(),
        identity::Did::new(denied_did).unwrap(),
        denied.as_ref(),
    )
    .unwrap();

    fn count_rows<'txn, 'node>(
        txn: &'txn ConfigApplyTxn<'node>,
    ) -> futures::future::BoxFuture<'txn, Result<usize>> {
        Box::pin(async move {
            Ok(
                txn.execute("{ IdentityFact { value } }").await?["data"]["IdentityFact"]
                    .as_array()
                    .map_or(0, Vec::len),
            )
        })
    }
    for read_only in [false, true] {
        for (access, expected) in [(&reader_access, 1), (&denied_access, 0)] {
            let visible = if read_only {
                access
                    .transact_readonly("test.identity_readonly_query", count_rows)
                    .await
            } else {
                access
                    .transact_write("test.identity_query", count_rows)
                    .await
            }
            .unwrap();
            assert_eq!(visible, expected, "read_only={read_only}");
        }
    }
    for (access, actor, authorized) in [
        (&reader_access, reader_did, true),
        (&denied_access, denied_did, false),
    ] {
        let ids = vec![doc_id.clone()];
        let observations = access
            .transact_readonly("test.identity_owner_observation", move |txn| {
                let ids = ids.clone();
                Box::pin(async move {
                    let rows = txn.execute("{ IdentityFact { _docID } }").await?;
                    assert_eq!(txn.actor_did(), Some(actor));
                    let owners = txn.document_owners("IdentityFact", &ids).await?;
                    assert_eq!(owners.len(), 1);
                    assert_eq!(owners[0].doc_id, ids[0]);
                    assert_eq!(
                        rows["data"]["IdentityFact"].as_array().unwrap().len(),
                        usize::from(authorized)
                    );
                    Ok::<_, anyhow::Error>(owners)
                })
            })
            .await
            .unwrap();
        assert_eq!(observations[0].visible, authorized);
        assert_eq!(
            observations[0].owner.as_ref().map(identity::Did::as_str),
            authorized.then_some(owner)
        );
    }
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn embedded_reader_owner_observations_do_not_inherit_the_node_identity() {
    let home = tempfile::tempdir().unwrap();
    let key_path = home.path().join("owner.key");
    let (key, reader_agent) = nuclei::task::spawn_blocking(move || {
        let key = crate::identity::KeyIdentity::load_or_create(key_path, None).unwrap();
        let binding = crate::identity::provision_agent_identity(&key).unwrap();
        let reader = crate::identity::resolve_agent_identity(&key, &binding).unwrap();
        (key, reader)
    })
    .join()
    .await
    .unwrap();
    let owner = key.did();
    let reader_did = reader_agent.did();
    let node = Arc::new(
        EmbeddedNode::builder()
            .with_node_identity_did(owner)
            .with_node_acp_owner(owner)
            .build()
            .await
            .unwrap(),
    );
    // The independent reader is a managed Agent with the production Agent
    // baseline; only its DAC relationship on the fact varies below.
    crate::identity::GrantSet::AgentBaseline
        .grant(
            &ConfigAccess::local_as(node.clone(), identity::Did::new(owner).unwrap()),
            &identity::Did::new(reader_did).unwrap(),
        )
        .await
        .unwrap();
    let policy = node
        .add_dac_policy_as(
            &defra_core::RequestContext::default().with_identity(Some(owner.to_owned())),
            "name: Independent reader\nresources:\n  - name: facts\n    relations:\n      - name: reader\n    permissions:\n      - name: read\n        expr: reader\n      - name: update\n      - name: delete\n",
        )
        .await
        .unwrap();
    ConfigAccess::local(Arc::clone(&node))
        .add_collection(&gents_protocol::schemas::HomePolicyIds::node_store().render(&format!(
            "type IndependentReadFact @policy(id: \"{policy}\", resource: \"facts\") {{ requester_did: String }}"
        )))
        .await
        .unwrap();
    let created = ConfigAccess::transact_local_write(
        &node,
        Some(identity::Did::new(owner).unwrap()),
        "test.independent_reader.seed",
        |txn| {
            Box::pin(async move {
                txn.execute(&format!(
            "mutation {{ add_IndependentReadFact(input: {{requester_did: \"{}\"}}) {{ _docID }} }}",
            crate::graphql::escape_graphql_string(reader_did),
        ))
                .await
            })
        },
    )
    .await
    .unwrap();
    let id = created["data"]["add_IndependentReadFact"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    for (step, authorized) in [false, true, false, true].into_iter().enumerate() {
        if step > 0 {
            if authorized {
                node.add_dac_actor_relationship_by(
                    owner,
                    "IndependentReadFact",
                    &id,
                    "reader",
                    reader_did,
                )
                .await
                .unwrap();
            } else {
                node.delete_dac_actor_relationship_by(
                    owner,
                    "IndependentReadFact",
                    &id,
                    "reader",
                    reader_did,
                )
                .await
                .unwrap();
            }
        }
        let ids = vec![id.clone()];
        let owners = ConfigAccess::transact_local_readonly(
            &node,
            Some(identity::Did::new(reader_did).unwrap()),
            "test.independent_reader.observe",
            move |txn| {
                let ids = ids.clone();
                Box::pin(async move {
                    let rows = txn
                        .execute("{ IndependentReadFact { _docID requester_did } }")
                        .await?;
                    let owners = txn.document_owners("IndependentReadFact", &ids).await?;
                    assert_eq!(
                        rows["data"]["IndependentReadFact"]
                            .as_array()
                            .unwrap()
                            .len(),
                        usize::from(authorized),
                        "step {step}",
                    );
                    Ok::<_, anyhow::Error>(owners)
                })
            },
        )
        .await
        .unwrap();
        assert_eq!(owners.len(), 1);
        assert_eq!(owners[0].doc_id, id);
        assert_eq!(
            owners[0].owner.as_ref().map(identity::Did::as_str),
            authorized.then_some(owner),
            "step {step}",
        );
        ConfigAccess::transact_local_readonly(
            &node,
            Some(identity::Did::new(owner).unwrap()),
            "test.independent_reader.source_snapshot",
            |txn| {
                let id = id.clone();
                Box::pin(async move {
                    let ids = [id];
                    let source_before = txn.document_owners("IndependentReadFact", &ids).await?;
                    assert_eq!(
                        source_before[0].owner.as_ref().map(identity::Did::as_str),
                        Some(owner)
                    );
                    let observed = txn
                        .document_owners_as(
                            &identity::Did::new(reader_did).unwrap(),
                            "IndependentReadFact",
                            &ids,
                        )
                        .await?;
                    assert_eq!(
                        observed[0].owner.as_ref().map(identity::Did::as_str),
                        authorized.then_some(owner),
                        "source snapshot step {step}"
                    );
                    let reader = identity::Did::new(reader_did).unwrap();
                    let named = || defra_node::DocumentAccessMode::Named {
                        permission: "read".to_owned(),
                        node_permission: acp::nac::NodePermission::DocumentRead,
                    };
                    assert_eq!(
                        txn.observe_document_access(&reader, "IndependentReadFact", &ids, named(),)
                            .await?,
                        [if authorized {
                            defra_node::DocumentAccessDecision::Visible
                        } else {
                            defra_node::DocumentAccessDecision::Unknown
                        }],
                        "named read decision at step {step}"
                    );
                    assert_eq!(
                        txn.observe_document_access(
                            &reader,
                            "IndependentReadFact",
                            &["missing".to_owned()],
                            named(),
                        )
                        .await?,
                        [defra_node::DocumentAccessDecision::Unknown]
                    );
                    assert_eq!(txn.actor_did(), Some(owner));
                    assert_eq!(
                        txn.document_owners("IndependentReadFact", &ids).await?,
                        source_before
                    );
                    Ok::<(), anyhow::Error>(())
                })
            },
        )
        .await
        .unwrap();
    }
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn readonly_transaction_preserves_snapshot_and_rejects_native_mutation() {
    let node = Arc::new(EmbeddedNode::builder().build().await.unwrap());
    ConfigAccess::local(Arc::clone(&node))
        .add_collection("type ReadSnapshotProbe { value: String }")
        .await
        .unwrap();
    ConfigAccess::write_local(
        &node,
        "test.readonly_seed",
        r#"mutation { create_ReadSnapshotProbe(input: {value: "before"}) { _docID } }"#,
    )
    .await
    .unwrap();
    let entered = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let reading_node = Arc::clone(&node);
    let reading_entered = Arc::clone(&entered);
    let reading_resume = Arc::clone(&resume);
    let reader = nuclei::spawn(async move {
        ConfigAccess::transact_local_readonly(
            &reading_node,
            None,
            "test.readonly_snapshot",
            |txn| {
                let entered = Arc::clone(&reading_entered);
                let resume = Arc::clone(&reading_resume);
                Box::pin(async move {
                    let first = txn.execute("{ ReadSnapshotProbe { value } }").await?;
                    entered.notify_one();
                    resume.notified().await;
                    let second = txn.execute("{ ReadSnapshotProbe { value } }").await?;
                    Ok::<_, crate::config_client::ConfigClientError>((first, second))
                })
            },
        )
        .await
    });
    nuclei::time::timeout(Duration::from_secs(10), entered.notified())
        .await
        .unwrap();
    ConfigAccess::write_local(
        &node,
        "test.readonly_concurrent_update",
        r#"mutation { update_ReadSnapshotProbe(input: {value: "after"}) { _docID } }"#,
    )
    .await
    .unwrap();
    resume.notify_one();
    let (first, second) = nuclei::time::timeout(Duration::from_secs(10), reader)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first["data"]["ReadSnapshotProbe"][0]["value"], "before");
    assert_eq!(second["data"]["ReadSnapshotProbe"][0]["value"], "before");
    let error = ConfigAccess::transact_local_readonly(
        &node,
        None,
        "test.readonly_mutation_rejected",
        |txn| {
            Box::pin(async move {
                txn.execute(r#"mutation { update_ReadSnapshotProbe(input: {value: "forbidden"}) { _docID } }"#)
                    .await
            })
        },
    )
    .await
    .unwrap_err();
    assert!(
        format!("{}", ErrorChain(&error))
            .contains("No sets or deletes are allowed in a read-only transaction"),
        "mutation must reach DefraDB's native read-only transaction guard: {}",
        ErrorChain(&error)
    );
    let after =
        ConfigAccess::transact_local_readonly(&node, None, "test.readonly_new_snapshot", |txn| {
            Box::pin(async move { txn.execute("{ ReadSnapshotProbe { value } }").await })
        })
        .await
        .unwrap();
    assert_eq!(after["data"]["ReadSnapshotProbe"][0]["value"], "after");
    node.shutdown().await.expect("node shutdown");
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Entry {
    Write,
    SignedRebuild,
    Idempotent,
    Observing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Failure {
    CommitConflictText,
    CommitConflictUnreceipted,
    CommitConflictAborted,
    CommitServerError,
    CallbackConflict,
    CallbackStorageFault,
    CallbackRejection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Committed,
    ConflictObserved,
    Failed,
}

#[derive(Clone)]
struct FakeTxnState {
    next_id: Arc<AtomicUsize>,
    active_ids: Arc<Mutex<RapidHashSet<String>>>,
    staged_ids: Arc<Mutex<Vec<String>>>,
    committed_ids: Arc<Mutex<Vec<String>>>,
    discarded_ids: Arc<Mutex<Vec<String>>>,
    stage_observed: Arc<Notify>,
    discard_observed: Arc<Notify>,
    faults: Arc<Vec<Failure>>,
}

impl FakeTxnState {
    fn new(faults: Vec<Failure>) -> Self {
        Self {
            next_id: Arc::new(AtomicUsize::new(0)),
            active_ids: Arc::new(Mutex::new(RapidHashSet::new())),
            staged_ids: Arc::new(Mutex::new(Vec::new())),
            committed_ids: Arc::new(Mutex::new(Vec::new())),
            discarded_ids: Arc::new(Mutex::new(Vec::new())),
            stage_observed: Arc::new(Notify::new()),
            discard_observed: Arc::new(Notify::new()),
            faults: Arc::new(faults),
        }
    }
}

async fn begin_transaction(State(state): State<FakeTxnState>) -> Json<Value> {
    let id = state.next_id.fetch_add(1, Ordering::SeqCst);
    lock(&state.active_ids).insert(id.to_string());
    Json(json!({"id": id}))
}

async fn stage_transaction(
    State(state): State<FakeTxnState>,
    headers: HeaderMap,
    Json(_request): Json<Value>,
) -> Json<Value> {
    let id = headers
        .get("x-defradb-tx")
        .and_then(|value| value.to_str().ok())
        .expect("transaction header")
        .to_owned();
    lock(&state.staged_ids).push(id);
    state.stage_observed.notify_one();
    Json(json!({"data": {"update_OwnedWriteFact": [{"_docID": "doc"}]}}))
}

async fn commit_transaction(
    State(state): State<FakeTxnState>,
    Path(id): Path<String>,
) -> (StatusCode, &'static str) {
    if !lock(&state.active_ids).remove(&id) {
        return (StatusCode::NOT_FOUND, "transaction not found");
    }
    lock(&state.committed_ids).push(id.clone());
    match id.parse().ok().and_then(|id: usize| state.faults.get(id)) {
        Some(Failure::CommitConflictText) => (
            StatusCode::CONFLICT,
            "transaction conflict; please retry the transaction",
        ),
        Some(Failure::CommitConflictAborted) => (
            StatusCode::CONFLICT,
            r#"{"error":"transaction conflict. Please retry","outcome":"aborted"}"#,
        ),
        Some(Failure::CommitConflictUnreceipted) => (
            StatusCode::CONFLICT,
            r#"{"error":"transaction conflict. Please retry"}"#,
        ),
        Some(Failure::CommitServerError) => {
            (StatusCode::INTERNAL_SERVER_ERROR, "storage unavailable")
        }
        _ => (StatusCode::OK, ""),
    }
}

async fn discard_transaction(
    State(state): State<FakeTxnState>,
    Path(id): Path<String>,
) -> StatusCode {
    let active = lock(&state.active_ids).remove(&id);
    lock(&state.discarded_ids).push(id);
    if active {
        state.discard_observed.notify_one();
        StatusCode::OK
    } else {
        StatusCode::NOT_FOUND
    }
}

async fn fake_transaction_server(faults: Vec<Failure>) -> (String, FakeTxnState, nuclei::Task<()>) {
    let state = FakeTxnState::new(faults);
    let app = Router::new()
        .route("/api/v0/tx", post(begin_transaction))
        .route("/api/v0/graphql", post(stage_transaction))
        .route(
            "/api/v0/tx/{id}",
            post(commit_transaction).delete(discard_transaction),
        )
        .with_state(state.clone());
    let (address, server) = crate::test_support::spawn_test_router(app).await;
    (format!("http://{address}/api/v0/graphql"), state, server)
}

async fn held_fake_access(endpoint: String) -> ConfigAccess {
    let identity =
        nuclei::task::spawn_blocking(|| crate::test_support::test_identity("signed-conflict"))
            .join()
            .await
            .unwrap();
    let endpoint = super::GraphqlEndpoint::as_principal(endpoint, identity.did())
        .with_client_signing_capability(identity.client_signing_capability().unwrap())
        .unwrap();
    ConfigAccess::Graphql(endpoint)
}

fn transaction_ordinals(ids: &Mutex<Vec<String>>) -> Vec<u64> {
    lock(ids).iter().map(|id| id.parse().unwrap()).collect()
}

fn scripted<'a, F>(callback: F) -> F
where
    F: for<'txn> Fn(&'txn ConfigApplyTxn<'a>) -> futures::future::BoxFuture<'txn, Result>,
{
    callback
}

type ReplayObserved = gents_lean_vocab::families::transaction_replay_http::Observed<Outcome>;

async fn replay_http_scenario(
    scenario: &gents_lean_vocab::families::transaction_replay_http::Scenario<Entry, Failure>,
) -> ReplayObserved {
    let (endpoint, state, server) = fake_transaction_server(scenario.faults.clone()).await;
    let access = if scenario.held_signer {
        held_fake_access(endpoint).await
    } else {
        ConfigAccess::graphql(endpoint)
    };
    let callbacks = Arc::new(AtomicUsize::new(0));
    let ran = Arc::clone(&callbacks);
    let faults = scenario.faults.clone();
    let signs = scenario.signs;
    let callback = scripted(move |txn| {
        ran.fetch_add(1, Ordering::SeqCst);
        if signs {
            txn.client_signed_write_dispatched
                .store(true, Ordering::Release);
        }
        let fault = transaction_id(txn)
            .parse()
            .ok()
            .and_then(|id: usize| faults.get(id).copied());
        let result: Result = match fault {
            Some(Failure::CallbackConflict) => Err(super::retry::transaction_conflict(
                crate::config_client::write_telemetry::ConflictSource::StructuredCode,
            )
            .into()),
            Some(Failure::CallbackStorageFault) => Err(super::retry::transaction_storage_failure(
                crate::config_client::ConfigClientError::InjectedReadStorageFailure,
            )
            .into()),
            Some(Failure::CallbackRejection) => Err("stale domain state".into()),
            _ => Ok(()),
        };
        Box::pin(async move { result })
    });
    let failed = |error: &TestError, unconfirmed| {
        let conflict = crate::config_client::is_classified_transaction_conflict(error);
        (Outcome::Failed, unconfirmed, Some(conflict))
    };
    let (outcome, unconfirmed, conflict) = match scenario.entry {
        Entry::Write => match access
            .transact_write_with_finality("test.replay.write", callback)
            .await
        {
            Ok(()) => (Outcome::Committed, None, None),
            Err(error) => failed(&error.error, Some(error.unconfirmed)),
        },
        Entry::SignedRebuild => match access
            .transact_signed_conflict_rebuild_with_finality("test.replay.signed", callback)
            .await
        {
            Ok(()) => (Outcome::Committed, None, None),
            Err(error) => failed(&error.error, Some(error.unconfirmed)),
        },
        Entry::Idempotent => match access
            .transact_idempotent(
                IdempotentTransactionRetry::Standard,
                "test.replay.idempotent",
                callback,
            )
            .await
        {
            Ok(()) => (Outcome::Committed, None, None),
            Err(error) => failed(&error, None),
        },
        Entry::Observing => match access
            .transact_observing_conflict("test.replay.observing", callback)
            .await
        {
            Ok(TransactionOutcome::Committed(())) => (Outcome::Committed, None, None),
            Ok(TransactionOutcome::ConflictObserved) => (Outcome::ConflictObserved, None, None),
            Err(error) => failed(&error, None),
        },
    };
    assert!(lock(&state.active_ids).is_empty());
    server.abort();
    ReplayObserved {
        outcome,
        begun: state.next_id.load(Ordering::SeqCst) as u64,
        callbacks: callbacks.load(Ordering::SeqCst) as u64,
        discarded: transaction_ordinals(&state.discarded_ids),
        commits: transaction_ordinals(&state.committed_ids),
        unconfirmed,
        conflict,
    }
}

#[nuclei::test]
async fn http_transaction_replay_matches_the_lean_model() {
    let cases = nuclei::task::spawn_blocking(
        gents_lean_vocab::families::transaction_replay_http::cases::<Entry, Failure, Outcome>,
    )
    .join()
    .await
    .unwrap();
    let observed =
        futures::future::join_all(cases.iter().map(|case| replay_http_scenario(&case.input))).await;
    for (case, observed) in cases.iter().zip(observed) {
        case.check(observed);
    }
}

#[nuclei::test]
async fn cancelling_callback_schedules_http_transaction_discard() {
    const OBSERVATION_TIMEOUT: Duration = Duration::from_secs(10);

    let (endpoint, state, server) = fake_transaction_server(Vec::new()).await;
    let stage_observed = Arc::clone(&state.stage_observed);
    let access = ConfigAccess::graphql(endpoint);
    let mut transaction = Box::pin(access.transact_write("test.http_cancel", |txn| {
        Box::pin(async move {
            txn.execute(
                r#"mutation { update_OwnedWriteFact(input: {value: "pending"}) { _docID } }"#,
            )
            .await?;
            std::future::pending::<Result<()>>().await
        })
    }));

    nuclei::time::timeout(OBSERVATION_TIMEOUT, async {
        nuclei::select! {
            _ = stage_observed.notified() => {}
            result = &mut transaction => panic!("transaction finished before cancellation: {result:?}"),
        }
    })
        .await
        .expect("callback should stage its mutation");
    drop(transaction);
    nuclei::time::timeout(OBSERVATION_TIMEOUT, state.discard_observed.notified())
        .await
        .expect("cancellation should discard the open transaction");

    assert_eq!(&*lock(&state.staged_ids), &["0"]);
    assert!(lock(&state.committed_ids).is_empty());
    assert_eq!(&*lock(&state.discarded_ids), &["0"]);
    assert!(lock(&state.active_ids).is_empty());
    server.abort();
}

fn transaction_handle(txn: &ConfigApplyTxn<'_>) -> query::TransactionHandle {
    let TxnBackend::Embedded { handle, .. } = &txn.backend else {
        panic!("embedded transaction required")
    };
    handle.clone()
}

async fn assert_native_transaction_abandoned(
    node: &EmbeddedNode,
    handle: &query::TransactionHandle,
) {
    let error = node
        .discard_transaction(handle)
        .await
        .expect_err("native owner already removed the registered transaction");
    assert!(
        matches!(error, query::TransactionError::NotFound(_)),
        "{error:?}"
    );
}

/// Property: a cancelled embedded callback commits none of its writes, releases
/// the per-node mutation gate, and still emits its one write-attempt event as
/// cancelled before the owner returns.
#[nuclei::test]
async fn aborting_embedded_callback_discards_writes_and_releases_the_gate() {
    let node = Arc::new(EmbeddedNode::builder().build().await.unwrap());
    ConfigAccess::local(Arc::clone(&node))
        .add_collection("type AbortedTransactionProbe { value: String }")
        .await
        .unwrap();
    let (events, subscriber) = write_attempt_capture();
    let _subscriber_guard = tracing::dispatcher::set_default(&subscriber);
    let registered = Arc::new(Mutex::new(None));
    let registered_for_callback = Arc::clone(&registered);
    let reached = Arc::new(Notify::new());
    let reached_for_callback = Arc::clone(&reached);
    let task_node = Arc::clone(&node);
    let task = nuclei::spawn(tracing::instrument::WithSubscriber::with_subscriber(
        async move {
            ConfigAccess::transact_local_write(&task_node, None, "test.abort_embedded_callback", |txn| {
            let registered = Arc::clone(&registered_for_callback);
            let reached = Arc::clone(&reached_for_callback);
            Box::pin(async move {
                txn.execute(r#"mutation { create_AbortedTransactionProbe(input: {value: "uncommitted"}) {_docID} }"#).await?;
                *lock(&registered) = Some(transaction_handle(txn));
                reached.notify_one();
                std::future::pending::<Result<()>>().await
            })
        })
        .await
        },
        subscriber.clone(),
    ));
    nuclei::time::timeout(Duration::from_secs(5), reached.notified())
        .await
        .expect("callback staged its write");
    let handle = lock(&registered).clone().unwrap();
    let gate = super::mutation_write_gate(&node);
    task.abort();
    assert!(task.join().await.unwrap_err().is_cancelled());
    {
        let events = lock(&events);
        let event = events
            .iter()
            .find(|event| event.get("outcome").map(String::as_str) == Some("cancelled"))
            .expect("cancelled callback emits transaction telemetry");
        assert_eq!(
            event.get("rollback").map(String::as_str),
            Some("not_needed")
        );
    }
    assert_eq!(
        gate.permits.available_permits(),
        super::MUTATION_WRITE_GATE_CAPACITY
    );
    assert_native_transaction_abandoned(&node, &handle).await;
    let response = ConfigAccess::local(Arc::clone(&node))
        .execute("{ AbortedTransactionProbe { value } }")
        .await
        .unwrap();
    assert_eq!(response["data"]["AbortedTransactionProbe"], json!([]));
    ConfigAccess::write_local(
        &node,
        "test.write_after_aborted_callback",
        r#"mutation { create_AbortedTransactionProbe(input: {value: "committed"}) {_docID} }"#,
    )
    .await
    .unwrap();
    node.shutdown().await.expect("node shutdown");
}

#[test]
fn dropping_embedded_transaction_after_runtime_shutdown_abandons_synchronously() {
    let runtime = nuclei::Builder::new().build().unwrap();
    let node = runtime.block_on(async {
        let node = Arc::new(EmbeddedNode::builder().build().await.unwrap());
        node.add_collection("type RuntimeShutdownProbe { value: String }")
            .await
            .unwrap();
        node
    });
    let txn = runtime.block_on(async {
        let txn = ConfigApplyTxn::begin_local(&node, None).await.unwrap();
        txn.execute(
            r#"mutation { create_RuntimeShutdownProbe(input: {value: "uncommitted"}) {_docID} }"#,
        )
        .await
        .unwrap();
        txn
    });
    let handle = transaction_handle(&txn);
    let gate = super::mutation_write_gate(&node);
    drop(runtime);
    drop(txn);
    assert_eq!(
        gate.permits.available_permits(),
        super::MUTATION_WRITE_GATE_CAPACITY
    );

    nuclei::Builder::new().build().unwrap().block_on(async {
        assert_native_transaction_abandoned(&node, &handle).await;
        let response = crate::graphql::graphql_with_transaction_retry(
            &node,
            "{ RuntimeShutdownProbe { value } }",
            "test.read_after_runtime_shutdown",
        )
        .await
        .unwrap();
        assert_eq!(response.data.unwrap()["RuntimeShutdownProbe"], json!([]));
        ConfigAccess::write_local(
            &node,
            "test.write_after_runtime_shutdown",
            r#"mutation { create_RuntimeShutdownProbe(input: {value: "committed"}) {_docID} }"#,
        )
        .await
        .unwrap();
        node.shutdown().await.expect("node shutdown");
    });
}

#[nuclei::test]
async fn cancellation_at_embedded_finalization_boundaries_preserves_commit_outcome() {
    use super::EmbeddedFinalizationBoundary::{AfterCommit, BeforeCommit, BeforeRollback};

    let node = Arc::new(EmbeddedNode::builder().build().await.unwrap());
    ConfigAccess::local(Arc::clone(&node))
        .add_collection("type FinalizationCancellationProbe { tag: String value: String }")
        .await
        .unwrap();
    let gate = super::mutation_write_gate(&node);
    for (tag, boundary) in [
        ("before-commit", BeforeCommit),
        ("before-rollback", BeforeRollback),
        ("after-commit", AfterCommit),
    ] {
        let txn = ConfigApplyTxn::begin_local(&node, None).await.unwrap();
        txn.execute(&format!(
            r#"mutation {{ create_FinalizationCancellationProbe(input: {{tag: "{tag}", value: "original"}}) {{_docID}} }}"#
        ))
        .await
        .unwrap();
        let handle = transaction_handle(&txn);
        let reached = Arc::new(Notify::new());
        let mut finalization = Box::pin(super::EMBEDDED_FINALIZATION_PAUSE.scope(
            (boundary, Arc::clone(&reached)),
            async move {
                if boundary == BeforeRollback {
                    txn.discard().await
                } else {
                    txn.commit().await
                }
            },
        ));
        nuclei::time::timeout(Duration::from_secs(5), async {
            nuclei::select! {
                () = reached.notified() => {}
                result = &mut finalization => panic!("finalizer skipped its boundary: {result:?}"),
            }
        })
        .await
        .expect("finalizer reached the selected boundary");
        assert!(
            gate.permits.available_permits() < super::MUTATION_WRITE_GATE_CAPACITY,
            "finalization must retain its write gate"
        );
        drop(finalization);
        assert!(
            gate.permits.available_permits() == super::MUTATION_WRITE_GATE_CAPACITY,
            "cancellation must release the write gate"
        );
        assert_native_transaction_abandoned(&node, &handle).await;
        let response = ConfigAccess::local(Arc::clone(&node))
            .execute(&format!(
                r#"{{ FinalizationCancellationProbe(filter: {{tag: {{_eq: "{tag}"}}}}) {{ value }} }}"#
            ))
            .await
            .unwrap();
        let expected = if boundary == AfterCommit {
            json!([{"value": "original"}])
        } else {
            json!([])
        };
        assert_eq!(response["data"]["FinalizationCancellationProbe"], expected);
        ConfigAccess::write_local(
            &node,
            "test.write_after_cancelled_finalizer",
            &format!(
                r#"mutation {{ create_FinalizationCancellationProbe(input: {{tag: "{tag}", value: "next"}}) {{_docID}} }}"#
            ),
        )
        .await
        .unwrap();
    }
    node.shutdown().await.expect("node shutdown");
}

/// Premise evidence for the ledger rows `boundary.plugin-data.transaction`
/// and `boundary.storage.observation-daemon-visible`: of two concurrent
/// transactions inserting the same unique key, the unique index lets one
/// commit, which reads back, and refuses the other, which leaves nothing. Each
/// first reads the key as absent; the plain read is not validated at commit, so
/// the refusal is the index's.
#[nuclei::test]
async fn defradb_unique_index_refuses_a_concurrent_duplicate_insert() {
    let node = Arc::new(EmbeddedNode::builder().build().await.unwrap());
    ConfigAccess::local(Arc::clone(&node))
        .add_collection("type UniqueKeyProbe { key: String @index(unique: true) writer: String }")
        .await
        .unwrap();
    let read = r#"{ UniqueKeyProbe(filter: {key: {_eq: "shared"}}) { _docID } }"#;
    let insert = |writer: &str| {
        format!(
            r#"mutation {{ create_UniqueKeyProbe(input: {{key: "shared", writer: "{writer}"}}) {{ _docID }} }}"#
        )
    };
    let first = ConfigApplyTxn::begin_local(&node, None).await.unwrap();
    let second = ConfigApplyTxn::begin_local(&node, None).await.unwrap();
    for txn in [&first, &second] {
        let absent = txn.execute(read).await.unwrap();
        assert_eq!(absent["data"]["UniqueKeyProbe"], json!([]));
    }
    first.execute(&insert("first")).await.unwrap();
    let second_inserted = second.execute(&insert("second")).await;
    let first_committed = first.commit().await;
    let second_committed = match second_inserted {
        Ok(_) => second.commit().await.is_ok(),
        Err(_) => {
            second.discard().await.unwrap();
            false
        }
    };
    assert!(
        first_committed.is_ok() != second_committed,
        "exactly one insert commits: first {first_committed:?}, second {second_committed}"
    );
    let stored = ConfigAccess::local(Arc::clone(&node))
        .execute(r#"{ UniqueKeyProbe { key writer } }"#)
        .await
        .unwrap();
    let winner = if second_committed { "second" } else { "first" };
    assert_eq!(
        stored["data"]["UniqueKeyProbe"],
        json!([{"key": "shared", "writer": winner}])
    );
    node.shutdown().await.expect("node shutdown");
}
