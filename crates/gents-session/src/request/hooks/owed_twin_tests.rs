use std::sync::Arc;

use gents_protocol::owed_delivery::{OwedDeliveryRow, OWED_DELIVERY_FIELDS};
use gents_store::config_client::ConfigAccess;
use gents_store::identity::{GrantSet, KeyIdentity, NodeIdentity};
use serde_json::json;

use super::registry::Registry;
use crate::request::lifecycle::RequestTerminalOutcome;
use crate::test_support::doubles::TerminalRecorder;
use crate::test_support::{AgentHome, ClaimedRequest, Stage};

/// Files a terminal AgentRequest named `subject` under `session_id`, as
/// `author`, and lets the subject's Agent read it.
async fn file_foreign_twin(
    author: &ConfigAccess,
    home: &AgentHome,
    session_id: &str,
    agent_did: &str,
) -> String {
    crate::test_support::file_row(
        author,
        home.node_did(),
        session_id,
        home.agent_did(),
        ("AgentRequest", gents_protocol::schemas::AGENT_REQUEST),
        json!({
            "request_id": "subject", "retry_key": format!("twin:{session_id}"), "purpose": "normal",
            "node_did": home.node_did(), "session_id": session_id, "agent_did": agent_did,
            "content": "twin", "lifecycle_state": "failed", "created_at": "2026-01-01T00:00:00Z",
        }),
    )
    .await
}

async fn owed(runtime: &ConfigAccess) -> Vec<OwedDeliveryRow> {
    let response = runtime
        .execute(&format!("{{ OwedDelivery {{ {OWED_DELIVERY_FIELDS} }} }}"))
        .await
        .unwrap();
    serde_json::from_value(response["data"]["OwedDelivery"].clone()).unwrap()
}

/// A key other than the home's own, with the rights of an operator User and
/// `relation` on the home's Node, if any.
async fn another_author(home: &AgentHome, name: &str, relation: Option<&str>) -> ConfigAccess {
    let runtime = ConfigAccess::local_as(home.node.clone(), home.node_did().parse().unwrap());
    let keys = tempfile::tempdir().unwrap();
    let key = KeyIdentity::load_or_create(keys.path().join(name), None).unwrap();
    let did = key.did().parse().unwrap();
    GrantSet::OperatorUser.grant(&runtime, &did).await.unwrap();
    if let Some(relation) = relation {
        let node = published_node(home).await;
        home.store
            .client_access(&home.user)
            .add_actor_relationship("Node", &node, relation, &did)
            .await
            .unwrap();
    }
    home.store.client_access(&key)
}

async fn published_node(home: &AgentHome) -> String {
    let nodes = home
        .store
        .client_access(&home.user)
        .execute("{ Node { _docID } }")
        .await
        .unwrap();
    nodes["data"]["Node"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn file(
    access: &ConfigAccess,
    (collection, schema): (&str, &str),
    input: serde_json::Value,
) -> anyhow::Result<String> {
    access
        .transact_write("test.filed_row", |txn| {
            let variables = json!({ "input": input });
            Box::pin(async move {
                let created = txn
                    .execute_client_signed_create(
                        &format!("mutation($input: {collection}MutationInputArg!) {{ create_{collection}(input: $input) {{ _docID }} }}"),
                        &variables,
                        schema,
                    )
                    .await?;
                Ok::<_, anyhow::Error>(gents_store::graphql::created_doc_id(&created, collection)?)
            })
        })
        .await
}

const OWED: (&str, &str) = ("OwedDelivery", gents_protocol::schemas::OWED_DELIVERY);

#[nuclei::test]
async fn owed_deliveries_are_filed_by_the_node_key_and_the_node_owner() {
    let home = AgentHome::start("owed-create-gate").await;
    let node = published_node(&home).await;
    let runtime = ConfigAccess::local_as(home.node.clone(), home.node_did().parse().unwrap());
    let authors = [
        ("runtime-key", runtime),
        ("user", home.store.client_access(&home.user)),
        (
            "admin",
            another_author(&home, "admin", Some("administrator")).await,
        ),
        ("a", home.agent_access.clone()),
        (
            "reader",
            another_author(&home, "reader", Some("runtime_reader")).await,
        ),
        ("unrelated", another_author(&home, "unrelated", None).await),
    ];
    for case in gents_lean_vocab::families::owed_delivery_access_creation::cases() {
        let actor = case.input.actor.as_str();
        let access = authors
            .iter()
            .find_map(|(name, access)| (*name == actor).then_some(access))
            .expect("modeled author");
        case.check(
            file(
                access,
                OWED,
                json!({ "_nodeID": node, "delivery_key": actor, "node_did": home.node_did() }),
            )
            .await
            .is_ok(),
        );
    }
    home.node.shutdown().await.expect("node shutdown");
}

/// A delivery key is unique within one Node: a record under another Node with
/// the same key is not this runtime's delivery, which is recorded and redriven.
#[nuclei::test]
async fn another_nodes_record_never_takes_a_delivery_key() {
    let recorder = Arc::new(TerminalRecorder::refusing());
    let registry = Registry {
        request_terminal: vec![recorder.clone()],
        ..Registry::default()
    };
    let home = AgentHome::start_with(
        "owed-taken-key",
        gents_store::node_extension::Extensions::of(Arc::new(registry)),
    )
    .await;
    let runtime = ConfigAccess::local_as(home.node.clone(), home.node_did().parse().unwrap());
    let mut subject = ClaimedRequest::client_signed(&home, &home.binding)
        .ids("subject", "subject-session")
        .drive(Stage::Executing)
        .await;

    let author = another_author(&home, "author", None).await;
    let theirs = file(
        &author,
        ("Node", gents_protocol::schemas::NODE),
        json!({ "node_did": author.actor_did().unwrap() }),
    )
    .await
    .unwrap();
    let key = gents_protocol::owed_delivery::delivery_key(
        super::points::REQUEST_TERMINAL_STAGE,
        "terminal-recorder",
        gents_protocol::owed_delivery::OwedSubject::Request,
        &subject.doc_id,
        None,
    );
    let foreign = file(
        &author,
        OWED,
        json!({
            "_nodeID": theirs, "delivery_key": key, "node_did": home.node_did(),
            "settlement": "pending",
        }),
    )
    .await
    .unwrap();
    author
        .add_actor_relationship(
            "Node",
            &theirs,
            "administrator",
            &home.node_did().parse().unwrap(),
        )
        .await
        .unwrap();
    let seen = runtime
        .execute("{ OwedDelivery { _docID } }")
        .await
        .unwrap();
    assert_eq!(seen["data"]["OwedDelivery"][0]["_docID"], foreign.as_str());

    subject
        .lifecycle
        .terminalize_owned(
            RequestTerminalOutcome::Failed,
            gents_protocol::output::TerminalOutput::NoMessage,
            Some("the provider refused"),
        )
        .await
        .unwrap();
    recorder.accept();
    super::owed::redrive_pending(
        &home.node,
        home.node_did(),
        std::slice::from_ref(&home.agent_identity),
    )
    .await
    .unwrap();
    assert_eq!(recorder.events().len(), 1);
    home.node.shutdown().await.expect("node shutdown");
}

/// Rows that carry another request's `request_id`, filed in an unrelated
/// User's own session and in a session of the same Agent, change neither its
/// terminal nor the delivery it owes.
#[nuclei::test]
async fn a_request_twin_leaves_the_owed_terminal_delivery_alone() {
    let recorder = Arc::new(TerminalRecorder::refusing());
    let registry = Registry {
        request_terminal: vec![recorder.clone()],
        ..Registry::default()
    };
    let home = AgentHome::start_with(
        "owed-request-twin",
        gents_store::node_extension::Extensions::of(Arc::new(registry)),
    )
    .await;
    let runtime = ConfigAccess::local_as(home.node.clone(), home.node_did().parse().unwrap());
    let mut subject = ClaimedRequest::client_signed(&home, &home.binding)
        .ids("subject", "subject-session")
        .drive(Stage::Executing)
        .await;

    let keys = tempfile::tempdir().unwrap();
    let unrelated = KeyIdentity::load_or_create(keys.path().join("unrelated.key"), None).unwrap();
    GrantSet::OperatorUser
        .grant(&runtime, &unrelated.did().parse().unwrap())
        .await
        .unwrap();
    let unrelated_access = home.store.client_access(&unrelated);
    file_foreign_twin(
        &unrelated_access,
        &home,
        "unrelated-session",
        unrelated.did(),
    )
    .await;
    let user_access = home.store.client_access(&home.user);
    let same_agent =
        file_foreign_twin(&user_access, &home, "same-agent-session", home.agent_did()).await;
    let seen = home
        .agent_access
        .execute(r#"{ AgentRequest(filter: { request_id: { _eq: "subject" } }) { _docID } }"#)
        .await
        .unwrap();
    assert_eq!(seen["data"]["AgentRequest"].as_array().unwrap().len(), 3);

    let node_did = home.node_did();
    home.agent_access
        .transact_write("test.twin_terminal", |txn| {
            let same_agent = &same_agent;
            Box::pin(async move {
                super::points::request_terminal(
                    txn,
                    node_did,
                    same_agent,
                    "subject",
                    gents_protocol::request_lifecycle::RequestLifecycleState::Failed,
                    "twin",
                    "2026-01-01T00:00:00Z",
                )
                .await
            })
        })
        .await
        .unwrap();
    subject
        .lifecycle
        .terminalize_owned(
            RequestTerminalOutcome::Failed,
            gents_protocol::output::TerminalOutput::NoMessage,
            Some("the provider refused"),
        )
        .await
        .unwrap();
    let read = home
        .agent_access
        .execute(&format!(
            r#"{{ AgentRequest(docID: "{}") {{ lifecycle_state filed_under {{ _docID }} }} }}"#,
            subject.doc_id
        ))
        .await
        .unwrap();
    let read = &read["data"]["AgentRequest"][0];
    assert_eq!(read["lifecycle_state"], "failed");

    let records = owed(&runtime).await;
    assert_eq!(records.len(), 2, "{records:?}");
    let record = records
        .iter()
        .find(|record| record.subject_doc_id == subject.doc_id)
        .expect("the subject's own terminal is owed");
    assert_eq!(record.runner_did, home.agent_did());

    recorder.accept();
    super::owed::redrive_pending(
        &home.node,
        node_did,
        std::slice::from_ref(&home.agent_identity),
    )
    .await
    .unwrap();
    let delivered = recorder.events();
    assert_eq!(delivered.len(), 2, "{delivered:?}");
    let session = read["filed_under"]["_docID"].as_str().unwrap();
    let own: Vec<_> = delivered
        .iter()
        .filter(|event| event.session_doc_id == session)
        .collect();
    assert_eq!(own.len(), 1);
    assert_eq!(own[0].reason, "the provider refused");
    assert!(owed(&runtime).await.iter().all(
        |record| record.settlement == gents_protocol::owed_delivery::OwedSettlement::Delivered
    ));
    home.node.shutdown().await.expect("node shutdown");
}
