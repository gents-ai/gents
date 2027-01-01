use gents_store::config_client::owed::{GrantWait, OwedAccessTicket, OWN_GRANT_DEADLINE};
use gents_store::config_client::runtime_endpoints::RuntimeEndpoints;
use gents_store::config_client::ConfigClientError;
use gents_store::graphql::{created_doc_id, escape_graphql_string};
use gents_store::local::document_acp::{recorded_deployment, VeraConnection};
use gents_store::local::home::home_owner_key_file;
use gents_store::test_support::STALL_CEILING;
use std::sync::Arc;

use gents_documents::EvalDefinition;
use gents_eval::runner::embedded::HostDrivenExecutor;
use gents_eval::runner::spec::{fixtures, stage_specs};
use gents_eval::runner::{Placement, TrialExecutor, TrialSpec};
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamPlan, StreamResponse,
};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_store::config_client::ConfigAccess;
use gents_store::identity::{KeyIdentity, NodeIdentity};
use gents_store::test_support::{test_edge, UNREACHED_DEADLINE};
use nuclei::sync::{watch, CancellationToken};
use serde_json::{json, Value};

use super::cli_eval_cluster::{
    frozen_inference_binding, gents_binary, rows_between, write_minimal_subject_pack, MODEL,
};

const NOTES: &str = "SharedNote";
const NOTES_POLICY: &str = "\
name: sharedNotes
resources:
  - name: notes
    permissions:
      - name: read
        expr: writer + reader
      - name: update
        expr: writer
      - name: delete
        expr: writer
    relations:
      - name: writer
        types:
          - actor
      - name: reader
        types:
          - actor
";
const READ_NOTES: &str = "query { SharedNote { _docID title } }";
const CREATE_NOTE: &str =
    "mutation($title: String) { create_SharedNote(input: {title: $title}) { _docID } }";
const UPDATE_NOTE: &str = "mutation($note: [ID!], $title: String) { \
     update_SharedNote(docID: $note, input: {title: $title}) { _docID } }";

async fn notes(access: &ConfigAccess) -> Value {
    access.execute(READ_NOTES).await.unwrap()["data"][NOTES].clone()
}

/// Returns once the node's provider holds every access change the
/// committed transaction of `ticket` owes it
/// (`Identity.OwedRegistration.dependentStep`). The node answers each
/// wait when an owed record changes or its own deadline passes; a wait
/// that is still pending is asked again until [`STALL_CEILING`].
async fn settled(ticket: OwedAccessTicket, what: &str) {
    assert!(
        matches!(ticket, OwedAccessTicket::Http { .. }),
        "{what}: the node reports no provider the change is owed to"
    );
    let asked = nuclei::time::Instant::now();
    loop {
        match ticket.wait(OWN_GRANT_DEADLINE).await.unwrap() {
            GrantWait::Settled => return,
            GrantWait::Parked => panic!("{what}: the node will not send the access change"),
            GrantWait::Pending => assert!(
                asked.elapsed() < STALL_CEILING,
                "{what}: still pending after {STALL_CEILING:?}"
            ),
        }
    }
}

/// Creates a note as `access`'s actor and returns it once the ledger
/// holds its owner.
async fn create_note(access: &ConfigAccess, title: &str) -> String {
    let variables = json!({ "title": title });
    let (created, ticket) = access
        .transact_write("eval.test.shared_vera.note_create", |txn| {
            let variables = &variables;
            Box::pin(async move {
                Ok::<_, ConfigClientError>((
                    txn.execute_with_variables(CREATE_NOTE, variables).await?,
                    txn.owed_access_ticket()?,
                ))
            })
        })
        .await
        .unwrap();
    settled(ticket, "creating a note").await;
    created_doc_id(&created, NOTES).unwrap()
}

/// Grants `relation` on `note` to `target` as `access`'s actor and
/// returns once the ledger holds the grant.
async fn grant(access: &ConfigAccess, note: &str, relation: &str, target: &identity::Did) {
    let ticket = access
        .transact_write("eval.test.shared_vera.grant", |txn| {
            Box::pin(async move {
                txn.add_actor_relationship(NOTES, note, relation, target)
                    .await?;
                txn.owed_access_ticket()
            })
        })
        .await
        .unwrap();
    settled(ticket, relation).await;
}

async fn update_note(
    access: &ConfigAccess,
    note: &str,
    title: &str,
) -> Result<Value, gents_store::config_client::ConfigClientError> {
    access
        .write_with_variables(
            "eval.test.shared_vera.note_update",
            UPDATE_NOTE,
            &json!({ "note": [note], "title": title }),
        )
        .await
}

/// The child nodes of a two-node case are clients of one Vera home the
/// harness hosts for the trial, under one owner, and each node decides a
/// second User's `reader` and `writer` grants on a policy registered
/// through it. The finished trial is inspected, exported and recollected
/// after the home stopped with it.
///
/// A node binds a policy another node registered only once its light
/// client verified a head past it, which a child process reports to no
/// client: `the_homes_of_one_owner_share_the_embedded_vera_home_another_node_hosts`
/// asserts that on nodes whose height events it observes.
#[nuclei::test]
async fn a_two_node_child_cluster_decides_access_on_one_vera_home_the_harness_hosts() {
    let marker = "shared-vera-held-stage";
    let backend = ScriptedBackend::start_with_plans(
        MODEL,
        vec![StreamPlan::new(marker, vec![StreamResponse::text("held")])],
    )
    .unwrap();
    let held = backend.hold(marker);

    let definition: EvalDefinition = serde_json::from_value(json!({
        "definition_id": "two-node-vera",
        "node_did": "did:key:zTwoNodeVeraDefinitionOwner",
        "comparability_version": 1,
        "subject": { "kind": "agent", "inference_slots": ["primary"] },
        "cases": [{
            "case_id": "shared-ledger",
            "split": "train",
            "nodes": 2,
            "stages": [{
                "stage_id": "held",
                "node": 0,
                "prompt": marker,
                "deadline_secs": UNREACHED_DEADLINE.as_secs(),
                "capture": [{
                    "kind": "documents",
                    "name": "messages",
                    "collection": "AgentMessage",
                    "filter": { "session_id": { "_eq": "$session" } },
                    "fields": ["sequence"]
                }],
                "checks": [rows_between("messages", 1, 100)]
            }]
        }]
    }))
    .unwrap();
    definition.validate().unwrap();
    let case = &definition.cases[0];

    let dir = tempfile::tempdir().unwrap();
    let runs = dir.path().join("runs");
    std::fs::create_dir_all(&runs).unwrap();
    let pack_dir = dir.path().join("pack");
    let pack_digest = write_minimal_subject_pack(&pack_dir);
    let evaluator =
        Arc::new(KeyIdentity::load_or_create(dir.path().join("evaluator.key"), None).unwrap());
    let capability = evaluator.client_signing_capability().unwrap();
    let spec = TrialSpec {
        trial_id: "two-node-vera-trial".to_owned(),
        evaluator_did: evaluator.did().to_owned(),
        pack_digest,
        agent_slot: "subject".to_owned(),
        inference: frozen_inference_binding(backend.endpoint()),
        inference_slots: Default::default(),
        core_packs: Vec::new(),
        enabled_core_packs: Vec::new(),
        host_bash: false,
        fixtures: fixtures(&pack_dir, None, None).unwrap(),
        stages: stage_specs(case, &[]),
        node_count: case.node_count(),
        trial_dir: runs.join("two-node-vera-trial"),
        pack_dir,
        oauth_broker_file: None,
        script_key: None,
        progress: Default::default(),
        review: Default::default(),
        partial_evidence: Default::default(),
    };
    let (nodes_tx, mut nodes_rx) = watch::channel(None::<Vec<(String, String)>>);
    let executor = HostDrivenExecutor::child_process(
        gents_binary(),
        Placement::dedicated_single(),
        runs.clone(),
        test_edge(),
    )
    .unwrap()
    .with_core_pack_archives(&[])
    .with_evaluator_identity(evaluator.clone(), capability.clone())
    .with_on_cluster_ready(Arc::new(move |_trial_id, cluster| {
        let _ = nodes_tx.send(Some(
            cluster
                .nodes()
                .iter()
                .map(|node| (node.did().to_owned(), node.graphql_url()))
                .collect(),
        ));
    }));

    let locator = executor.provision(&spec).await;
    assert_eq!(locator.peer_node_dids.len(), 1, "{locator:#?}");

    let homes = [
        spec.trial_dir.join("home"),
        spec.trial_dir.join("peers").join("node-1"),
    ];
    let connections: Vec<VeraConnection> = homes
        .iter()
        .map(|home| {
            recorded_deployment(&home.join("data"))
                .unwrap()
                .expect("a Vera home")
                .connection
        })
        .collect();
    assert!(
        matches!(connections[0], VeraConnection::Client { .. }),
        "{:?}",
        connections[0]
    );
    assert_eq!(connections[0], connections[1]);
    let owners: Vec<String> = homes
        .iter()
        .map(|home| {
            KeyIdentity::load_existing(home_owner_key_file(home), None)
                .unwrap()
                .did()
                .to_owned()
        })
        .collect();
    assert_eq!(owners[0], owners[1]);

    let other = KeyIdentity::generate().unwrap();
    let other_did = identity::Did::new(other.did()).unwrap();
    let other_capability = other.client_signing_capability().unwrap();

    let (evidence, ()) = nuclei::join!(executor.execute(&spec, CancellationToken::new()), async {
        held.entered().await;
        let nodes = nodes_rx
            .wait_for(Option::is_some)
            .await
            .expect("the cluster's nodes are published")
            .clone()
            .unwrap();
        assert_eq!(
            nodes.iter().map(|(did, _)| did).collect::<Vec<_>>(),
            [&locator.trial_node_did, &locator.peer_node_dids[0]]
        );
        let user = RuntimeEndpoints::new(capability.clone());
        let second = RuntimeEndpoints::new(other_capability.clone());
        let mut as_user = Vec::new();
        let mut as_other = Vec::new();
        for (did, url) in &nodes {
            let endpoint = user.endpoint(did, url).unwrap();
            assert!(
                endpoint.requires_client_delegation().await.unwrap(),
                "{did} reports no Vera delegation audience"
            );
            as_user.push(ConfigAccess::Graphql(endpoint));
            as_other.push(ConfigAccess::Graphql(second.endpoint(did, url).unwrap()));
        }

        for (index, (access, other_access)) in as_user.iter().zip(&as_other).enumerate() {
            let policy = access.add_document_policy(NOTES_POLICY).await.unwrap();
            access
                .add_collection(&format!(
                    "type {NOTES} @branchable \
                         @policy(id: \"{}\", resource: \"notes\") {{ title: String }}",
                    escape_graphql_string(&policy)
                ))
                .await
                .unwrap();
            gents_store::identity::GrantSet::ParticipantUser
                .grant(access, &other_did)
                .await
                .unwrap();
            let title = format!("from node {index}");
            let note = create_note(access, &title).await;
            let held_note = json!([{ "_docID": note, "title": title }]);
            assert_eq!(notes(access).await, held_note);
            assert_eq!(notes(other_access).await, json!([]), "node {index}");

            grant(access, &note, "reader", &other_did).await;
            assert_eq!(notes(other_access).await, held_note, "node {index}");
            let refused = update_note(other_access, &note, "refused")
                .await
                .expect_err("a reader updated the note");
            assert!(refused.is_missing_or_denied_write(), "{refused:?}");
            assert_eq!(notes(access).await, held_note);

            grant(access, &note, "writer", &other_did).await;
            update_note(other_access, &note, "from the writer")
                .await
                .unwrap();
            assert_eq!(
                notes(access).await,
                json!([{ "_docID": note, "title": "from the writer" }])
            );
        }
        held.release();
    });

    let [stage] = &evidence.stages[..] else {
        panic!("the held stage runs: {evidence:#?}");
    };
    assert_eq!(
        (stage.failure_kind, stage.terminal_state),
        (None, Some(RequestLifecycleState::Completed)),
        "{stage:#?}"
    );

    let request_id = stage.request_id.clone().expect("the held stage's request");
    let requests = gents_eval::runner::embedded::inspect_retained_requests(
        &test_edge(),
        &runs,
        &locator,
        evaluator.as_ref(),
    )
    .await
    .expect("the finished trial's requests are inspected once its Vera home stopped");
    assert!(
        requests
            .iter()
            .any(|retained| retained.request.request_id == request_id),
        "{requests:#?}"
    );
    let transcript = gents_eval::runner::embedded::export_retained_transcript(
        &test_edge(),
        &runs,
        &locator,
        evaluator.as_ref(),
        vec![request_id.clone()],
        gents_eval::runner::embedded::TranscriptOptions {
            calls: gents_eval::runner::embedded::TranscriptCalls::Final,
            redaction: gents_observe::observe::adapter_projection::ProjectionRedactionMode::Full,
        },
    )
    .await
    .expect("the finished trial's transcript is exported once its Vera home stopped");
    assert_eq!(transcript.stages.len(), 1, "{transcript:#?}");
    let recollected = executor
        .recollect(&locator, &[])
        .await
        .expect("the finished trial is recollected once its Vera home stopped");
    assert_eq!(
        recollected.stages[0].request_id.as_deref(),
        Some(request_id.as_str())
    );
}
