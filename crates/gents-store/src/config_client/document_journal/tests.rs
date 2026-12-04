use serde_json::json;

use super::{update_projection_ready, ConfigAccess};
use crate::test_support::TestStore;
use std::sync::atomic::{AtomicBool, Ordering};

#[test]
fn update_projection_requires_both_the_version_and_its_commit() {
    gents_lean_vocab::families::document_update_projection_ready::replay(|i| {
        update_projection_ready(i.document_visible, i.exact_commit)
    });
}

#[tokio::test]
async fn document_journals_page_creates_and_committed_update_versions() -> anyhow::Result<()> {
    let store = TestStore::start("document-journals", Default::default()).await;
    let access = ConfigAccess::local_as(store.node.clone(), store.node_identity.did().parse()?);
    access
        .add_collection("type JournalItem { name: String label: String }")
        .await?;

    let created = access
        .write(
            "test.document_journal.create",
            r#"mutation { create_JournalItem(input: {name: "created", label: "original"}) { _docID } }"#,
        )
        .await?;
    let doc_id = crate::graphql::created_doc_id(&created, "JournalItem")?;

    let update = "mutation($id: ID!, $input: JournalItemMutationInputArg!) {
        update_JournalItem(filter: {_docID: {_eq: $id}}, input: $input) { _docID }
    }";
    let reached_rollback = AtomicBool::new(false);
    let rolled_back: anyhow::Result<()> = access
        .transact_write("test.document_journal.rollback", |txn| {
            let variables = json!({"id": doc_id, "input": {"name": "rolled back"}});
            let reached_rollback = &reached_rollback;
            Box::pin(async move {
                txn.execute_with_variables(update, &variables).await?;
                assert_eq!(txn.document_updates("JournalItem", 0, 1).await?.head, 0);
                reached_rollback.store(true, Ordering::SeqCst);
                anyhow::bail!("abort the write")
            })
        })
        .await;
    assert!(rolled_back.is_err());
    assert!(reached_rollback.load(Ordering::SeqCst));
    assert_eq!(access.document_updates("JournalItem", 0, 1).await?.head, 0);

    for input in [
        json!({"name": "first update"}),
        json!({"name": "second update", "label": "changed"}),
    ] {
        let result: anyhow::Result<()> = access
            .transact_write("test.document_journal.commit", |txn| {
                let variables = json!({"id": doc_id, "input": input});
                Box::pin(async move {
                    txn.execute_with_variables(update, &variables).await?;
                    Ok(())
                })
            })
            .await;
        result?;
    }

    let arrivals = access.document_arrivals("JournalItem", 0, 1).await?;
    assert_eq!((arrivals.head, arrivals.next), (1, 1));
    assert_eq!(arrivals.entries.len(), 1);
    assert_eq!(arrivals.entries[0].doc_id, doc_id);

    let first = access.document_updates("JournalItem", 0, 1).await?;
    assert_eq!((first.head, first.next), (2, 1));
    let second: anyhow::Result<_> = access
        .transact_readonly("test.document_journal.read", |txn| {
            Box::pin(async move { Ok(txn.document_updates("JournalItem", first.next, 1).await?) })
        })
        .await;
    let second = second?;
    assert_eq!((second.head, second.next), (2, 2));

    for (index, (page, name, label, changed)) in [
        (first, "first update", "original", vec!["name"]),
        (second, "second update", "changed", vec!["label", "name"]),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(page.entries.len(), 1);
        let entry = &page.entries[0];
        assert_eq!(entry.arrival.cursor, index as u64 + 1);
        assert_eq!(entry.arrival.doc_id, doc_id);
        let filter = format!("{{name:{{_eq:\"{name}\"}}}}");
        let historical: anyhow::Result<_> = access
            .transact_readonly("test.document_journal.read_version", |txn| {
                let filter = &filter;
                Box::pin(async move {
                    Ok(txn
                        .document_update_version(
                            "JournalItem",
                            entry,
                            &["name", "label"],
                            Some(filter),
                        )
                        .await?)
                })
            })
            .await;
        let mut historical = historical?.expect("the exact version matches its own filter");
        assert_eq!(
            historical.document,
            json!({"_docID": doc_id, "name": name, "label": label})
        );
        historical.changed_fields.sort();
        assert_eq!(historical.changed_fields, changed);
    }

    Ok(())
}
