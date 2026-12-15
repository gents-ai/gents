use gents_store::config_client::{SchemaViewError, SchemaViewRefusal};
use gents_store::test_support::{unrelated_document_reader, TestStore};

use super::*;

const PARCEL_POLICY: &str = "name: Parcel access\nresources:\n  - name: parcels\n    relations:\n      - name: reader\n        types: [actor]\n    permissions:\n      - name: read\n        expr: reader\n      - name: update\n      - name: delete\n";

/// An Agent's schema tool on a home where the runtime Node holds `Parcel`, a
/// collection with a `@policy` and one document only the Node reads, and
/// `Flyer`, a collection without one.
async fn parcels() -> (TestStore, SchemaTool, ConfigAccess) {
    let (db, tool) = schema_agent_node().await;
    let owner = ConfigAccess::local_as(
        db.node.clone(),
        identity::Did::new(db.node.node_identity_did().unwrap()).unwrap(),
    );
    let policy = owner.add_document_policy(PARCEL_POLICY).await.unwrap();
    owner
        .add_collection(&format!(
            "type Parcel @policy(id: \"{policy}\", resource: \"parcels\") {{ label: String ts: DateTime weight: Int }}\ntype Flyer {{ title: String }}\ntype Crate {{ label: String ts: DateTime weight: Int }}"
        ))
        .await
        .unwrap();
    for mutation in [
        r#"mutation { create_Parcel(input: {label: "sealed"}) { _docID } }"#,
        r#"mutation { create_Flyer(input: {title: "posted"}) { _docID } }"#,
    ] {
        owner
            .write("schema_view_test.seed", mutation)
            .await
            .unwrap();
    }
    (db, tool, owner)
}

fn view(verb: &[&str], query: &str, sdl: &str) -> Value {
    json!({"argv": verb, "options": {"query": query, "sdl": sdl}})
}

async fn rows(access: &ConfigAccess, collection: &str, field: &str) -> Vec<Value> {
    access
        .execute(&format!("{{ {collection} {{ {field} }} }}"))
        .await
        .unwrap()["data"][collection]
        .as_array()
        .unwrap_or_else(|| panic!("{collection} returned no rows"))
        .clone()
}

async fn store_refusal(tool: &SchemaTool, query: &str, sdl: &str) -> SchemaViewRefusal {
    match tool.access.add_schema_view(query, sdl).await {
        Err(SchemaViewError::Refused(refused)) => refused.refusal,
        other => panic!("{query} / {sdl}: {other:?}"),
    }
}

#[nuclei::test]
async fn a_materialized_view_over_a_protected_collection_is_refused_by_the_tool_and_the_store() {
    let (_db, tool, _owner) = parcels().await;
    let query = "Parcel { label }";
    for sdl in [
        "type ParcelLabels { label: String }",
        "type ParcelLabels @materialized { label: String }",
    ] {
        let mut unpreviewed = view(&["view", "create"], query, sdl);
        unpreviewed["options"]["digest"] = json!("sha256:unseen");
        for call in [
            view(&["view", "preview", "create"], query, sdl),
            unpreviewed,
        ] {
            let refused = refusal(&tool, call).await;
            let error = refused["error"].as_str().unwrap();
            assert!(
                error.contains("@materialized(if: false)") && error.contains("Parcel"),
                "{refused}"
            );
            assert_eq!(
                refused["recovery"],
                json!({"tool": "db", "args": {"argv": ["help", "schema", "views", "virtual"]}})
            );
        }
        assert_eq!(
            store_refusal(&tool, query, sdl).await,
            SchemaViewRefusal::ProtectedSource
        );
    }
    assert!(tool
        .access
        .collection_version("ParcelLabels")
        .await
        .unwrap()
        .is_none());
}

#[nuclei::test]
async fn a_virtual_view_over_a_protected_collection_shows_a_reader_only_its_own_rows() {
    let (db, tool, owner) = parcels().await;
    for (query, sdl) in [
        (
            "Parcel { label }",
            "type ParcelLabels @materialized(if: false) { label: String }",
        ),
        (
            "Flyer { title }",
            "type FlyerTitles @materialized(if: false) { title: String }",
        ),
    ] {
        let created = apply(&tool, view(&["view", "create"], query, sdl)).await;
        assert_eq!(created["committed"], true, "{created}");
    }
    let stranger = unrelated_document_reader(&db.node).await;

    let seen = rows(&owner, "ParcelLabels", "label").await;
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0]["label"], "sealed");
    assert_eq!(rows(&stranger, "FlyerTitles", "title").await.len(), 1);
    assert_eq!(
        rows(&stranger, "ParcelLabels", "label").await,
        [] as [Value; 0]
    );
}

#[nuclei::test]
async fn a_view_over_a_runtime_collection_or_with_its_own_policy_is_refused() {
    let (_db, tool, _owner) = parcels().await;
    let runtime = gents_store::schema::catalog::runtime_collection_names()
        .next()
        .unwrap();
    let query = format!("{runtime} {{ _docID }}");
    let sdl = "type RuntimeAlias @materialized(if: false) { name: String }";
    let refused = refusal(&tool, view(&["view", "preview", "create"], &query, sdl)).await;
    let error = refused["error"].as_str().unwrap();
    assert!(
        error.contains("application collections only") && error.contains(runtime),
        "{refused}"
    );
    assert_eq!(
        refused["recovery"],
        json!({"tool": "db", "args": {"argv": ["schema", "collection", "list"]}})
    );
    assert_eq!(
        store_refusal(&tool, &query, sdl).await,
        SchemaViewRefusal::RuntimeSource
    );

    let live = tool
        .access
        .collection_version("Parcel")
        .await
        .unwrap()
        .unwrap();
    let guarded = format!(
        "type GuardedFlyers @materialized(if: false) @policy(id: \"{}\", resource: \"parcels\") {{ title: String }}",
        live["Policy"]["ID"].as_str().unwrap()
    );
    let refused = refusal(
        &tool,
        view(&["view", "preview", "create"], "Flyer { title }", &guarded),
    )
    .await;
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("Remove it from the view's type"),
        "{refused}"
    );
    assert_eq!(
        store_refusal(&tool, "Flyer { title }", &guarded).await,
        SchemaViewRefusal::TargetPolicy
    );
}

const PARCEL_ROLLUP: &str = r#"type ParcelRollup @downsample(interval: "1h", timeField: "ts") { label: String source_doc_id: String source_height: Int window_start: DateTime window_end: DateTime count: Int sum: Int }"#;

#[nuclei::test]
async fn a_refused_downsample_is_not_told_to_become_virtual() {
    let (_db, tool, _owner) = parcels().await;
    let query = "Parcel { label ts weight }";
    let refused = refusal(
        &tool,
        view(&["view", "preview", "create"], query, PARCEL_ROLLUP),
    )
    .await;
    let error = refused["error"].as_str().unwrap();
    assert!(
        error.contains("a @downsample target is always stored")
            && error.contains("Parcel")
            && !error.contains("Add @materialized(if: false)"),
        "{refused}"
    );
    assert_eq!(
        refused["recovery"],
        json!({"tool": "db", "args": {"argv": ["help", "schema", "collections", "downsample"]}})
    );
    assert_eq!(
        store_refusal(&tool, query, PARCEL_ROLLUP).await,
        SchemaViewRefusal::ProtectedSource
    );
}

#[nuclei::test]
async fn a_downsample_with_its_own_policy_is_told_to_drop_it() {
    let (_db, tool, _owner) = parcels().await;
    let live = tool
        .access
        .collection_version("Parcel")
        .await
        .unwrap()
        .unwrap();
    let guarded = PARCEL_ROLLUP.replacen(
        " {",
        &format!(
            " @policy(id: \"{}\", resource: \"parcels\") {{",
            live["Policy"]["ID"].as_str().unwrap()
        ),
        1,
    );
    let query = "Crate { label ts weight }";
    let refused = refusal(&tool, view(&["view", "preview", "create"], query, &guarded)).await;
    let error = refused["error"].as_str().unwrap();
    assert!(
        error.contains("Remove it from the target's type")
            && !error.contains("@materialized(if: false)"),
        "{refused}"
    );
    assert_eq!(
        refused["recovery"],
        json!({"tool": "db", "args": {"argv": ["help", "schema", "collections", "downsample"]}})
    );
    assert_eq!(
        store_refusal(&tool, query, &guarded).await,
        SchemaViewRefusal::TargetPolicy
    );
}

#[nuclei::test]
async fn a_collection_update_that_would_leave_a_refused_view_is_refused() {
    let (_db, tool, owner) = parcels().await;
    let created = apply(
        &tool,
        view(
            &["view", "create"],
            "Parcel { label }",
            "type ParcelLabels @materialized(if: false) { label: String }",
        ),
    )
    .await;
    assert_eq!(created["committed"], true, "{created}");
    let stored = json!({
        "argv": ["collection", "preview", "update"],
        "target_id": "ParcelLabels",
        "options": {"patch": [{"op": "replace", "path": "/ParcelLabels/IsMaterialized", "value": true}]}
    });
    let refused = refusal(&tool, stored).await;
    let error = refused["error"].as_str().unwrap();
    assert!(
        error.contains("would leave a view")
            && error.contains("ParcelLabels")
            && error.contains("Parcel:"),
        "{refused}"
    );
    assert_eq!(
        refused["recovery"],
        json!({"tool": "db", "args": {"argv": ["help", "schema", "views"]}})
    );
    let held = owner
        .collection_version("ParcelLabels")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(held["IsMaterialized"], false, "{held}");

    let widened = apply(
        &tool,
        json!({
            "argv": ["collection", "update"],
            "target_id": "Flyer",
            "options": {"patch": [{"op": "add", "path": "/Flyer/Fields/-", "value": {"Name": "body", "Kind": "String"}}]}
        }),
    )
    .await;
    assert_eq!(widened["committed"], true, "{widened}");
}
