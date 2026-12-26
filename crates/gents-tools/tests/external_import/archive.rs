use super::*;
use gents_protocol::document_query::{
    fields::{agent, agent_session},
    Query, Selection,
};
use gents_store::config_client::ConfigAccess;
use gents_store::identity::{GrantSet, KeyIdentity};
use gents_store::test_support::relationships::actor_in_txn;
use gents_tools::external_import::types::ExternalSource;

async fn sessions(access: &ConfigAccess) -> anyhow::Result<Vec<String>> {
    let query = Query::select(Selection::<agent_session::Doc>::doc_id()).render();
    let response = access
        .execute_with_variables(&query.document, &query.variables)
        .await?;
    let mut docs: Vec<_> = response["data"]["AgentSession"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["_docID"].as_str().unwrap().to_owned())
        .collect();
    docs.sort();
    Ok(docs)
}

async fn update(access: &ConfigAccess, doc: &str, input: Value) -> anyhow::Result<bool> {
    let mutation = format!(
        r#"mutation($input: AgentSessionMutationInputArg!) {{ update_AgentSession(docID: "{}", input: $input) {{ _docID }} }}"#,
        gents_store::graphql::escape_graphql_string(doc)
    );
    let response = access
        .transact_write("test.archive.update", |txn| {
            let mutation = mutation.as_str();
            let input = &input;
            Box::pin(async move {
                txn.execute_client_signed_update(
                    mutation,
                    &json!({"input":input}),
                    gents_protocol::schemas::AGENT_SESSION,
                )
                .await
            })
        })
        .await?;
    Ok(response["data"]["update_AgentSession"]
        .as_array()
        .is_some_and(|rows| rows.len() == 1))
}

async fn rename(access: &ConfigAccess, doc: &str, title: &str) -> anyhow::Result<bool> {
    update(
        access,
        doc,
        json!({"title":{"text": title, "source":"user"}}),
    )
    .await
}

#[nuclei::test]
async fn imported_archive_membership_controls_existing_and_future_imports() -> anyhow::Result<()> {
    assert!(!ImportOptions::default().share_with_archive_workers);
    let db = AgentHome::start("archive-membership").await;
    let owner = &db.home.user_access;
    let admin =
        ConfigAccess::local_as(db.node.clone(), identity::Did::new(db.node_identity.did())?);
    let scratch = tempfile::tempdir()?;
    let mut clients = Vec::new();
    for name in ["manager", "worker", "unrelated"] {
        let path = scratch.path().join(name);
        let key =
            nuclei::task::spawn_blocking(move || KeyIdentity::load_or_create(path, None)).await?;
        let did = identity::Did::new(key.did())?;
        GrantSet::AgentBaseline.grant(&admin, &did).await?;
        clients.push((db.client_access(&key), did));
    }
    let (manager, manager_did) = &clients[0];
    let (worker, worker_did) = &clients[1];
    let (unrelated, unrelated_did) = &clients[2];
    let query = Query::select(Selection::doc_id().field(agent::AGENT_DID)).render();
    let agents = owner
        .execute_with_variables(&query.document, &query.variables)
        .await?;
    let agent = agents["data"]["Agent"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["agent_did"] == db.agent_did())
        .unwrap()["_docID"]
        .as_str()
        .unwrap();
    let fixtures = build_fixture_homes();
    let target = ImportTarget {
        node_did: db.node_identity.did(),
        agent_did: db.agent_did(),
        requester_did: Some(db.home.user.did()),
    };
    let import = async |source, share_with_archive_workers| -> anyhow::Result<()> {
        let options = ImportOptions {
            sources: vec![source],
            share_with_archive_workers,
            include_env: false,
            ..Default::default()
        };
        let report = apply_import(owner, &target, &fixtures.roots, &options, None).await?;
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.sessions_imported, 1);
        Ok(())
    };
    import(ExternalSource::Claude, true).await?;
    let first = sessions(owner).await?;
    assert_eq!(first.len(), 1);
    assert!(sessions(worker).await?.is_empty());
    actor_in_txn(owner, "Agent", agent, "archive_manager", manager_did, false).await?;
    assert!(sessions(manager).await?.is_empty());
    for role in ["administrator", "archive_manager"] {
        assert!(
            actor_in_txn(manager, "Agent", agent, role, unrelated_did, false)
                .await
                .is_err()
        );
    }
    actor_in_txn(manager, "Agent", agent, "archive_worker", worker_did, false).await?;
    assert_eq!(sessions(worker).await?, first);
    assert!(rename(worker, &first[0], "Reviewed").await?);
    let observed = async || -> anyhow::Result<String> {
        use gents_protocol::document_query::Filter;
        let query = Query::select(Selection::doc_id().field(agent_session::TITLE))
            .filter(Filter::eq(agent_session::DOC_ID, first[0].as_str()))
            .render();
        let result = owner
            .execute_with_variables(&query.document, &query.variables)
            .await?;
        Ok(result["data"]["AgentSession"][0]["title"]["text"]
            .as_str()
            .unwrap()
            .to_owned())
    };
    assert_eq!(observed().await?, "Reviewed");
    assert!(update(owner, &first[0], json!({"closed_at": null})).await?);
    assert_eq!(sessions(worker).await?, first);
    assert!(actor_in_txn(
        worker,
        "Agent",
        agent,
        "archive_worker",
        unrelated_did,
        false
    )
    .await
    .is_err());
    import(ExternalSource::Codex, true).await?;
    let archived = sessions(owner).await?;
    assert_eq!(archived.len(), 2);
    import(ExternalSource::Agy, false).await?;
    let replay = ImportOptions {
        sources: vec![ExternalSource::Agy],
        include_env: false,
        share_with_archive_workers: true,
        force: true,
        ..Default::default()
    };
    let report = apply_import(owner, &target, &fixtures.roots, &replay, None).await?;
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let all = sessions(owner).await?;
    assert_eq!(all.len(), 3);
    use gents_lean_vocab::families::archive_membership_access as access;
    let private = all.iter().find(|doc| !archived.contains(doc)).unwrap();
    let cases = access::cases();
    for granted in [true, false] {
        if !granted {
            actor_in_txn(manager, "Agent", agent, "archive_worker", worker_did, true).await?;
        }
        for case in cases.iter().filter(|case| case.input.granted == granted) {
            let caller = match case.input.actor.as_str() {
                "manager" => manager,
                "worker" => worker,
                "unrelated" => unrelated,
                actor => panic!("unmodeled actor {actor}"),
            };
            let docs = sessions(caller).await?;
            let title = if granted {
                "Reviewed"
            } else {
                "After revocation"
            };
            let update = rename(caller, &first[0], title).await.unwrap_or(false);
            for doc in &archived {
                case.check(access::Output {
                    shared_read: docs.contains(doc),
                    private_read: docs.contains(private),
                    update,
                });
            }
        }
    }
    assert_eq!(sessions(owner).await?, all);
    assert_eq!(observed().await?, "Reviewed");
    actor_in_txn(
        manager,
        "Agent",
        agent,
        "archive_worker",
        manager_did,
        false,
    )
    .await?;
    actor_in_txn(owner, "Agent", agent, "archive_manager", manager_did, true).await?;
    assert_eq!(sessions(manager).await?, archived);
    actor_in_txn(owner, "Agent", agent, "archive_worker", manager_did, true).await?;
    assert!(sessions(manager).await?.is_empty());
    assert!(
        actor_in_txn(manager, "Agent", agent, "archive_worker", worker_did, false)
            .await
            .is_err()
    );
    db.node.shutdown().await?;
    Ok(())
}
