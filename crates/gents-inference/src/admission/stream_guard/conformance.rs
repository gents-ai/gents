use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::{sync::Arc, time::Duration};

use futures::{future::BoxFuture, StreamExt};
use gents_loop::provider::completion::StreamEnd;
use gents_loop::provider::streaming::{ModelStream, RawStreamingChoice};
use nuclei::sync::{oneshot, Mutex};

use super::StreamGuardLifecycle;
use crate::llm::admitted::hold_stream_guard;
use crate::test_support::doubles::{Finalizer, GuardDrop, NativeFinalizer};
use gents_lean_vocab::families::storage_write_gate_contracts_stream_finalization as family;
use gents_store::config_client::ConfigAccess;

async fn gate_still_held(gate: &Mutex<()>) -> bool {
    let sibling = nuclei::time::timeout(Duration::from_millis(250), gate.lock()).await;
    sibling.is_err()
}

async fn observe_finalization(case: &family::FinalizationInput) -> family::FinalizationOutput {
    let gate = Arc::new(Mutex::new(()));
    let (entered_tx, mut entered_rx) = oneshot::channel();
    let (return_tx, return_rx) = oneshot::channel();
    let drops = Arc::new(AtomicUsize::new(0));
    let finished = Arc::new(AtomicBool::new(false));
    let finalizer = Finalizer {
        gate: gate.clone(),
        entered: entered_tx,
        storage_return: return_rx,
        finished: finished.clone(),
        guard: GuardDrop(drops.clone()),
    };
    let mut owner: BoxFuture<'static, ()> = if case.independently_scheduled {
        Box::pin(async move {
            let inner: ModelStream = futures::stream::iter(vec![Ok(
                RawStreamingChoice::FinalResponse(StreamEnd::default()),
            )])
            .boxed();
            let mut guarded = hold_stream_guard(inner, finalizer, false);
            assert!(guarded.next().await.is_some());
        })
    } else {
        Box::pin(async move { finalizer.finish_stream().await.unwrap() })
    };
    nuclei::time::timeout(Duration::from_secs(5), async {
        nuclei::select! {
            result = &mut entered_rx => result.expect("finalizer entered"),
            () = &mut owner => panic!("{}: finalizer completed before storage return", case.name),
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{}: finalizer never started", case.name));
    let pending_return = if case.storage_returns {
        return_tx.send(()).unwrap();
        None
    } else {
        Some(return_tx)
    };
    let (gate_held, guard_drops, finalizer_finished) = if case.consumer_drops {
        drop(owner);
        let gate_held = gate_still_held(&gate).await;
        (
            gate_held,
            drops.load(Ordering::SeqCst),
            finished.load(Ordering::SeqCst),
        )
    } else {
        let gate_held = gate_still_held(&gate).await;
        let observed = (
            gate_held,
            drops.load(Ordering::SeqCst),
            finished.load(Ordering::SeqCst),
        );
        drop(owner);
        observed
    };
    drop(pending_return);
    family::FinalizationOutput {
        gate_held,
        guard_drops: guard_drops as u64,
        finalizer_finished,
    }
}

async fn native_gate_held_after_independent_completion() -> bool {
    let node = Arc::new(defra_node::Node::builder().build().await.unwrap());
    node.add_collection("type StreamGateFact { value: String }")
        .await
        .unwrap();
    let entered = Arc::new(nuclei::sync::Notify::new());
    let storage_return = Arc::new(nuclei::sync::Notify::new());
    let inner: ModelStream = futures::stream::iter(vec![Ok(RawStreamingChoice::FinalResponse(
        StreamEnd::default(),
    ))])
    .boxed();
    let mut guarded = hold_stream_guard(
        inner,
        NativeFinalizer {
            node: node.clone(),
            entered: entered.clone(),
            storage_return: storage_return.clone(),
        },
        false,
    );
    nuclei::time::timeout(Duration::from_secs(10), async {
        nuclei::select! {
            () = entered.notified() => {},
            result = guarded.next() => panic!("terminal published before native finalizer was released: {result:?}"),
        }
    })
    .await
    .expect("native finalizer never entered");
    storage_return.notify_one();
    let sibling = nuclei::time::timeout(
        Duration::from_secs(10),
        ConfigAccess::write_local_response(
            &node,
            "test.stream_finalization.native_sibling",
            "mutation { create_StreamGateFact(input: {value: \"sibling\"}) { _docID } }",
        ),
    )
    .await;
    let Ok(sibling) = sibling else {
        return true;
    };
    sibling.expect("sibling canonical write");
    assert!(matches!(
        guarded.next().await,
        Some(Ok(RawStreamingChoice::FinalResponse(_)))
    ));
    let response = node.execute("{ StreamGateFact { value } }").await;
    gents_store::graphql::ensure_no_errors(&response, "read stream gate facts").unwrap();
    let data = response.data.unwrap();
    let mut values: Vec<_> = data["StreamGateFact"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["value"].as_str().unwrap())
        .collect();
    values.sort_unstable();
    assert_eq!(values, ["finalizer", "sibling"]);
    drop(guarded);
    node.shutdown().await.expect("node shutdown");
    false
}

#[nuclei::test]
async fn lean_storage_gate_scenarios_drive_stream_finalization() {
    for case in family::cases() {
        let output = observe_finalization(&case.input).await;
        if case.input.independently_scheduled && case.input.storage_returns {
            let native_gate_held = native_gate_held_after_independent_completion().await;
            assert_eq!(
                native_gate_held, output.gate_held,
                "{}: native node gate disagrees with the stream finalizer",
                case.input.name
            );
        }
        case.check(output);
    }
}
