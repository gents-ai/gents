use super::*;
use gents_store::identity::NodeIdentity as _;

#[test]
fn generated_run_addressing_matches_lean() {
    gents_lean_vocab::families::eval_run_addressing::replay(|input| {
        run_addressed(
            &RunSelector {
                trigger: input.selector.trigger.clone(),
                collection: input.selector.collection.clone(),
                of_seed: input.selector.of_seed,
            },
            input.seed.as_deref(),
            &FiredRun {
                trigger: input.run.trigger.clone(),
                watched: input.run.watched.clone(),
                source: input.run.source.clone(),
                prior_to_stage: input.run.prior_to_stage,
            },
        )
    });
}

#[nuclei::test]
async fn watched_collections_resolves_grouped_event_group_state_to_event_source_collection() {
    let db = gents_store::test_support::TestStore::start(
        "eval-runs-grouped-source",
        gents_observe::lifecycle_hooks::composition(),
    )
    .await;
    let owner = db.node_identity.did().to_owned();
    let access =
        ConfigAccess::local_as(db.node.clone(), identity::Did::new(owner.as_str()).unwrap());
    let escaped = escape_graphql_string(&owner);

    access
        .write(
            "test.seed_grouped_sources",
            &format!(
                r#"mutation {{
                    create_EventSource(input: {{ node_did: "{escaped}", event_source_id: "ballots-src", source_collection: "BoardBallot", event_kind: "created" }}) {{ _docID }}
                    create_Trigger(input: {{ node_did: "{escaped}", trigger_id: "quorum-trigger", task_id: "t1", source: {{ kind: "event", event_source_id: "ballots-src" }}, enabled: true }}) {{ _docID }}
                }}"#,
            ),
        )
        .await
        .unwrap();
    access
        .write(
            "test.seed_grouped_fires", &gents_store::test_support::filed_rows_as(&access, &format!(
                r#"mutation {{
                    create_TriggerFire(input: [
                        {{ owner_did: "{escaped}", session_id: "fk-group", fire_key: "fk-group", fire_sequence: 1, trigger_id: "quorum-trigger", task_id: "t1", source_collection: "EventGroupState", source_doc_id: "grp-1", request_id: "req-group" }},
                        {{ owner_did: "{escaped}", session_id: "fk-direct", fire_key: "fk-direct", fire_sequence: 2, trigger_id: "direct-trigger", task_id: "t2", source_collection: "DirectDoc", source_doc_id: "doc-1", request_id: "req-direct" }}
                    ]) {{ _docID }}
                }}"#,
            )).await,
        )
        .await
        .unwrap();

    let watched = watched_collections(&access, &owner).await.unwrap();
    assert_eq!(
        watched.get("req-group").map(String::as_str),
        Some("BoardBallot")
    );
    assert_eq!(
        watched.get("req-direct").map(String::as_str),
        Some("DirectDoc")
    );

    // Cross-node isolation: a grouped TriggerFire whose owner_did != Trigger.node_did
    // must not bind to another node's colliding trigger_id/event_source_id.
    let other_dir = tempfile::tempdir().unwrap();
    let other_node = gents_store::identity::KeyIdentity::load_or_create(
        other_dir.path().join("other.key"),
        None,
    )
    .unwrap();
    let escaped_other = escape_graphql_string(other_node.did());
    access
        .write(
            "test.seed_other_node_trigger", &gents_store::test_support::filed_rows_as(&access, &format!(
                r#"mutation {{
                    create_EventSource(input: {{ node_did: "{escaped_other}", event_source_id: "foreign-src", source_collection: "ForeignCollection", event_kind: "created" }}) {{ _docID }}
                    create_Trigger(input: {{ node_did: "{escaped_other}", trigger_id: "foreign-only-trigger", task_id: "t1", source: {{ kind: "event", event_source_id: "foreign-src" }}, enabled: true }}) {{ _docID }}
                    create_TriggerFire(input: {{ owner_did: "{escaped}", session_id: "fk-foreign", fire_key: "fk-foreign", fire_sequence: 3, trigger_id: "foreign-only-trigger", task_id: "t1", source_collection: "EventGroupState", source_doc_id: "grp-2", request_id: "req-foreign" }}) {{ _docID }}
                }}"#,
            )).await,
        )
        .await
        .unwrap();
    let watched = watched_collections(&access, &owner).await.unwrap();
    assert_eq!(
        watched.get("req-foreign").map(String::as_str),
        Some("EventGroupState")
    );

    db.node.shutdown().await.unwrap();
}
