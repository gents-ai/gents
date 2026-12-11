use std::future::Future;
use std::sync::Arc;

use futures::future::{select, Either};
use nuclei::sync::Notify;
use serde_json::{json, Value};

use super::*;
use crate::config_client::{ConfigApplyTxn, GraphqlEndpoint};
use crate::test_support::{unrelated_document_reader, TestStore, STALL_CEILING};

const LEDGER_POLICY: &str = "name: Ledger access\nresources:\n  - name: ledgers\n    relations:\n      - name: reader\n        types: [actor]\n    permissions:\n      - name: read\n        expr: reader\n      - name: update\n      - name: delete\n";

#[test]
fn view_admission_matches_lean() {
    use gents_lean_vocab::families;
    families::schema_view_storage_copies_source::replay(|input| {
        ViewStorage::copies_source(input.storage)
    });
    families::schema_view_source_refusal::replay(|input| {
        view_source_refusal(
            input.storage,
            input.target_has_policy,
            input.source,
            input.source_has_policy,
            input.behind_copy,
        )
    });
    families::schema_view_change_refusal::replay(|change| {
        view_change_refusal(change.established, change.before, change.after)
    });
    families::schema_view_refusal::replay(|view| {
        let reach: Vec<ReachedCollection> = std::iter::once(&view.root)
            .chain(&view.joined)
            .enumerate()
            .map(|(position, reached)| ReachedCollection {
                name: position.to_string(),
                source: reached.source,
                has_policy: reached.has_policy,
                behind_copy: reached.behind_copy,
            })
            .collect();
        view_refusal(view.storage, view.target_has_policy, &reach).map(|(_, refusal)| refusal)
    });
}

struct Ledgers {
    store: TestStore,
    owner: ConfigAccess,
    policy: String,
}

const ROLLUP_FIELDS: &str = "label: String source_doc_id: String source_height: Int window_start: DateTime window_end: DateTime count: Int sum: Int avg: Float min: Int max: Int";

fn rollup(name: &str, directives: &str) -> String {
    format!(
        r#"type {name} @downsample(interval: "1h", timeField: "ts") {directives} {{ {ROLLUP_FIELDS} }}"#
    )
}

fn guarded_rollup(policy: &str) -> String {
    rollup(
        "GuardedRollup",
        &format!("@policy(id: \"{policy}\", resource: \"ledgers\")"),
    )
}

/// `Ledger` and `Meter` have a `@policy`, and `Ledger` one document its
/// creator alone reads. Without one: `LedgerNote` and `Shelf` relate to
/// `Ledger`, `Cover` relates to it through the ID `Ledger` stores, `Gauge` has
/// `Meter`'s fields and `Notice` stands alone.
async fn ledgers(name: &str) -> Ledgers {
    let store = TestStore::start(name, Default::default()).await;
    let owner = ConfigAccess::local_as(
        store.node.clone(),
        store.node.node_identity_did().unwrap().parse().unwrap(),
    );
    let policy = owner.add_document_policy(LEDGER_POLICY).await.unwrap();
    owner
        .add_collection(&format!(
            "type Ledger @policy(id: \"{policy}\", resource: \"ledgers\") {{ entry: String notes: [LedgerNote] cover: Cover @primary shelf: Shelf }}\n\
             type LedgerNote {{ text: String ledger: Ledger }}\n\
             type Cover {{ title: String ledger: Ledger }}\n\
             type Shelf {{ label: String ledgers: [Ledger] }}\n\
             type Notice {{ title: String }}\n\
             type Meter @policy(id: \"{policy}\", resource: \"ledgers\") {{ label: String ts: DateTime value: Int }}\n\
             type Gauge {{ label: String ts: DateTime value: Int }}"
        ))
        .await
        .unwrap();
    for mutation in [
        r#"mutation { create_Ledger(input: {entry: "private"}) { _docID } }"#,
        r#"mutation { create_Notice(input: {title: "public"}) { _docID } }"#,
    ] {
        owner
            .write("schema_view_test.seed", mutation)
            .await
            .unwrap();
    }
    Ledgers {
        store,
        owner,
        policy,
    }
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

async fn refused(access: &ConfigAccess, query: &str, sdl: &str) -> (String, SchemaViewRefusal) {
    match access.add_schema_view(query, sdl).await {
        Err(SchemaViewError::Refused(refused)) => (refused.collection, refused.refusal),
        other => panic!("{query} / {sdl}: {other:?}"),
    }
}

fn change_refused<T>(change: Result<T, SchemaViewError>) -> (String, String, SchemaViewRefusal)
where
    T: std::fmt::Debug,
{
    match change {
        Err(SchemaViewError::Refused(refused)) => {
            (refused.view, refused.collection, refused.refusal)
        }
        other => panic!("{other:?}"),
    }
}

fn protected(collection: &str) -> (String, SchemaViewRefusal) {
    (collection.to_owned(), SchemaViewRefusal::ProtectedSource)
}

/// What DefraDB's own handlers publish, past this owner's decision.
impl ConfigAccess {
    async fn add_undecided_view(&self, query: &str, sdl: &str) -> Result<(), ConfigClientError> {
        self.add_admitted_schema_view(query, sdl, self.schema_change_window().await)
            .await
    }

    async fn publish_undecided_patch(
        &self,
        collection: &str,
        patch: &Value,
    ) -> Result<Value, ConfigClientError> {
        self.publish_collection_patch(collection, patch, self.schema_change_window().await)
            .await
    }
}

#[nuclei::test]
async fn a_view_that_would_copy_a_protected_collection_is_refused() {
    let Ledgers { store, owner, .. } = ledgers("schema-view-copies").await;
    let protected = ("Ledger".to_owned(), SchemaViewRefusal::ProtectedSource);
    for (query, sdl) in [
        ("Ledger { entry }", "type LedgerCopy { entry: String }"),
        (
            "Ledger { entry }",
            "type LedgerCopy @materialized { entry: String }",
        ),
        (
            r#"LedgerNote(filter: {ledger: {entry: {_eq: "private"}}}) { text }"#,
            "type LedgerCopy { text: String }",
        ),
        (
            "LedgerNote { text ledger { entry } }",
            "type LedgerCopy { text: String }",
        ),
        (
            r#"LedgerNote(filter: {_or: [{text: {_eq: "x"}}, {_not: {ledger: {entry: {_eq: "private"}}}}]}) { text }"#,
            "type LedgerCopy { text: String }",
        ),
        (
            "Shelf { label total: COUNT(ledgers: {}) }",
            "type LedgerCopy { label: String total: Int }",
        ),
    ] {
        assert_eq!(refused(&owner, query, sdl).await, protected, "{query}");
    }
    assert!(owner
        .collection_version("LedgerCopy")
        .await
        .unwrap()
        .is_none());

    owner
        .add_schema_view("LedgerNote { text }", "type NoteTexts { text: String }")
        .await
        .unwrap();
    owner
        .add_schema_view("Notice { title }", "type NoticeTitles { title: String }")
        .await
        .unwrap();
    let stranger = unrelated_document_reader(&store.node).await;
    assert_eq!(rows(&stranger, "NoticeTitles", "title").await.len(), 1);
}

#[nuclei::test]
async fn a_virtual_view_keeps_its_sources_policy_for_every_reader() {
    let Ledgers { store, owner, .. } = ledgers("schema-view-virtual").await;
    owner
        .add_schema_view(
            "Ledger { entry }",
            "type LedgerEntries @materialized(if: false) { entry: String }",
        )
        .await
        .unwrap();
    owner
        .add_schema_view(
            "Notice { title }",
            "type NoticeBoard @materialized(if: false) { title: String }",
        )
        .await
        .unwrap();
    let stranger = unrelated_document_reader(&store.node).await;

    let seen = rows(&owner, "LedgerEntries", "entry").await;
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0]["entry"], "private");
    assert_eq!(rows(&stranger, "NoticeBoard", "title").await.len(), 1);
    assert_eq!(
        rows(&stranger, "LedgerEntries", "entry").await,
        [] as [Value; 0]
    );

    assert_eq!(
        refused(
            &owner,
            "LedgerEntries { entry }",
            "type LedgerEntriesCopy { entry: String }"
        )
        .await,
        ("Ledger".to_owned(), SchemaViewRefusal::ProtectedSource),
        "a copy of a virtual view copies that view's source"
    );
}

#[nuclei::test]
async fn a_view_reads_application_collections_and_declares_no_policy() {
    let Ledgers { owner, policy, .. } = ledgers("schema-view-sources").await;
    let runtime = crate::schema::catalog::runtime_collection_names()
        .next()
        .unwrap();
    for (query, sdl, collection, refusal) in [
        (
            format!("{runtime} {{ _docID }}"),
            "type RuntimeAlias @materialized(if: false) { name: String }".to_owned(),
            runtime,
            SchemaViewRefusal::RuntimeSource,
        ),
        (
            "Absent { title }".to_owned(),
            "type AbsentTitles @materialized(if: false) { title: String }".to_owned(),
            "Absent",
            SchemaViewRefusal::SourceUnknown,
        ),
        (
            "Notice { title }".to_owned(),
            format!(
                "type GuardedNotices @materialized(if: false) @policy(id: \"{policy}\", resource: \"ledgers\") {{ title: String }}"
            ),
            "Notice",
            SchemaViewRefusal::TargetPolicy,
        ),
    ] {
        assert_eq!(
            refused(&owner, &query, &sdl).await,
            (collection.to_owned(), refusal),
            "{query}"
        );
    }
}

/// External premise of `SchemaView`, observed on the pinned DefraDB: what the
/// guard refuses is what DefraDB would otherwise serve.
#[nuclei::test]
async fn defradb_serves_a_copied_protected_source_and_skips_a_views_own_policy() {
    let Ledgers {
        store,
        owner,
        policy,
    } = ledgers("schema-view-premise").await;
    let stranger = unrelated_document_reader(&store.node).await;
    assert_eq!(rows(&stranger, "Ledger", "entry").await, [] as [Value; 0]);

    owner
        .add_undecided_view("Ledger { entry }", "type LedgerCopy { entry: String }")
        .await
        .unwrap();
    let leaked = rows(&stranger, "LedgerCopy", "entry").await;
    assert_eq!(leaked.len(), 1, "{leaked:?}");
    assert_eq!(leaked[0]["entry"], "private");

    owner
        .add_undecided_view(
            "Notice { title }",
            &format!(
                "type GuardedNotices @materialized(if: false) @policy(id: \"{policy}\", resource: \"ledgers\") {{ title: String }}"
            ),
        )
        .await
        .unwrap();
    assert_eq!(rows(&stranger, "GuardedNotices", "title").await.len(), 1);
}

/// A relation's ID read from the collection that does not store it is a join
/// of the collection that does.
#[nuclei::test]
async fn a_stored_view_reading_a_relation_id_another_collection_holds_is_refused() {
    let Ledgers { owner, .. } = ledgers("schema-view-relation-id").await;
    for (query, sdl) in [
        (
            "Cover(filter: {_ledgerID: {_ne: null}}) { title }",
            "type CoverCopy { title: String }",
        ),
        (
            "Cover { title held: _ledgerID }",
            "type CoverCopy { title: String held: ID }",
        ),
        (
            r#"Cover(filter: {_and: [{_ledgerID: {_ne: null}}, {title: {_eq: "x"}}]}) { title }"#,
            "type CoverCopy { title: String }",
        ),
    ] {
        assert_eq!(
            refused(&owner, query, sdl).await,
            protected("Ledger"),
            "{query}"
        );
    }
    assert!(owner
        .collection_version("CoverCopy")
        .await
        .unwrap()
        .is_none());

    owner
        .check_schema_view(
            "Ledger { entry _coverID }",
            "type LedgerCovers @materialized(if: false) { entry: String _coverID: ID }",
        )
        .await
        .unwrap();
    owner
        .add_schema_view(
            "Cover(filter: {_ledgerID: {_ne: null}}) { title }",
            "type CoverBoard @materialized(if: false) { title: String }",
        )
        .await
        .unwrap();
}

/// A name that is a string, an alias or a field of another collection is not
/// a relation the query reads.
#[nuclei::test]
async fn a_view_is_not_refused_for_a_name_its_query_does_not_read_as_a_relation() {
    let Ledgers { store, owner, .. } = ledgers("schema-view-names").await;
    owner
        .add_schema_view(
            r#"Cover(filter: {title: {_eq: "ledger"}}) { title }"#,
            "type CoverTitles { title: String }",
        )
        .await
        .unwrap();
    for (query, sdl) in [
        (
            "Cover { ledger: title }",
            "type CoverAliases { ledger: String }",
        ),
        (
            "Notice { notes: title }",
            "type NoticeAliases { notes: String }",
        ),
        (
            r#"Notice(filter: {title: {_in: ["ledger", "_ledgerID", "notes"]}}) { title }"#,
            "type NoticePicks { title: String }",
        ),
    ] {
        owner
            .check_schema_view(query, sdl)
            .await
            .unwrap_or_else(|error| panic!("{query}: {error:?}"));
    }
    owner
        .add_schema_view(
            "LedgerNote { text }",
            "type NoteBoard { text: String ledger: Ledger }",
        )
        .await
        .expect("a target SDL may name a collection the node holds");
    let stranger = unrelated_document_reader(&store.node).await;
    assert_eq!(
        rows(&stranger, "CoverTitles", "title").await,
        [] as [Value; 0]
    );
}

/// `Memo.body` is cut into the generated `Memo__body_chunk`, which has no
/// `@policy` of its own and is read under `Memo`'s.
#[nuclei::test]
async fn a_stored_view_over_the_chunks_of_a_protected_collection_is_refused() {
    let store = TestStore::start("schema-view-chunks", Default::default()).await;
    let owner = ConfigAccess::local_as(
        store.node.clone(),
        store.node.node_identity_did().unwrap().parse().unwrap(),
    );
    let policy = owner.add_document_policy(LEDGER_POLICY).await.unwrap();
    owner
        .add_collection(&format!(
            "type Memo @policy(id: \"{policy}\", resource: \"ledgers\") {{ body: String @chunk }}"
        ))
        .await
        .unwrap();
    owner
        .write(
            "schema_view_test.seed",
            r#"mutation { create_Memo(input: {body: "sealed text"}) { _docID } }"#,
        )
        .await
        .unwrap();
    let chunks = owner
        .collection_version("Memo__body_chunk")
        .await
        .unwrap()
        .expect("@chunk generates a collection");
    assert!(chunks["Policy"].is_null(), "{chunks}");
    let stranger = unrelated_document_reader(&store.node).await;
    assert_eq!(rows(&owner, "Memo__body_chunk", "text").await.len(), 1);
    assert_eq!(
        rows(&stranger, "Memo__body_chunk", "text").await,
        [] as [Value; 0]
    );

    for sdl in [
        "type MemoPassages { text: String }",
        "type MemoPassages @materialized { text: String }",
    ] {
        assert_eq!(
            refused(&owner, "Memo__body_chunk { text }", sdl).await,
            protected("Memo"),
            "{sdl}"
        );
    }
    assert!(owner
        .collection_version("MemoPassages")
        .await
        .unwrap()
        .is_none());

    owner
        .add_schema_view(
            "Memo__body_chunk { text }",
            "type MemoPassages @materialized(if: false) { text: String }",
        )
        .await
        .unwrap();
    let seen = rows(&owner, "MemoPassages", "text").await;
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0]["text"], "sealed text");
    assert_eq!(
        rows(&stranger, "MemoPassages", "text").await,
        [] as [Value; 0]
    );

    owner
        .add_undecided_view(
            "Memo__body_chunk { text }",
            "type MemoCopy { text: String }",
        )
        .await
        .unwrap();
    let leaked = rows(&stranger, "MemoCopy", "text").await;
    assert_eq!(leaked.len(), 1, "{leaked:?}");
    assert_eq!(leaked[0]["text"], "sealed text");
}

#[nuclei::test]
async fn a_downsample_of_a_protected_collection_or_with_its_own_policy_is_refused() {
    let Ledgers { owner, policy, .. } = ledgers("schema-view-downsample").await;
    assert_eq!(
        refused(
            &owner,
            "Meter { label ts value }",
            &rollup("MeterRollup", "")
        )
        .await,
        protected("Meter")
    );
    assert_eq!(
        refused(
            &owner,
            "Meter { label ts value }",
            &rollup("MeterRollup", "@materialized(if: false)")
        )
        .await,
        protected("Meter"),
        "a downsample is stored whatever @materialized says"
    );
    assert!(owner
        .collection_version("MeterRollup")
        .await
        .unwrap()
        .is_none());

    owner
        .add_schema_view("Gauge { label ts value }", &rollup("GaugeRollup", ""))
        .await
        .expect("the same downsample over a collection without a @policy");
    assert_eq!(
        refused(&owner, "Gauge { label ts value }", &guarded_rollup(&policy)).await,
        ("Gauge".to_owned(), SchemaViewRefusal::TargetPolicy)
    );
    assert!(owner
        .collection_version("GuardedRollup")
        .await
        .unwrap()
        .is_none());
}

/// External premise of `SchemaView`, observed on the pinned DefraDB: a
/// `@policy` on a downsample's target keeps no reader from its windows.
#[nuclei::test]
async fn defradb_serves_a_downsamples_windows_past_its_own_policy() {
    let Ledgers {
        store,
        owner,
        policy,
    } = ledgers("schema-view-downsample-policy").await;
    owner
        .write(
            "schema_view_test.seed",
            r#"mutation { create_Gauge(input: {label: "early", ts: "2026-01-01T00:10:00Z", value: 1}) { _docID } }"#,
        )
        .await
        .unwrap();
    owner
        .add_undecided_view("Gauge { label ts value }", &guarded_rollup(&policy))
        .await
        .unwrap();
    let guarded = owner
        .collection_version("GuardedRollup")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(guarded["Policy"]["ID"], policy.as_str(), "{guarded}");

    let stranger = unrelated_document_reader(&store.node).await;
    assert_eq!(
        rows(&stranger, "Ledger", "entry").await,
        [] as [Value; 0],
        "the same policy and resource keep the stranger from a collection"
    );
    let windows = rows(&owner, "GuardedRollup", "label count").await;
    assert_eq!(windows.len(), 1, "{windows:?}");
    assert_eq!(windows[0]["label"], "early");
    assert_eq!(
        rows(&stranger, "GuardedRollup", "label count").await,
        windows
    );
}

/// A view over a view that holds a copy serves that copy, whatever its own
/// storage: views created before this owner, or through DefraDB's handler.
#[nuclei::test]
async fn a_view_over_a_stored_view_of_a_protected_collection_is_refused() {
    let Ledgers { store, owner, .. } = ledgers("schema-view-over-stored").await;
    owner
        .add_undecided_view("Ledger { entry }", "type LedgerCopy { entry: String }")
        .await
        .unwrap();
    owner
        .add_undecided_view("Meter { label ts value }", &rollup("MeterRollup", ""))
        .await
        .unwrap();
    for (query, sdl, protected_source) in [
        (
            "LedgerCopy { entry }",
            "type LedgerWindow @materialized(if: false) { entry: String }",
            "Ledger",
        ),
        (
            "LedgerCopy { entry }",
            "type LedgerWindow { entry: String }",
            "Ledger",
        ),
        (
            "MeterRollup { label count }",
            "type MeterCounts @materialized(if: false) { label: String count: Int }",
            "Meter",
        ),
    ] {
        assert_eq!(
            refused(&owner, query, sdl).await,
            protected(protected_source),
            "{query} / {sdl}"
        );
    }

    owner
        .add_undecided_view(
            "LedgerCopy { entry }",
            "type LedgerWindow @materialized(if: false) { entry: String }",
        )
        .await
        .unwrap();
    let stranger = unrelated_document_reader(&store.node).await;
    let leaked = rows(&stranger, "LedgerWindow", "entry").await;
    assert_eq!(leaked.len(), 1, "{leaked:?}");
    assert_eq!(leaked[0]["entry"], "private");
}

async fn versions_of(access: &ConfigAccess, collection: &str) -> Vec<Value> {
    access
        .collection_versions()
        .await
        .unwrap()
        .into_iter()
        .filter(|version| version["Name"] == collection)
        .collect()
}

#[nuclei::test]
async fn a_patch_that_would_leave_a_refused_view_is_not_published() {
    let Ledgers { owner, .. } = ledgers("schema-view-patch").await;
    owner
        .add_schema_view(
            "Ledger { entry }",
            "type LedgerEntries @materialized(if: false) { entry: String }",
        )
        .await
        .unwrap();
    owner
        .add_schema_view("Notice { title }", "type NoticeTitles { title: String }")
        .await
        .unwrap();
    let held = owner.collection_versions().await.unwrap();

    let stored = json!([{"op": "replace", "path": "/LedgerEntries/IsMaterialized", "value": true}]);
    assert_eq!(
        change_refused(
            owner
                .patch_collection_schema("LedgerEntries", &stored)
                .await
        ),
        (
            "LedgerEntries".to_owned(),
            "Ledger".to_owned(),
            SchemaViewRefusal::ProtectedSource
        )
    );

    let mut source = versions_of(&owner, "NoticeTitles").await[0]["Query"].clone();
    source["Query"]["Name"] = json!("Ledger");
    source["Query"]["Fields"][0]["Name"] = json!("entry");
    let requeried = json!([{"op": "replace", "path": "/NoticeTitles/Query", "value": source}]);
    assert_eq!(
        change_refused(
            owner
                .patch_collection_schema("NoticeTitles", &requeried)
                .await
        ),
        (
            "NoticeTitles".to_owned(),
            "Ledger".to_owned(),
            SchemaViewRefusal::ProtectedSource
        )
    );

    assert_eq!(
        owner.collection_versions().await.unwrap(),
        held,
        "a refused or only checked patch publishes nothing"
    );

    let widened = json!([{"op": "add", "path": "/Notice/Fields/-", "value": {"Name": "body", "Kind": "String"}}]);
    owner.check_schema_patch(&widened).await.unwrap();
    assert_eq!(owner.collection_versions().await.unwrap(), held);
    owner
        .patch_collection_schema("Notice", &widened)
        .await
        .unwrap();
    assert_eq!(versions_of(&owner, "Notice").await.len(), 2);
}

#[nuclei::test]
async fn a_view_refused_before_a_change_does_not_refuse_it_and_cannot_be_activated() {
    let Ledgers { owner, .. } = ledgers("schema-view-activate").await;
    owner
        .add_undecided_view("Ledger { entry }", "type LedgerCopy { entry: String }")
        .await
        .unwrap();
    let widened = json!([{"op": "add", "path": "/Notice/Fields/-", "value": {"Name": "body", "Kind": "String"}}]);
    owner
        .patch_collection_schema("Notice", &widened)
        .await
        .expect("a view refused before a change does not refuse the change");

    owner
        .add_undecided_view("Meter { label }", "type MeterCopy { label: String }")
        .await
        .unwrap();
    let first = versions_of(&owner, "MeterCopy").await[0]["VersionID"]
        .as_str()
        .unwrap()
        .to_owned();
    let relabelled = json!([{"op": "add", "path": "/MeterCopy/Fields/-", "value": {"Name": "note", "Kind": "String"}}]);
    assert_eq!(
        change_refused(
            owner
                .patch_collection_schema("MeterCopy", &relabelled)
                .await
        ),
        (
            "MeterCopy".to_owned(),
            "Meter".to_owned(),
            SchemaViewRefusal::ProtectedSource
        ),
        "a patch of a refused view establishes a new definition of it"
    );
    owner
        .publish_undecided_patch("MeterCopy", &relabelled)
        .await
        .unwrap();
    let versions = versions_of(&owner, "MeterCopy").await;
    let retired: Vec<&Value> = versions
        .iter()
        .filter(|version| version["IsActive"] == false)
        .collect();
    assert_eq!(retired.len(), 1, "{versions:?}");
    assert_eq!(retired[0]["VersionID"], first.as_str());

    assert_eq!(
        change_refused(owner.activate_collection_version(&first).await),
        (
            "MeterCopy".to_owned(),
            "Meter".to_owned(),
            SchemaViewRefusal::ProtectedSource
        )
    );
    assert_eq!(versions_of(&owner, "MeterCopy").await, versions);
}

#[nuclei::test]
async fn a_schema_change_over_http_is_decided_from_a_discarded_transaction() {
    let Ledgers { store, owner, .. } = ledgers("schema-view-http").await;
    owner
        .add_schema_view(
            "Ledger { entry }",
            "type LedgerEntries @materialized(if: false) { entry: String }",
        )
        .await
        .unwrap();
    let held = owner.collection_versions().await.unwrap();
    let client = store.client_access(store.node_identity.as_ref());

    let stored = json!([{"op": "replace", "path": "/LedgerEntries/IsMaterialized", "value": true}]);
    assert_eq!(
        change_refused(
            client
                .patch_collection_schema("LedgerEntries", &stored)
                .await
        ),
        (
            "LedgerEntries".to_owned(),
            "Ledger".to_owned(),
            SchemaViewRefusal::ProtectedSource
        )
    );
    let widened = json!([{"op": "add", "path": "/Notice/Fields/-", "value": {"Name": "body", "Kind": "String"}}]);
    client.check_schema_patch(&widened).await.unwrap();
    assert_eq!(owner.collection_versions().await.unwrap(), held);
    client
        .patch_collection_schema("Notice", &widened)
        .await
        .unwrap();
    assert_eq!(versions_of(&owner, "Notice").await.len(), 2);
}

/// External premise (pinned DefraDB `patch_collection_with_txn`): a patch
/// gives an existing collection a `@policy` only when the collection is
/// `@governed`, so the definitions such a patch leaves are given here.
#[nuclei::test]
async fn a_policy_given_to_a_collection_a_stored_view_reads_refuses_the_change() {
    let Ledgers { owner, .. } = ledgers("schema-view-policy-added").await;
    owner
        .add_schema_view("Notice { title }", "type NoticeTitles { title: String }")
        .await
        .unwrap();
    let before = decoded(owner.collection_versions().await.unwrap()).unwrap();
    let held = |name: &str| before.iter().position(|held| held.name == name).unwrap();
    let mut after = before.clone();
    after[held("Notice")].policy = before[held("Ledger")].policy.clone();
    let refused = schema_change_refusal(&before, &after).unwrap();
    assert_eq!(
        (
            refused.view.as_str(),
            refused.collection.as_str(),
            refused.refusal
        ),
        ("NoticeTitles", "Notice", SchemaViewRefusal::ProtectedSource)
    );
    assert!(schema_change_refusal(&before, &before).is_none());

    let binding = versions_of(&owner, "Ledger").await[0]["Policy"].clone();
    let guarded = json!([{"op": "add", "path": "/Notice/Policy", "value": binding}]);
    assert!(matches!(
        owner.patch_collection_schema("Notice", &guarded).await,
        Err(SchemaViewError::ConfigClient(_))
    ));
}

const SEALED_READING: &str = "sealed";

struct Readings {
    store: TestStore,
    owner: ConfigAccess,
    stranger: ConfigAccess,
    /// Points the virtual view `Readings` at `Meter`, which has a `@policy`.
    repoint: Value,
}

/// A virtual view `Readings` over `Gauge`, which has no `@policy`, beside a
/// `Meter` document only its creator reads.
async fn readings(name: &str) -> Readings {
    let Ledgers { store, owner, .. } = ledgers(name).await;
    for mutation in [
        format!(
            r#"mutation {{ create_Meter(input: {{label: "{SEALED_READING}", ts: "2026-01-01T00:00:00Z", value: 1}}) {{ _docID }} }}"#
        ),
        r#"mutation { create_Gauge(input: {label: "open", ts: "2026-01-01T00:00:00Z", value: 1}) { _docID } }"#.to_owned(),
    ] {
        owner
            .write("schema_view_test.seed", &mutation)
            .await
            .unwrap();
    }
    owner
        .add_schema_view(
            "Gauge { label }",
            "type Readings @materialized(if: false) { label: String }",
        )
        .await
        .unwrap();
    let stranger = unrelated_document_reader(&store.node).await;
    assert_eq!(rows(&stranger, "Meter", "label").await, [] as [Value; 0]);
    let mut source = versions_of(&owner, "Readings").await[0]["Query"].clone();
    source["Query"]["Name"] = json!("Meter");
    let repoint = json!([{"op": "replace", "path": "/Readings/Query", "value": source}]);
    Readings {
        store,
        owner,
        stranger,
        repoint,
    }
}

async fn copy_readings(access: ConfigAccess) -> Result<(), SchemaViewError> {
    access
        .add_schema_view("Readings { label }", "type ReadingsCopy { label: String }")
        .await
}

/// Runs `first` to the last of its `operations` embedded operations, the one
/// that publishes what it decided, then starts `second` and lets `first`
/// publish only once `second` waits at the node's schema-change gate.
async fn decided_then_contended<A, B, F, S>(
    store: &TestStore,
    first: F,
    operations: usize,
    second: S,
) -> (A, B)
where
    A: std::fmt::Debug + Send + 'static,
    B: std::fmt::Debug + Send + 'static,
    F: Future<Output = A> + Send + 'static,
    S: Future<Output = B> + Send + 'static,
{
    let reached = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let mut first = nuclei::spawn(ConfigApplyTxn::with_owned_local_operation_pause(
        reached.clone(),
        release.clone(),
        first,
    ));
    for operation in 1..=operations {
        let held = std::pin::pin!(reached.notified());
        match nuclei::time::timeout(STALL_CEILING, select(held, &mut first)).await {
            Ok(Either::Left(_)) => {}
            Ok(Either::Right((outcome, _))) => {
                panic!("the first change ended before operation {operation}: {outcome:?}")
            }
            Err(_) => panic!("the first change stalled before operation {operation}"),
        }
        if operation < operations {
            release.notify_one();
        }
    }
    let gate = gate::SchemaChangeGate::for_node(&store.node);
    let mut second = nuclei::spawn(second);
    let queued = std::pin::pin!(gate.queued());
    match nuclei::time::timeout(STALL_CEILING, select(queued, &mut second)).await {
        Ok(Either::Left(_)) => {}
        Ok(Either::Right((outcome, _))) => {
            panic!("the second change was decided while the first was unpublished: {outcome:?}")
        }
        Err(_) => panic!("the second change neither waits at the gate nor ends"),
    }
    release.notify_one();
    (first.await, second.await)
}

/// `tla/SchemaViewAdmission.tla`: a copy of `Readings` is decided while
/// `Readings` reads `Gauge`, and the patch that points `Readings` at the
/// protected `Meter` is decided only once the copy exists.
#[nuclei::test]
async fn a_patch_contending_with_a_view_creation_is_decided_after_the_view_exists() {
    let Readings {
        store,
        owner,
        stranger,
        repoint,
    } = readings("schema-view-gate-view-first").await;
    let patching = owner.clone();
    let (created, patched) =
        decided_then_contended(&store, copy_readings(owner.clone()), 2, async move {
            patching.patch_collection_schema("Readings", &repoint).await
        })
        .await;
    created.unwrap();
    assert_eq!(
        change_refused(patched),
        (
            "ReadingsCopy".to_owned(),
            "Meter".to_owned(),
            SchemaViewRefusal::ProtectedSource
        )
    );
    let copied = rows(&stranger, "ReadingsCopy", "label").await;
    assert_eq!(copied.len(), 1, "{copied:?}");
    assert_eq!(copied[0]["label"], "open");
}

/// The other order: the patch is decided and published first, and the copy
/// of `Readings` is decided over the `Meter` it then reads.
#[nuclei::test]
async fn a_view_creation_contending_with_a_patch_is_decided_after_the_patch_is_published() {
    let Readings {
        store,
        owner,
        stranger,
        repoint,
    } = readings("schema-view-gate-patch-first").await;
    let patching = owner.clone();
    let (patched, created) = decided_then_contended(
        &store,
        async move { patching.patch_collection_schema("Readings", &repoint).await },
        3,
        copy_readings(owner.clone()),
    )
    .await;
    patched.unwrap();
    match created {
        Err(SchemaViewError::Refused(refused)) => assert_eq!(
            (refused.collection.as_str(), refused.refusal),
            ("Meter", SchemaViewRefusal::ProtectedSource)
        ),
        other => panic!("{other:?}"),
    }
    assert!(owner
        .collection_version("ReadingsCopy")
        .await
        .unwrap()
        .is_none());
    let seen = rows(&owner, "Readings", "label").await;
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0]["label"], SEALED_READING);
    assert_eq!(rows(&stranger, "Readings", "label").await, [] as [Value; 0]);
}

/// External premise of the gate, observed on the pinned DefraDB: published
/// in the order the gate excludes, the copy holds the protected rows.
#[nuclei::test]
async fn defradb_copies_a_protected_collection_a_view_was_pointed_at_before_its_copy() {
    let Readings {
        owner,
        stranger,
        repoint,
        ..
    } = readings("schema-view-gate-premise").await;
    owner
        .publish_undecided_patch("Readings", &repoint)
        .await
        .unwrap();
    owner
        .add_undecided_view("Readings { label }", "type ReadingsCopy { label: String }")
        .await
        .unwrap();
    let leaked = rows(&stranger, "ReadingsCopy", "label").await;
    assert_eq!(leaked.len(), 1, "{leaked:?}");
    assert_eq!(leaked[0]["label"], SEALED_READING);
}

/// A decision dropped while DefraDB stages its change leaves no transaction
/// open on the server.
#[nuclei::test]
async fn a_dropped_schema_change_decision_discards_its_staging_transaction() {
    use axum::routing::{delete, get, post};
    use axum::{Json, Router};

    let staging = Arc::new(Notify::new());
    let discarded = Arc::new(Notify::new());
    let (listener, address) = crate::http_server::bind_loopback().await.unwrap();
    let app = Router::new()
        .route(
            "/api/v0/collections",
            get(|| async { Json(json!([])) }).patch({
                let staging = staging.clone();
                move || async move {
                    staging.notify_one();
                    std::future::pending::<()>().await
                }
            }),
        )
        .route("/api/v0/tx", post(|| async { Json(json!({"id": 7})) }))
        .route(
            "/api/v0/tx/7",
            delete({
                let discarded = discarded.clone();
                move || async move { discarded.notify_one() }
            }),
        );
    let server = crate::test_support::spawn_test_router_on(listener, app);
    let access = ConfigAccess::Graphql(GraphqlEndpoint::anonymous(format!(
        "http://{address}/api/v0/graphql"
    )));
    let patch = json!([{"op": "add", "path": "/Notice/Fields/-", "value": {"Name": "body", "Kind": "String"}}]);
    {
        let decision = std::pin::pin!(access.check_schema_patch(&patch));
        let staged = std::pin::pin!(staging.notified());
        match nuclei::time::timeout(STALL_CEILING, select(decision, staged)).await {
            Ok(Either::Right(_)) => {}
            Ok(Either::Left((outcome, _))) => {
                panic!("decided without staging the patch: {outcome:?}")
            }
            Err(_) => panic!("the decision never reached DefraDB's staging of the patch"),
        }
    }
    nuclei::time::timeout(STALL_CEILING, discarded.notified())
        .await
        .expect("the dropped decision's transaction is discarded");
    server.abort();
}

const IDENTITY_LENS_WASM: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x0a, 0x02, 0x60, 0x00, 0x01, 0x7f, 0x60,
    0x01, 0x7f, 0x01, 0x7f, 0x02, 0x0d, 0x01, 0x04, b'l', b'e', b'n', b's', 0x04, b'n', b'e', b'x',
    b't', 0x00, 0x00, 0x03, 0x03, 0x02, 0x01, 0x00, 0x05, 0x03, 0x01, 0x00, 0x01, 0x07, 0x1e, 0x03,
    0x06, b'm', b'e', b'm', b'o', b'r', b'y', 0x02, 0x00, 0x05, b'a', b'l', b'l', b'o', b'c', 0x00,
    0x01, 0x09, b't', b'r', b'a', b'n', b's', b'f', b'o', b'r', b'm', 0x00, 0x02, 0x0a, 0x0c, 0x02,
    0x05, 0x00, 0x41, 0x80, 0x08, 0x0b, 0x04, 0x00, 0x10, 0x00, 0x0b,
];

#[nuclei::test]
async fn schema_change_enforces_view_acp_for_lens_backed_views_and_migrations() {
    use crate::config_client::schema_gate::SchemaChangeError;

    let Ledgers { store, owner, .. } = ledgers("schema-change-view-acp").await;
    let stranger = unrelated_document_reader(&store.node).await;
    let modules = vec![lens::LensModule::from_bytes(IDENTITY_LENS_WASM.to_vec())];

    let refused = owner
        .transact_schema({
            let modules = modules.clone();
            move |schema| {
                Box::pin(async move {
                    schema
                        .add_lens_backed_view(
                            "Ledger { entry }",
                            "type LedgerMat { entry: String }",
                            Some(&modules),
                        )
                        .await
                })
            }
        })
        .await
        .unwrap_err();
    assert!(
        matches!(
            refused,
            SchemaChangeError::View(SchemaViewError::Refused(ref r))
                if r.collection == "Ledger" && r.refusal == SchemaViewRefusal::ProtectedSource
        ),
        "{refused:?}"
    );
    assert!(owner
        .collection_version("LedgerMat")
        .await
        .unwrap()
        .is_none());

    let created = owner
        .transact_schema({
            let modules = modules.clone();
            move |schema| {
                Box::pin(async move {
                    schema
                        .add_lens_backed_view(
                            "Ledger { entry }",
                            "type LedgerVirtual @materialized(if: false) { entry: String }",
                            Some(&modules),
                        )
                        .await
                })
            }
        })
        .await
        .unwrap();
    assert!(created.lens_id.is_some());
    assert_eq!(rows(&owner, "LedgerVirtual", "entry").await.len(), 1);
    assert_eq!(
        rows(&stranger, "LedgerVirtual", "entry").await,
        [] as [Value; 0]
    );

    let Readings { owner, repoint, .. } = readings("schema-change-migration-view-acp").await;
    copy_readings(owner.clone()).await.unwrap();
    let before_query = versions_of(&owner, "Readings").await[0]["Query"].clone();
    let refused = owner
        .transact_schema({
            let (repoint, modules) = (repoint.clone(), modules.clone());
            move |schema| {
                Box::pin(async move {
                    schema
                        .patch_collection_with_migration(&repoint, &modules)
                        .await
                })
            }
        })
        .await
        .unwrap_err();
    assert!(
        matches!(
            refused,
            SchemaChangeError::View(SchemaViewError::Refused(ref r))
                if r.view == "ReadingsCopy"
                    && r.collection == "Meter"
                    && r.refusal == SchemaViewRefusal::ProtectedSource
        ),
        "{refused:?}"
    );
    assert_eq!(
        versions_of(&owner, "Readings").await[0]["Query"],
        before_query
    );

    // A callback that catches `SchemaChangeError::View` and returns `Ok(())`
    // must still have its poisoned transaction discarded.
    let before_count = versions_of(&owner, "Readings").await.len();
    let swallowed = owner
        .transact_schema(move |schema| {
            Box::pin(async move {
                let err = schema
                    .patch_collection_with_migration(&repoint, &modules)
                    .await
                    .unwrap_err();
                assert!(matches!(err, SchemaChangeError::View(_)), "{err:?}");
                Ok::<(), SchemaChangeError>(())
            })
        })
        .await
        .unwrap_err();
    assert!(
        matches!(swallowed, SchemaChangeError::Poisoned),
        "{swallowed:?}"
    );
    assert_eq!(versions_of(&owner, "Readings").await.len(), before_count);
    assert_eq!(
        versions_of(&owner, "Readings").await[0]["Query"],
        before_query
    );
}
