use std::collections::BTreeSet;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use axum::{extract::State, http::StatusCode, routing::get, Router};
use futures::FutureExt;
use nuclei::sync::CancellationToken;
use nuclei::sync::{mpsc, oneshot};
use serde_json::{json, Value};

use super::{CallbackWorkers, PLUGIN_CALLBACK_CONCURRENCY};
use crate::triggers::callback::documents::{load_callback, load_invocation, CallbackInvocationDoc};
use crate::triggers::callback::LIFECYCLE_SUCCEEDED;
use gents_documents::apply_desired_state_plan;
use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
use gents_pack::plugin::store;
use gents_pack::plugin::test_fixtures::{asking_plugin_wat, installed_plugin};
use gents_store::config_client::ConfigAccess;
use gents_store::subscription_source::UpdateSubscriptionSource;
use gents_store::test_support::{
    fixture_agent_access, fixture_agent_did, FIXTURE_AGENT_NONCE, STALL_CEILING,
};
use gents_toolcalls::plugin::executor::PluginExecutor;

const CALLBACK: &str = "saturation";

#[derive(Clone)]
struct Gate {
    entered: mpsc::UnboundedSender<oneshot::Sender<()>>,
    hits: Arc<AtomicUsize>,
    release_all: CancellationToken,
}

async fn hold(State(gate): State<Gate>) -> StatusCode {
    gate.hits.fetch_add(1, Ordering::SeqCst);
    let (release, waiting) = oneshot::channel();
    if gate.entered.send(release).is_ok() {
        nuclei::select! {
            _ = waiting => {},
            _ = gate.release_all.cancelled() => {},
        }
    }
    StatusCode::NO_CONTENT
}

async fn rows(access: &ConfigAccess, query: &str, collection: &str) -> Vec<Value> {
    let response = access.execute(query).await.unwrap();
    serde_json::from_value(response["data"][collection].clone()).unwrap()
}

async fn invocations(access: &ConfigAccess) -> Vec<Value> {
    rows(
        access,
        "{ CallbackInvocation(order: {invocation_id: ASC}) {
            invocation_id input lifecycle_state attempts action_journal error
        } }",
        "CallbackInvocation",
    )
    .await
}

async fn wait_for_invocations(
    access: &ConfigAccess,
    updates: &mut events::Subscription,
    ready: impl Fn(&[Value]) -> bool,
) -> Vec<Value> {
    loop {
        let current = invocations(access).await;
        if ready(&current) {
            return current;
        }
        nuclei::time::timeout(STALL_CEILING, updates.recv())
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "callback invocations stalled before the expected durable state: {current:?}"
                )
            })
            .expect("database update stream stays open");
    }
}

async fn arrival_head(access: &ConfigAccess) -> Value {
    let response = access
        .execute("{ _documentArrivals(collection: \"SaturationInput\", after: \"0\", limit: 1) { head } }")
        .await
        .unwrap();
    response["data"]["_documentArrivals"]["head"].clone()
}

/// Waits until source delivery has checkpointed exactly through `through`.
/// A callback arrival is a checkpoint receipt only once a worker has claimed
/// it (`visibleCallbackClaim` in the Lean model), so the cursor stops before
/// an invocation that capacity left unclaimed.
async fn wait_for_arrival_checkpoint(
    access: &ConfigAccess,
    updates: &mut events::Subscription,
    through: &Value,
) {
    loop {
        let response = access
            .execute("{ EventSourceCursor { after } }")
            .await
            .unwrap();
        let cursors = response["data"]["EventSourceCursor"].as_array().unwrap();
        assert_eq!(cursors.len(), 1);
        if cursors[0]["after"] == *through {
            return;
        }
        nuclei::time::timeout(STALL_CEILING, updates.recv())
            .await
            .expect("source delivery must checkpoint the claimed prefix after the capacity refusal")
            .expect("database update stream stays open");
    }
}

fn checkpoint(
    row: &Value,
    results: &[Value],
) -> gents_lean_vocab::families::contracts_callback_saturation_trace::SaturationCheckpoint {
    assert!(row["error"].is_null(), "{row}");
    let journal: Vec<Value> =
        serde_json::from_str(row["action_journal"].as_str().unwrap()).unwrap();
    gents_lean_vocab::families::contracts_callback_saturation_trace::SaturationCheckpoint {
        state: row["lifecycle_state"].as_str().unwrap().to_owned(),
        attempts: row["attempts"].as_u64().unwrap(),
        journal: journal
            .iter()
            .map(|entry| gents_lean_vocab::families::contracts_callback_saturation_trace::CallbackJournalEntryWire {
                index: entry["index"].as_u64().unwrap(),
                state: entry["state"].as_str().unwrap().to_owned(),
            })
            .collect(),
        result_emitted: results
            .iter()
            .any(|result| result["invocation_id"] == row["invocation_id"]),
    }
}

fn assert_same(
    observed: &gents_lean_vocab::families::contracts_callback_saturation_trace::SaturationCheckpoint,
    reference: &gents_lean_vocab::families::contracts_callback_saturation_trace::SaturationCheckpoint,
) {
    assert_eq!(
        serde_json::to_value(observed).unwrap(),
        serde_json::to_value(reference).unwrap()
    );
}

async fn create_inputs(access: &ConfigAccess, items: impl Iterator<Item = usize>) {
    let input = Value::Array(
        items
            .map(|item| json!({"item": item, "correlation": format!("item-{item}")}))
            .collect(),
    );
    let literal = gents_protocol::graphql::graphql_input_literal(&input).unwrap();
    access
        .write(
            "test.callback_saturation_input",
            &format!("mutation {{ create_SaturationInput(input: {literal}) {{ _docID }} }}"),
        )
        .await
        .unwrap();
}

async fn snapshot(node: &Arc<defra_node::Node>, row: &Value, owner: &str) -> CallbackInvocationDoc {
    load_invocation(
        node,
        row["invocation_id"].as_str().unwrap(),
        owner,
        &fixture_agent_did(FIXTURE_AGENT_NONCE),
    )
    .await
    .unwrap()
    .unwrap()
}

async fn result_rows(access: &ConfigAccess) -> Vec<Value> {
    rows(
        access,
        "{ CallbackResult(order: {invocation_id: ASC}) { invocation_id caused_by_correlation } }",
        "CallbackResult",
    )
    .await
}

async fn output_rows(access: &ConfigAccess) -> Vec<Value> {
    rows(
        access,
        "{ SaturationOutput(order: {item: ASC}) { item correlation http_results } }",
        "SaturationOutput",
    )
    .await
}

/// HTTP gates must outlive this bounded scenario: the fixture declares a
/// thirty-second plugin budget, whose HTTP allowance also exceeds twenty
/// seconds after reserving the final round. Production budgets are unchanged.
#[nuclei::test(
    builder = "gents_store::test_support::test_runtime_builder",
    threads = 4
)]
async fn live_engine_recovers_saturated_plugin_without_new_arrivals() {
    for case in gents_lean_vocab::families::contracts_callback_saturation_trace::cases::<String>() {
        let (listener, address) = gents_store::http_server::bind_loopback().await.unwrap();
        let (entered, mut arrivals) = mpsc::unbounded_channel();
        let release_all = CancellationToken::new();
        let hits = Arc::new(AtomicUsize::new(0));
        let app = Router::new().route("/hold", get(hold)).with_state(Gate {
            entered,
            hits: hits.clone(),
            release_all: release_all.clone(),
        });
        let server_stop = CancellationToken::new();
        let server_shutdown = server_stop.clone();
        let server_edge = gents_store::test_support::test_edge();
        let mut server = nuclei::spawn(async move {
            gents_store::http_server::serve_router_with_shutdown_on(
                listener,
                app,
                server_edge,
                server_shutdown.cancelled_owned(),
            )
            .await
            .unwrap();
        });
        let _server_guard = server_stop.clone().drop_guard();
        let _release_guard = release_all.clone().drop_guard();

        let canned = json!({"http_calls": {
            "requests": [{"id": "release", "url": format!("http://{address}/hold")}],
            "state": {"step": 1}
        }});
        let (home, mut plugin) = installed_plugin(
            &asking_plugin_wat("http_calls", "http_results", &canned, false),
            None,
        );
        let _identity = gents_store::test_support::pin_fixed_signing_identity(home.path());
        plugin.declaration.manifold = Some(json!({
            "fs": "None", "net": {"OutboundHttp": [format!("http://{address}")]},
            "env": "None", "crypto": false, "child_process": false
        }));
        plugin.declaration.limits = Some(gents_pack::pack::PluginLimits {
            // The held calls wait on the test, which a loaded host can slow past any
            // fixed budget; the declared one is the host ceiling.
            wall_clock_secs: Some(gents_protocol::plugin::MAX_DECLARED_WALL_CLOCK_SECS),
            ..Default::default()
        });
        plugin.granted =
            store::grant_on_install(home.path(), &plugin.namespace, &plugin.declaration, true)
                .unwrap();
        store::write_record(home.path(), &plugin).unwrap();
        let plugins = Arc::new(PluginExecutor::new(Some(home.path().to_owned())));
        let db = crate::triggers::callback::test_node_builder("callback-saturation").await;
        let node = db.node.clone();
        let owner = db.node_identity.did();
        crate::triggers::callback::seed_test_agent(&node, owner).await;
        ConfigAccess::local(node.clone())
            .add_collection(
                "type SaturationInput { item: Int correlation: String }
                 type SaturationOutput { item: Int correlation: String http_calls: Boolean
                     state: JSON http_results: JSON }",
            )
            .await
            .unwrap();
        let access = fixture_agent_access(&node, FIXTURE_AGENT_NONCE);
        let documents = [
            (
                gents_store::collection::Collection::Callback,
                json!({"callback_id": CALLBACK, "handler": {
                    "kind": "plugin", "plugin": "team/plugin", "digest": plugin.digest,
                    "correlation_field": "correlation", "outputs": [{
                        "name": "result", "collection": "SaturationOutput",
                        "schema": "SaturationOutput/v1", "correlation_field": "correlation",
                        "cardinality": "one", "required": true
                    }]
                }}),
            ),
            (
                gents_store::collection::Collection::EventSource,
                json!({"event_source_id": "saturation", "source_collection": "SaturationInput",
                    "event_kind": "created", "correlation_field": "correlation"}),
            ),
            (
                gents_store::collection::Collection::CallbackBinding,
                json!({"binding_id": "saturation", "agent_did":fixture_agent_did(FIXTURE_AGENT_NONCE),"event_source_id": "saturation",
                    "callback_id": CALLBACK, "input_fields": ["item", "correlation"]}),
            ),
        ]
        .into_iter()
        .map(|(collection, mut value)| {
            value["node_did"] = json!(owner);
            DesiredStateApplyDocument {
                collection,
                add: value.clone(),
                update: value,
            }
        })
        .collect();
        let plan = DesiredStateApplyPlan::new(documents).unwrap();
        let config_access =
            ConfigAccess::local_as(node.clone(), identity::Did::new(owner).unwrap());
        config_access
            .transact_write("test.callback_saturation_config", |txn| {
                let plan = &plan;
                Box::pin(async move {
                    apply_desired_state_plan(
                        txn,
                        plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                    .map(|_| ())
                })
            })
            .await
            .unwrap();
        create_inputs(&access, 0..PLUGIN_CALLBACK_CONCURRENCY).await;

        let cancel = CancellationToken::new();
        let _cancel_guard = cancel.clone().drop_guard();
        let mut engine = nuclei::spawn(crate::triggers::callback::run_callback_engine(
            node.clone(),
            owner.into(),
            None,
            plugins.clone(),
            crate::triggers::callback::test_snapshot(),
            cancel.clone(),
        ));

        let scenario = async {
            let mut releases = Vec::new();
            for _ in 0..PLUGIN_CALLBACK_CONCURRENCY {
                releases.push(
                    nuclei::time::timeout(STALL_CEILING, arrivals.recv())
                        .await
                        .expect("all plugin workers must enter their HTTP gates")
                        .unwrap(),
                );
            }
            let initial = invocations(&access).await;
            assert_eq!(initial.len(), PLUGIN_CALLBACK_CONCURRENCY);
            let initial_results = result_rows(&access).await;
            assert!(initial_results.is_empty());
            let held = checkpoint(&initial[0], &initial_results);
            for row in &initial {
                assert_same(&checkpoint(row, &initial_results), &held);
            }
            let stale_running = snapshot(&node, &initial[0], owner).await;

            let mut updates = node.subscribe_updates();
            let claimed_head = arrival_head(&access).await;
            create_inputs(
                &access,
                PLUGIN_CALLBACK_CONCURRENCY..PLUGIN_CALLBACK_CONCURRENCY + 1,
            )
            .await;
            let saturated = wait_for_invocations(&access, &mut updates, |rows| {
                rows.len() == PLUGIN_CALLBACK_CONCURRENCY + 1
            })
            .await;
            let pending = saturated
                .iter()
                .find(|row| row["input"]["item"] == PLUGIN_CALLBACK_CONCURRENCY)
                .unwrap();
            let unclaimed = checkpoint(pending, &result_rows(&access).await);
            let stale_pending = snapshot(&node, pending, owner).await;
            wait_for_arrival_checkpoint(&access, &mut updates, &claimed_head).await;
            assert_ne!(
                arrival_head(&access).await,
                claimed_head,
                "the unclaimed arrival stays beyond the checkpoint"
            );
            assert_eq!(
                snapshot(&node, pending, owner).await.lifecycle_state,
                unclaimed.state
            );
            assert_eq!(hits.load(Ordering::SeqCst), PLUGIN_CALLBACK_CONCURRENCY);
            assert!(arrivals.try_recv().is_err());

            releases.pop().unwrap().send(()).unwrap();
            releases.push(nuclei::time::timeout(STALL_CEILING, arrivals.recv()).await
                .expect("periodic recovery must start the pending invocation without another source arrival")
                .unwrap());
            let resumed = invocations(&access).await;
            let recovered = resumed
                .iter()
                .find(|row| row["invocation_id"] == pending["invocation_id"])
                .unwrap();
            let resumed_results = result_rows(&access).await;
            assert_same(&checkpoint(recovered, &resumed_results), &held);
            let mut early_success = Vec::new();
            for row in &resumed {
                if row["lifecycle_state"] == LIFECYCLE_SUCCEEDED {
                    early_success.push(checkpoint(row, &resumed_results));
                } else {
                    assert_same(&checkpoint(row, &resumed_results), &held);
                }
            }
            assert_eq!(
                early_success.len(),
                1,
                "the sweep must leave all held attempts running"
            );
            assert_eq!(resumed_results.len(), 1);
            assert_eq!(hits.load(Ordering::SeqCst), PLUGIN_CALLBACK_CONCURRENCY + 1);
            updates = node.subscribe_updates();
            for release in releases {
                release.send(()).unwrap();
            }
            let completed = wait_for_invocations(&access, &mut updates, |rows| {
                rows.len() == PLUGIN_CALLBACK_CONCURRENCY + 1
                    && rows
                        .iter()
                        .all(|row| row["lifecycle_state"] == LIFECYCLE_SUCCEEDED)
            })
            .await;
            let results = result_rows(&access).await;
            let finished = checkpoint(&completed[0], &results);
            for row in &completed {
                assert_same(&checkpoint(row, &results), &finished);
            }
            for early in &early_success {
                assert_same(early, &finished);
            }
            case.check(vec![unclaimed, held, finished.clone()]);
            assert_eq!(results.len(), completed.len());
            assert_eq!(
                results
                    .iter()
                    .map(|row| row["invocation_id"].as_str().unwrap())
                    .collect::<BTreeSet<_>>(),
                completed
                    .iter()
                    .map(|row| row["invocation_id"].as_str().unwrap())
                    .collect::<BTreeSet<_>>()
            );
            let outputs = output_rows(&access).await;
            assert_eq!(outputs.len(), completed.len());
            for (item, output) in outputs.iter().enumerate() {
                assert_eq!(output["item"], item);
                assert_eq!(output["correlation"], format!("item-{item}"));
                assert_eq!(output["http_results"]["release"]["status"], 204, "{output}");
                assert_eq!(output["http_results"]["release"]["body"], "", "{output}");
            }
            let sources = rows(&access, "{ SaturationInput { _docID } }", "SaturationInput").await;
            assert_eq!(sources.len(), completed.len());

            let callback = load_callback(&node, CALLBACK, owner)
                .await
                .unwrap()
                .unwrap();
            let stale_workers = CallbackWorkers::new(1, CancellationToken::new());
            for stale in [stale_pending, stale_running] {
                stale_workers.dispatch(
                    node.clone(),
                    access.clone(),
                    &stale,
                    &callback,
                    None,
                    plugins.clone(),
                );
                stale_workers.drain().await;
            }
            assert_eq!(
                invocations(&access).await,
                completed,
                "stale dispatch must reload terminal state"
            );
            assert_eq!(result_rows(&access).await, results);
            assert_eq!(output_rows(&access).await, outputs);
            assert_eq!(hits.load(Ordering::SeqCst), completed.len());
            assert!(arrivals.try_recv().is_err());
        };
        let outcome = AssertUnwindSafe(async {
            scenario.await;
        })
        .catch_unwind()
        .await;

        cancel.cancel();
        release_all.cancel();
        let drained = nuclei::time::timeout(STALL_CEILING, &mut engine).await;
        if drained.is_err() {
            engine.abort();
        }
        server_stop.cancel();
        let stopped = nuclei::time::timeout(STALL_CEILING, &mut server).await;
        if stopped.is_err() {
            server.abort();
        }
        node.shutdown().await.expect("node shutdown");
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
        drained
            .expect("callback workers drain on cancellation")
            .unwrap();
        stopped.expect("HTTP gates release on cleanup");
    }
}
