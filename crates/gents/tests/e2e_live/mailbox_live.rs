use gents_documents::mailbox_write_decl::canonical_mailbox_write_decl;
use gents_documents::{DatastoreToolSurfaceDocument, DatastoreTools, SurfaceToolDecl, Tools};
use gents_protocol::operations::mailbox::MailboxListInput;
use gents_session::operations::mailbox;
use gents_store::collection::Collection;
use gents_store::identity::NodeIdentity;
use serde_json::json;

use crate::support::agent_requests::{submit_user_request, RequestActors};
use crate::support::live_inference::{
    bind_target, boot_live_agent, live_target, terminal_assistant_answer, wait_for_request_terminal,
};
use crate::support::trial_store;
use gents_store::test_support::TestStore;

const SESSION: &str = "live-mailbox-session";
const REQUEST: &str = "live-mailbox-request";

pub(crate) async fn configure(db: &TestStore) -> RequestActors {
    let target = live_target().await;
    let actors = bind_target(db, &target).await;
    let declaration = canonical_mailbox_write_decl();
    crate::support::fixtures::configure_agent_tools_as(
        &actors.fixture.access,
        actors.node_did(),
        actors.agent_did(),
        Some("Follow the user's requested tool call exactly. Once it succeeds, answer briefly without calling it again. When notified of a user's answer, acknowledge it briefly.".into()),
        Tools {
            node_did: actors.node_did().into(),
            tools_id: "live-mailbox-tools".into(),
            datastore: Some(DatastoreTools {
                datastore_tool_surface_ids: Some(vec!["live-mailbox".into()]),
                ..Default::default()
            }),
            ..Default::default()
        },
        vec![(Collection::DatastoreToolSurface, serde_json::to_value(DatastoreToolSurfaceDocument {
            surface_id: "live-mailbox".into(),
            node_did: actors.node_did().into(),
            display_name: None,
            enabled: true,
            entries: Some(vec![SurfaceToolDecl::Create(declaration)]),
            created_at: None,
            tags: vec![],
        }).unwrap())],
    ).await;
    actors
}

pub(crate) async fn file(actors: &RequestActors, payload: serde_json::Value) {
    let args = json!({"argv": ["file"], "options": payload});
    submit_user_request(
        actors.node_did(),
        &actors.fixture,
        SESSION,
        REQUEST,
        &format!(
            "Call mailbox with exactly these arguments: {args}. Then give a brief acknowledgement."
        ),
        Default::default(),
    )
    .await;
    assert_eq!(
        wait_for_request_terminal(&actors.fixture.access, REQUEST).await,
        "completed"
    );
}

#[nuclei::test(threads = 2)]
async fn filing_a_mailbox_item_returns_a_receipt_and_the_turn_continues() {
    let db = trial_store("live-mailbox-filing").await;
    let actors = configure(&db).await;
    let runtime = boot_live_agent(&db, db.node_identity.clone())
        .await
        .unwrap();
    file(
        &actors,
        json!({"title":"Crew ready", "summary":"The configured agents are ready."}),
    )
    .await;
    let items = mailbox::list(
        &actors.fixture.access,
        &MailboxListInput {
            requester_did: Some(actors.fixture.user.did().into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let [item] = items.as_slice() else {
        panic!("expected the filed mailbox item: {items:?}")
    };
    assert_eq!(item.title, "Crew ready");
    assert_eq!(item.requester_did, actors.fixture.user.did());
    assert_eq!(item.target_agent_did, actors.agent_did());
    assert_eq!(item.request_id.as_deref(), Some(REQUEST));
    assert!(!terminal_assistant_answer(&actors.fixture.access, REQUEST)
        .await
        .trim()
        .is_empty());
    let outsider_path = db.path().join("outsider.key");
    let outsider = nuclei::task::spawn_blocking(move || {
        gents_store::identity::KeyIdentity::load_or_create(outsider_path, None)
    })
    .await
    .unwrap();
    let admin = gents_store::config_client::ConfigAccess::local_as(
        db.node.clone(),
        db.node_identity.did().parse().unwrap(),
    );
    for permission in [
        gents_store::config_client::NodePermission::DocumentRead,
        gents_store::config_client::NodePermission::CollectionGet,
    ] {
        admin
            .grant_node_permission(&outsider.did().parse().unwrap(), permission)
            .await
            .unwrap();
    }
    let outside = db.client_access(&outsider);
    let hidden = outside
        .execute(&format!(
            "{{ MailboxItem(filter: {{ _docID: {{ _eq: \"{}\" }} }}) {{ _docID }} }}",
            gents_store::graphql::escape_graphql_string(&item.doc_id)
        ))
        .await
        .unwrap();
    assert!(hidden["data"]["MailboxItem"].as_array().unwrap().is_empty());
    runtime.shutdown().await;
}
