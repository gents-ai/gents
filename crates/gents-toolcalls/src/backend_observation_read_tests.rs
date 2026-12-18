use std::{sync::Arc, time::Duration};

use nuclei::sync::Notify;

use gents_inference::backends::registry::lookup_backend_observation;
use gents_session::defra_tools::defra_query::{CollectionScope, DefraQueryTool, QueryParams};
use gents_store::config_client::ConfigAccess;

#[nuclei::test]
async fn runtime_observation_reads_do_not_wait_for_the_mutation_gate() {
    const OBSERVATION_TIMEOUT: Duration = Duration::from_secs(10);
    let db = gents_store::test_support::TestStore::start(
        "backend-observation-reads",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node = db.node.clone();
    let owner = db.node_identity.did().to_owned();
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let writer_node = Arc::clone(&node);
    let writer_entered = Arc::clone(&entered);
    let writer_release = Arc::clone(&release);
    let writer = nuclei::spawn(async move {
        ConfigAccess::transact_local_write(
            &writer_node,
            None,
            "test.backend_observation.held_writer",
            |_| {
                let entered = Arc::clone(&writer_entered);
                let release = Arc::clone(&writer_release);
                Box::pin(async move {
                    entered.notify_one();
                    release.notified().await;
                    Ok::<_, anyhow::Error>(())
                })
            },
        )
        .await
    });
    nuclei::time::timeout(OBSERVATION_TIMEOUT, entered.notified())
        .await
        .expect("writer acquires the canonical mutation gate");

    let missing_doc = document::DocID::new_v0_from_seed("missing-observation").to_string();
    let actor = ::identity::Did::new(owner.clone()).unwrap();
    let query =
        DefraQueryTool::new(Arc::clone(&node), CollectionScope::all()).with_actor(actor.clone());
    let query_args = QueryParams {
        argv: vec!["fields".into()],
        collection: Some("AgentRequest".into()),
        options: Default::default(),
    };
    let access = ConfigAccess::local(Arc::clone(&node));
    let missing_docs = [missing_doc];
    let envelope = gents_loop::tool::ToolCallEnvelope::default();
    let observations = nuclei::time::timeout(OBSERVATION_TIMEOUT, async {
        nuclei::join!(
            lookup_backend_observation(&node, &owner, "missing"),
            gents_session::session::max_sequence(&node, "missing", &owner, None),
            gents_session::session::load_session_current_hop(&node, &actor, &owner, "missing"),
            gents_observe::job_view::final_output::load_caused_request_terminals(
                &access,
                &missing_docs
            ),
            gents_documents::load_inference_profile(&node, &owner, "missing"),
            query.call_query(query_args, &envelope),
        )
    })
    .await;
    release.notify_one();
    writer.await.unwrap();
    let (backend, sequence, hop, terminal, profile, query_result) =
        observations.expect("observation reads must not queue behind a mutation");
    assert!(backend.unwrap().is_none());
    assert_eq!(sequence.unwrap(), 0);
    assert_eq!(hop.unwrap(), 0);
    assert!(terminal.unwrap().is_empty());
    assert!(profile.unwrap().is_none());
    let schema: serde_json::Value = serde_json::from_str(&query_result.unwrap()).unwrap();
    assert!(schema.is_object());
    node.shutdown().await.expect("node shutdown");
}
