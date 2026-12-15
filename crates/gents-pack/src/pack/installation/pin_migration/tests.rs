use super::*;
use gents_lean_vocab::families::pack_pin_migration_stage as family;

#[test]
fn stage_replays_exact_previous_pin_selection() {
    family::replay::<Pin>(|case| move_pin(case.named, case.replacing, case.pin));
}

#[test]
fn pin_handoff_replays_the_model() {
    use gents_lean_vocab::families::pack_pin_migration_pin_handoff as family;
    family::replay::<PinOutcome>(|case| {
        pin_handoff(
            case.staged,
            case.pinned,
            case.before_matches,
            case.acp_permits,
        )
    });
}

#[test]
fn the_publication_decision_replays_the_model() {
    use gents_lean_vocab::families::pack_pin_migration_publication as family;
    family::replay::<Pin, Publication>(|case| {
        let pins: Vec<PinObservation> = case
            .pins
            .iter()
            .map(|observed| PinObservation {
                named: observed.named,
                replacing: observed.replacing,
                pin: observed.pin,
                before_matches: observed.before_matches,
                acp_permits: observed.acp_permits,
            })
            .collect();
        publication(case.admitted, &pins)
    });
}

#[nuclei::test]
async fn publication_replays_the_model_with_the_signed_tools_owner() -> anyhow::Result<()> {
    use gents_documents::test_support::{AdmitAllProfiles, SignedHome};
    use gents_lean_vocab::families::pack_pin_migration_publish as family;
    use gents_store::node_extension::Extensions;

    let home = SignedHome::start("pin-migration-publication", Extensions::none()).await;
    let owner = home.node_did();
    let reader_binding = home.provision_agent().await;
    let reader = home.resolve_agent(&reader_binding);
    let reader_did = reader.did().parse::<identity::Did>()?;
    let reader_access =
        ConfigAccess::local_managed_agent(home.node.clone(), reader_did.clone(), reader.as_ref())?;
    let node_query = {
        use gents_protocol::document_query::{fields::node, Filter, Query, Selection};
        Query::select(Selection::doc_id())
            .filter(Filter::eq(node::NODE_DID, owner))
            .render()
    };
    let node = home.user_access.read(&node_query).await?;
    let node_doc = node["data"]["Node"][0]["_docID"]
        .as_str()
        .expect("the fixture's published Node document");
    home.user_access
        .add_actor_relationship("Node", node_doc, "runtime_reader", &reader_did)
        .await?;
    let digest = |byte: char| format!("sha256:{}", byte.to_string().repeat(64));
    let old_digest = digest('1');
    let new_digest = digest('2');
    let different_digest = digest('5');
    let pack_plugins = |digests: [&str; 3]| {
        ["worker", "unpinned", "other_pin"]
            .into_iter()
            .zip(digests)
            .map(|(name, digest)| InstalledPackPlugin {
                name: name.into(),
                digest: digest.into(),
            })
            .collect()
    };
    let config = serde_json::from_value(serde_json::json!({}))?;
    let old = PackIdentity {
        installation_doc_id: None,
        agent_bindings: Default::default(),
        coordinate: "model/widget".into(),
        digest: digest('3'),
        version: "1.0.0".into(),
        collections: Vec::new(),
        plugins: pack_plugins([&old_digest, &digest('6'), &digest('7')]),
        dependencies: Vec::new(),
        explicit: true,
    };
    crate::pack::install_pack_documents(
        &home.user_access,
        owner,
        &old,
        &config,
        crate::pack::DriftPolicy::Refuse,
        &AdmitAllProfiles,
    )
    .await?;
    let next = PackIdentity {
        version: "2.0.0".into(),
        digest: digest('4'),
        plugins: pack_plugins([&new_digest, &digest('8'), &digest('9')]),
        ..old
    };
    let previous = home
        .user_access
        .transact_readonly("test.pin_migration.previous", |txn| {
            let coordinate = &next.coordinate;
            Box::pin(
                async move { PreviousInstallation::read_optional(txn, owner, coordinate).await },
            )
        })
        .await?
        .expect("the previous installation is recorded");
    home.user_access
        .add_actor_relationship("PackInstallation", &previous.doc_id, "reader", &reader_did)
        .await?;
    for (index, case) in family::cases().into_iter().enumerate() {
        let (tools, observed, publication) = async {
            let id = format!("model-tools-{index}");
            let mut tools = serde_json::from_value(serde_json::json!({
                "tools_id": id, "node_did": owner,
                "integrations": {"plugins": [
                    {"plugin": "model/worker", "digest": old_digest},
                    {"plugin": "model/unpinned"},
                    {"plugin": "model/other_pin", "digest": different_digest},
                    {"plugin": "unrelated/observer", "digest": old_digest},
                ]},
            }))?;
            let doc =
                gents_documents::write_tools_document(&home.user_access, &tools, &AdmitAllProfiles)
                    .await?;
            home.user_access
                .add_actor_relationship("Tools", &doc, "reader", &reader_did)
                .await?;
            let names = [id.clone()];
            let migration = prepare(
                &home.user_access,
                owner,
                &next,
                if case.input.staged { &names } else { &[] },
            )
            .await?;
            if !case.input.before_matches {
                tools.display_name = Some("concurrent edit".into());
                gents_documents::write_tools_document(&home.user_access, &tools, &AdmitAllProfiles)
                    .await?;
            }
            let signer = if case.input.acp_permits {
                &home.user_access
            } else {
                &reader_access
            };
            let result = signer
                .transact_signed_conflict_rebuild("test.pin_migration.publish", |txn| {
                    let (migration, next) = (migration.as_ref(), &next);
                    Box::pin(async move {
                        apply(migration, txn, owner, Some(next), &AdmitAllProfiles).await
                    })
                })
                .await;
            let (_, observed) = home
                .user_access
                .transact_readonly("test.pin_migration.read", |txn| {
                    let id = &id;
                    Box::pin(async move {
                        read_desired_state_record_in_txn(txn, Collection::Tools, owner, id)
                            .await?
                            .ok_or_else(|| anyhow::anyhow!("Tools {id} missing"))
                    })
                })
                .await?;
            Ok::<_, anyhow::Error>((tools, observed, result))
        }
        .await
        .unwrap_or_else(|error| panic!("signed test setup for case {index}: {error:#}"));
        let mut expected = tools;
        let reference = &mut expected
            .integrations
            .as_mut()
            .unwrap()
            .plugins
            .as_mut()
            .unwrap()[0];
        let actual: Tools = serde_json::from_value(observed).expect("observed Tools document");
        let actual_pin = actual
            .integrations
            .as_ref()
            .unwrap()
            .plugins
            .as_ref()
            .unwrap()[0]
            .digest
            .as_deref();
        let moved = actual_pin == Some(new_digest.as_str());
        case.check(moved);
        if case.input.staged {
            assert_eq!(publication.is_ok(), moved, "{publication:?}");
        }
        if moved {
            reference.digest = Some(new_digest.clone());
        }
        assert_eq!(actual, expected, "{index}");
    }
    home.node.shutdown().await?;
    Ok(())
}
