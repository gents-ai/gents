use gents_store::node_scope::ContextCalls as _;
use std::sync::Arc;

use super::*;
use crate::pack::InstalledVia;

const OWNER: &str = "did:key:zPackInstallOwner";

#[test]
fn pack_cleanup_observation_matches_model() {
    gents_lean_vocab::families::household_pack_cleanup_visible::replay(|input| {
        input
            .visible
            .iter()
            .all(|visible| require_owned_document_visible("Tools", "tool", *visible).is_ok())
    });
}

#[nuclei::test]
async fn foreign_pack_install_cannot_take_over_or_orphan_owned_documents() {
    for coordinate in ["other/demo", "acme/other"] {
        for label in ["Original", "Replacement"] {
            let access = access().await;
            install(
                &access,
                "1",
                &config(&[("shared", "Original")]),
                DriftPolicy::Refuse,
            )
            .await
            .unwrap();
            let before = access
                .execute("{ Tools { tools_id display_name tags } PackInstallation { coordinate digest documents } }")
                .await
                .unwrap();
            let mut foreign = identity("1");
            foreign.coordinate = coordinate.into();
            foreign.plugins.clear();
            let mut desired = config(&[("shared", label)]);
            desired.tools[0].tags = vec![format!("gents:pack:{coordinate}")];
            let result = super::super::install_pack_documents(
                &access,
                OWNER,
                &foreign,
                &desired,
                DriftPolicy::Refuse,
                &gents_inference::resolved::ProviderProfilePolicy,
            )
            .await;
            assert!(result.is_err(), "{coordinate}: {label}");
            let after = access
                .execute("{ Tools { tools_id display_name tags } PackInstallation { coordinate digest documents } }")
                .await
                .unwrap();
            assert_eq!(after, before, "{coordinate}: {label}");
            assert!(read_installed_pack(&access, OWNER, coordinate)
                .await
                .unwrap()
                .is_none());
            remove_pack(
                &access,
                OWNER,
                "acme/demo",
                DriftPolicy::Refuse,
                &gents_inference::resolved::ProviderProfilePolicy,
            )
            .await
            .unwrap();
            assert!(tools_ids(&access).await.is_empty());
        }
    }
}

#[test]
fn install_source_selection_matches_lean() {
    let raw = gents_lean_contract::run_prepared_generator(
        &gents_lean_contract::proofs_dir().unwrap(),
        "Proofs.Conformance.PackSourceSelection:olean",
        "Proofs/Conformance/PackSourceSelection.lean",
    )
    .unwrap();
    let cases: Vec<serde_json::Value> = serde_json::from_str(&raw).unwrap();
    assert_eq!(cases.len(), 12);
    let source = |value: &serde_json::Value| match value.as_str() {
        None => None,
        Some("installed") => Some(PackSource::Installed),
        Some("store") => Some(PackSource::Store),
        Some("registry") => Some(PackSource::Registry {
            namespace: "acme".into(),
            name: "demo".into(),
            version: "1.0.0".into(),
            artifact_digest: "a".repeat(64),
        }),
        _ => panic!("unexpected modeled source"),
    };
    for case in cases {
        assert_eq!(
            select_install_source(
                case["same_digest"].as_bool().unwrap(),
                source(&case["prior"]).as_ref(),
                source(&case["proposed"]).as_ref()
            ),
            source(&case["selected"]),
            "{case}"
        );
    }
}

#[test]
fn edited_pack_error_names_the_decision_on_both_surfaces() {
    let error = PackChangeError::Edited {
        coordinate: "acme/demo".into(),
        edited: vec!["Tools/t1".into()],
    }
    .to_string();
    assert!(error.contains("Tools/t1"));
    assert!(error.contains("`gents config pack install`"));
    assert!(error.contains("--overwrite"));
    assert!(error.contains("--keep"));
    assert!(error.contains("options.edited on the agent pack command"));
}

#[test]
fn pack_change_errors_keep_conflict_retry() {
    use gents_store::config_client::{
        classified_conflict_for_test, is_classified_transaction_conflict, TransactionFailure,
    };
    let other = || PackChangeError::Other(classified_conflict_for_test().into());
    let grant_other =
        || PackChangeError::Grant(GrantError::Other(classified_conflict_for_test().into()));
    let slots_other = || {
        let other = crate::pack::SlotBindingError::Other(classified_conflict_for_test().into());
        PackChangeError::Slots(other)
    };
    for error in [other(), grant_other(), slots_other()] {
        assert!(error.config_client_error().is_some(), "{error:#}");
        assert!(is_classified_transaction_conflict(&error.into_anyhow()));
    }
    assert!(
        is_classified_transaction_conflict(&anyhow::Error::from(other())),
        "Other sources its application error, so the conflict stays on the chain"
    );
    let edited = PackChangeError::Edited {
        coordinate: "acme/demo".into(),
        edited: vec!["Tools/t1".into()],
    };
    assert!(edited.config_client_error().is_none());
    let ungranted = PackChangeError::Grant(GrantError::Ungranted {
        plugin: "fetcher".into(),
        asks: "HTTP to api.example.com".into(),
    });
    assert!(ungranted.config_client_error().is_none());
    let unbound = PackChangeError::Slots(crate::pack::SlotBindingError::Unbound {
        pack: "web".into(),
        slots: vec!["web_researcher".into()],
        profiles: Vec::new(),
    });
    assert!(unbound.config_client_error().is_none());
}

#[test]
fn other_renders_as_its_anyhow_error() {
    use gents_protocol::error_chain::ErrorChain;
    let error = anyhow::anyhow!("root").context("ctx");
    let rendered = format!("{error:#}");
    let other = PackChangeError::Other(error);
    assert_eq!(format!("{other:#}"), rendered);
    let other = anyhow::Error::from(other);
    assert_eq!(other.to_string(), "ctx");
    assert_eq!(ErrorChain(other.as_ref()).to_string(), rendered);
}

async fn access() -> ConfigAccess {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .unwrap(),
    );
    gents_store::schema::ensure_runtime_schemas(node.as_ref())
        .await
        .unwrap();
    let access = node_access(&node);
    seed_pack_node(&access, OWNER).await.unwrap();
    access
}

fn node_access(node: &Arc<defra_node::Node>) -> ConfigAccess {
    ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(node.node_identity_did().expect("test node identity")).unwrap(),
    )
}

async fn seed_pack_node(access: &ConfigAccess, owner: &str) -> Result<()> {
    let response = access
        .write(
            "test.pack.node",
            &format!(
                "mutation {{ create_Node(input: {{node_did: \"{}\", enabled: true}}) {{_docID}} }}",
                gents_store::graphql::escape_graphql_string(owner),
            ),
        )
        .await?;
    gents_store::graphql::created_doc_id(&response, "Node")?;
    Ok(())
}

fn config(tools: &[(&str, &str)]) -> PackConfig {
    config_owned(OWNER, tools)
}

fn config_owned(owner: &str, tools: &[(&str, &str)]) -> PackConfig {
    serde_json::from_value(json!({
"tools": tools
            .iter()
            .map(|(id, name)| json!({"tools_id": id, "display_name": name, "node_did": owner, "tags": ["gents:pack:acme/demo"]}))
            .collect::<Vec<_>>(),
    }))
    .unwrap()
}

fn identity(version: &str) -> PackIdentity {
    PackIdentity {
        installation_doc_id: None,
        agent_bindings: BTreeMap::new(),
        coordinate: "acme/demo".into(),
        version: version.into(),
        digest: format!(
            "sha256:{}",
            version.repeat(64).chars().take(64).collect::<String>()
        ),
        collections: Vec::new(),
        plugins: vec![InstalledPackPlugin {
            name: "echo".into(),
            digest: format!("sha256:{}", "e".repeat(64)),
        }],
        dependencies: Vec::new(),
        explicit: true,
    }
}

async fn install(
    access: &ConfigAccess,
    version: &str,
    config: &PackConfig,
    policy: DriftPolicy,
) -> Result<InstallReport> {
    install_owned(access, OWNER, version, config, policy).await
}

async fn install_owned(
    access: &ConfigAccess,
    owner: &str,
    version: &str,
    config: &PackConfig,
    policy: DriftPolicy,
) -> Result<InstallReport> {
    let mut pack = identity(version);
    pack.plugins.clear();
    super::super::install_pack_documents(
        access,
        owner,
        &pack,
        config,
        policy,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
}

#[nuclei::test]
async fn installed_dependency_snapshot_retains_values_and_detects_concurrent_edits() {
    let access = access().await;
    install(
        &access,
        "1",
        &config(&[("tools-a", "original")]),
        DriftPolicy::Refuse,
    )
    .await
    .unwrap();
    let snapshot = access
        .transact_readonly("test.dependency.snapshot", |txn| {
            Box::pin(async move {
                dependency_snapshot_in_txn(txn, OWNER, "acme/demo", Some(&identity("1").digest))
                    .await
            })
        })
        .await
        .unwrap()
        .unwrap();
    let restored = snapshot.config().unwrap();
    assert_eq!(restored.tools.len(), 1);
    assert_eq!(restored.tools[0].display_name.as_deref(), Some("original"));

    edit_tools(&access, "tools-a", "changed").await;
    let changed = access
        .transact_readonly("test.dependency.snapshot_changed", |txn| {
            Box::pin(async move {
                dependency_snapshot_in_txn(txn, OWNER, "acme/demo", Some(&identity("1").digest))
                    .await
            })
        })
        .await
        .unwrap()
        .unwrap();
    assert_ne!(snapshot, changed);
    assert!(access
        .transact_readonly("test.dependency.snapshot_other_artifact", |txn| {
            Box::pin(async move {
                dependency_snapshot_in_txn(txn, OWNER, "acme/demo", Some(&identity("2").digest))
                    .await
            })
        })
        .await
        .unwrap()
        .is_none());
}

async fn edit_tools(access: &ConfigAccess, id: &str, name: &str) {
    edit_tools_owned(access, OWNER, id, name).await;
}

async fn edit_tools_owned(access: &ConfigAccess, owner: &str, id: &str, name: &str) {
    let edit = gents_documents::DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
        collection: Collection::Tools,
        add: json!({"tools_id": id, "display_name": name, "node_did": owner}),
        update: json!({"tools_id": id, "display_name": name, "node_did": owner}),
    }])
    .unwrap();
    access
        .transact_write("test.edit", |txn| {
            let edit = &edit;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    edit,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .unwrap();
}

async fn tools_ids(access: &ConfigAccess) -> Vec<String> {
    let response = access.execute("{ Tools { tools_id } }").await.unwrap();
    let mut ids: Vec<String> = response["data"]["Tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["tools_id"].as_str().unwrap().to_owned())
        .collect();
    ids.sort();
    ids
}

/// An existing document the pack did not install is adopted only as the pack
/// ships it; the drift policy decides one that differs.
#[nuclei::test]
async fn a_differing_existing_document_is_refused_kept_or_overwritten() {
    let access = access().await;
    edit_tools(&access, "shared", "Shared before the pack").await;
    let pack = config(&[("shared", "Shared")]);

    let refused = install(&access, "1", &pack, DriftPolicy::Refuse)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("Tools/shared") && refused.contains("different content"),
        "{refused}"
    );
    let record = access
        .execute("{ PackInstallation { _docID } }")
        .await
        .unwrap();
    assert_eq!(record["data"]["PackInstallation"], json!([]));

    let kept = install(&access, "1", &pack, DriftPolicy::Keep)
        .await
        .unwrap();
    assert_eq!(kept.kept, vec!["Tools/shared"]);
    assert!(kept.adopted.is_empty());
    let live = access.execute("{ Tools { display_name } }").await.unwrap();
    assert_eq!(
        live["data"]["Tools"][0]["display_name"],
        "Shared before the pack"
    );

    let overwritten = install(&access, "1", &pack, DriftPolicy::Overwrite)
        .await
        .unwrap();
    assert_eq!(overwritten.adopted, vec!["Tools/shared"]);
    let live = access.execute("{ Tools { display_name } }").await.unwrap();
    assert_eq!(live["data"]["Tools"][0]["display_name"], "Shared");
}

#[nuclei::test]
async fn install_then_remove_leaves_no_pack_documents_and_keeps_adopted_ones() {
    let access = access().await;
    edit_tools(&access, "shared", "Shared").await;

    let report = install(
        &access,
        "1",
        &config(&[("alpha", "Alpha"), ("shared", "Shared")]),
        DriftPolicy::Refuse,
    )
    .await
    .unwrap();
    assert_eq!(report.created, vec!["Tools/alpha"]);
    assert_eq!(report.adopted, vec!["Tools/shared"]);

    assert_eq!(
        list_installed_packs(&access, OWNER).await.unwrap(),
        vec![InstalledPack {
            coordinate: "acme/demo".into(),
            version: "1".into(),
            digest: identity("1").digest,
            source: None,
        }]
    );
    assert_eq!(
        read_installed_pack(&access, OWNER, "acme/demo")
            .await
            .unwrap(),
        Some(InstalledPack {
            coordinate: "acme/demo".into(),
            version: "1".into(),
            digest: identity("1").digest,
            source: None,
        })
    );
    assert_eq!(
        read_installed_pack(&access, OWNER, "acme/missing")
            .await
            .unwrap(),
        None,
        "an uninstalled coordinate resolves to nothing, not an error"
    );
    let removed = remove_pack(
        &access,
        OWNER,
        "acme/demo",
        DriftPolicy::Refuse,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
    .unwrap();
    assert_eq!(removed.documents.removed, vec!["Tools/alpha"]);
    assert_eq!(
        removed.documents.plugins,
        Vec::<InstalledPackPlugin>::new(),
        "this document-only fixture has no plugin retirement"
    );
    assert_eq!(
        tools_ids(&access).await,
        vec!["shared"],
        "an adopted document stays"
    );
    let record = access
        .execute("{ PackInstallation { _docID } }")
        .await
        .unwrap();
    assert_eq!(record["data"]["PackInstallation"], json!([]));
    assert_eq!(
        read_installed_pack(&access, OWNER, "acme/demo")
            .await
            .unwrap(),
        None,
        "removal leaves no installed record behind"
    );
    assert!(remove_pack(
        &access,
        OWNER,
        "acme/demo",
        DriftPolicy::Refuse,
        &gents_inference::resolved::ProviderProfilePolicy
    )
    .await
    .is_err());
}

/// A pack ships its voice profile as an ordinary configuration document: the
/// install stamps its origin tag and a removal takes it away.
#[nuclei::test]
async fn a_pack_installs_and_removes_the_voice_profile_it_ships() {
    let access = access().await;
    let manifest: crate::pack::PackManifest = serde_json::from_value(json!({
        "manifest_version": 1,
        "name": "demo",
        "namespace": "acme",
        "version": "1",
        "description": "Demo voice pack",
        "authors": ["Demo"],
        "assets": ["README.md", "pack_config.json"],
        "config": "pack_config.json",
    }))
    .unwrap();
    let authored = json!({
        "tools": [{"tools_id": "voice-tools", "display_name": "Voice tools"}],
        "voice_profiles": [{
            "voice_profile_id": "desk",
            "language": "en",
            "transcription": {"url": "http://127.0.0.1:8080/v1/audio/transcriptions", "model": "whisper-1"},
            "speech": {"url": "http://127.0.0.1:8081/v1/audio/speech", "model": "tts-1", "sample_rate": 24000},
            "dictionary_ids": ["gents-voice", "fred-voice"]
        }],
        "voice_dictionaries": [
            {
                "dictionary_id": "gents-voice",
                "say": {
                    "approval": "{question} Say yes or no.",
                    "approval_again": "Yes or no?",
                    "approved": "Okay.",
                    "denied": "Okay, I won't.",
                    "no_answer": "No answer.",
                    "more": "Want the rest?",
                    "note_cut_off": "[voice-note] cut off at {heard}",
                    "note_cut_off_early": "[voice-note] cut off early",
                    "note_voice": "[voice-note] spoken",
                    "note_glossary": "Names: {terms}."
                },
                "yes": ["yes"],
                "no": ["no"],
                "rest": ["the rest"],
                "phantoms": ["thank you"]
            },
            {
                "dictionary_id": "fred-voice",
                "say": {"approved": "Right."},
                "phantoms": [],
                "corrections": [{"pattern": r"\bherder\b", "replacement": "herdr"}],
                "glossary": [{"term": "sagax", "heard_as": ["Saga X"]}]
            }
        ]
    });
    let loaded = crate::pack::load_pack_config(
        &manifest,
        &crate::pack::PackInstallOptions {
            node_did: OWNER.into(),
        },
        &|_| Ok(serde_json::to_vec(&authored)?),
        &|_| None,
    )
    .unwrap();
    assert!(
        loaded.voice_profiles[0].tags.is_empty(),
        "authored profile starts without an origin tag"
    );
    let bound =
        crate::pack::bind_pack_install_config(&manifest, &loaded, &BTreeMap::new()).unwrap();

    let report = install(&access, "1", &bound, DriftPolicy::Refuse)
        .await
        .unwrap();
    assert_eq!(
        report.created,
        vec![
            "Tools/voice-tools",
            "VoiceProfile/desk",
            "VoiceDictionary/fred-voice",
            "VoiceDictionary/gents-voice"
        ]
    );
    let live = access
        .execute("{ VoiceProfile { voice_profile_id language dictionary_ids tags } }")
        .await
        .unwrap();
    assert_eq!(
        live["data"]["VoiceProfile"],
        json!([{
            "voice_profile_id": "desk",
            "language": "en",
            "dictionary_ids": ["gents-voice", "fred-voice"],
            "tags": ["gents:pack:acme/demo"]
        }])
    );
    let stored_dicts = access
        .read_view(&gents_documents::views::config::VoiceDictionaryList::new(
            OWNER,
        ))
        .await
        .unwrap();
    let ordered: Vec<_> = ["gents-voice", "fred-voice"]
        .into_iter()
        .map(|id| {
            stored_dicts
                .iter()
                .find(|row| row.document.dictionary_id == id)
                .map(|row| row.document.clone())
                .expect("installed dictionary must be readable")
        })
        .collect();
    let layered = gents_documents::VoiceScript::resolve(&ordered)
        .expect("the shipped dictionary_ids layer into one script");
    assert_eq!(
        layered.say.approved, "Right.",
        "the later dictionary wins per key"
    );
    assert_eq!(layered.yes, ["yes"], "an earlier list stays whole");
    assert!(
        layered.phantoms.is_empty(),
        "an explicit empty overlay list survives storage and clears inherited entries"
    );
    assert_eq!(layered.corrections.len(), 1, "corrections append");
    assert_eq!(
        layered.opening_note().unwrap(),
        "[voice-note] spoken Names: \"Saga X\" = sagax."
    );
    let live = access
        .execute("{ VoiceDictionary(filter: {dictionary_id: {_eq: \"fred-voice\"}}) { glossary } }")
        .await
        .unwrap();
    assert_eq!(
        live["data"]["VoiceDictionary"],
        json!([{"glossary": [{"term": "sagax", "heard_as": ["Saga X"]}]}]),
        "the glossary installs with its dictionary"
    );

    let removed = remove_pack(
        &access,
        OWNER,
        "acme/demo",
        DriftPolicy::Refuse,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
    .unwrap();
    assert_eq!(
        removed.documents.removed,
        vec![
            "Tools/voice-tools",
            "VoiceDictionary/fred-voice",
            "VoiceDictionary/gents-voice",
            "VoiceProfile/desk"
        ]
    );
    assert_eq!(
        access
            .execute("{ VoiceProfile { voice_profile_id } }")
            .await
            .unwrap()["data"]["VoiceProfile"],
        json!([])
    );
    assert_eq!(
        access
            .execute("{ VoiceDictionary { dictionary_id } }")
            .await
            .unwrap()["data"]["VoiceDictionary"],
        json!([])
    );
}

#[nuclei::test]
async fn an_edited_document_stops_an_upgrade_by_name() {
    let access = access().await;
    let v1 = config(&[("alpha", "Alpha"), ("beta", "Beta")]);
    install(&access, "1", &v1, DriftPolicy::Refuse)
        .await
        .unwrap();
    let again = install(&access, "1", &v1, DriftPolicy::Refuse)
        .await
        .unwrap();
    assert_eq!(again.replaced, vec!["Tools/alpha", "Tools/beta"]);

    edit_tools(&access, "alpha", "Alpha, edited by the operator").await;
    let v2 = config(&[("alpha", "Alpha 2"), ("beta", "Beta 2")]);
    let error = install(&access, "2", &v2, DriftPolicy::Refuse)
        .await
        .unwrap_err();
    let message = format!("{error:#}");
    assert!(message.contains("Tools/alpha"), "{message}");
    assert!(!message.contains("Tools/beta"), "{message}");

    let kept = install(&access, "2", &v2, DriftPolicy::Keep).await.unwrap();
    assert_eq!(kept.kept, vec!["Tools/alpha"]);
    assert_eq!(kept.replaced, vec!["Tools/beta"]);
    let alpha = access
        .execute(r#"{ Tools(filter: {tools_id: {_eq: "alpha"}}) { display_name } }"#)
        .await
        .unwrap();
    assert_eq!(
        alpha["data"]["Tools"][0]["display_name"],
        "Alpha, edited by the operator"
    );

    let overwritten = install(&access, "2", &v2, DriftPolicy::Overwrite)
        .await
        .unwrap();
    assert_eq!(overwritten.replaced, vec!["Tools/alpha", "Tools/beta"]);
}

#[nuclei::test]
async fn an_edited_document_is_a_typed_refusal_on_remove() {
    let access = access().await;
    install(
        &access,
        "1",
        &config(&[("alpha", "Alpha"), ("beta", "Beta")]),
        DriftPolicy::Refuse,
    )
    .await
    .unwrap();
    edit_tools(&access, "alpha", "Alpha, edited by the operator").await;

    let error = remove_pack(
        &access,
        OWNER,
        "acme/demo",
        DriftPolicy::Refuse,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
    .unwrap_err();
    let PackChangeError::Edited { coordinate, edited } = &error else {
        panic!("{error:#}")
    };
    assert_eq!(coordinate, "acme/demo");
    assert_eq!(edited, &["Tools/alpha"]);
}

#[nuclei::test]
async fn a_document_the_new_version_drops_is_removed_and_history_is_kept() {
    let access = access().await;
    install(
        &access,
        "1",
        &config(&[("alpha", "Alpha"), ("beta", "Beta")]),
        DriftPolicy::Refuse,
    )
    .await
    .unwrap();
    let report = install(
        &access,
        "2",
        &config(&[("alpha", "Alpha")]),
        DriftPolicy::Refuse,
    )
    .await
    .unwrap();
    assert_eq!(report.removed, vec!["Tools/beta"]);
    assert_eq!(tools_ids(&access).await, vec!["alpha"]);
    let record = access
        .execute("{ PackInstallation { version digest history } }")
        .await
        .unwrap();
    let row = &record["data"]["PackInstallation"][0];
    assert_eq!(row["version"], "2");
    assert_eq!(row["history"], json!([identity("1").digest]));
}

#[nuclei::test]
async fn plugin_store_notification_lost_commit_receipt_is_unconfirmed() {
    let home = tempfile::tempdir().unwrap();
    let (node, access) = dependency_fixture().await;
    let pack = identity("1");
    let (result, fired) =
        gents_store::config_client::ConfigApplyTxn::with_post_commit_receipt_loss_for_operation(
            Some("pack.record_plugin_store"),
            record_plugin_store_change(
                &access,
                OWNER,
                home.path(),
                &pack.coordinate,
                Some(&pack),
                &gents_inference::resolved::ProviderProfilePolicy,
            ),
        )
        .await;
    assert!(fired);
    assert!(
        matches!(&result, Err(PluginStoreChangeError::Unconfirmed(_))),
        "{result:?}"
    );
    let rows = access
        .execute("{PackInstallation {coordinate plugin_store}}")
        .await
        .unwrap();
    assert_eq!(
        rows["data"]["PackInstallation"][0]["coordinate"],
        pack.coordinate
    );
    assert_eq!(rows["data"]["PackInstallation"][0]["plugin_store"], true);
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn pin_rejection_after_unknown_commit_preserves_unconfirmed_outcome() {
    for unconfirmed in [false, true] {
        let result = classify_plugin_store_failure(
            PluginStoreChangeError::PinConflict("pin conflict".into()),
            unconfirmed,
        );
        assert_eq!(
            matches!(result, PluginStoreChangeError::Unconfirmed(_)),
            unconfirmed
        );
    }
}

#[nuclei::test]
async fn a_plugin_store_record_is_not_a_pack_install() {
    let access = access().await;
    let home = tempfile::tempdir().unwrap();
    record_plugin_store_change(
        &access,
        OWNER,
        home.path(),
        "acme/demo",
        Some(&identity("1")),
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
    .unwrap();
    installation_doc_id(&access).await;
    assert!(list_installed_packs(&access, OWNER)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        read_installed_pack(&access, OWNER, "acme/demo")
            .await
            .unwrap(),
        None
    );
    let refused = remove_pack(
        &access,
        OWNER,
        "acme/demo",
        DriftPolicy::Refuse,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
    .unwrap_err();
    assert!(
        format!("{refused:#}").contains("gents config pack plugin remove"),
        "{refused:#}"
    );

    let before = access
        .execute("{ PackInstallation { _docID installed_at } }")
        .await
        .unwrap();
    record_plugin_store_change(
        &access,
        OWNER,
        home.path(),
        "acme/demo",
        None,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
    .unwrap();
    let rows = access
        .execute("{ PackInstallation { _docID installed_at } }")
        .await
        .unwrap();
    assert_eq!(
        rows["data"]["PackInstallation"][0]["_docID"],
        before["data"]["PackInstallation"][0]["_docID"]
    );
    assert_ne!(
        rows["data"]["PackInstallation"][0]["installed_at"],
        before["data"]["PackInstallation"][0]["installed_at"]
    );
}

#[nuclei::test]
async fn plugin_store_notices_match_the_lean_record_model() {
    use gents_lean_vocab::families::plugin_store_notice_record as notice_family;
    for case in gents_lean_vocab::families::plugin_store_notice_record::cases::<String>() {
        let access = access().await;
        let home = tempfile::tempdir().unwrap();
        match case.input.prior.as_str() {
            "absent" => {}
            "pack" => {
                install(&access, "1", &config(&[]), DriftPolicy::Refuse)
                    .await
                    .unwrap();
            }
            other => panic!("unbuildable prior record {other}"),
        }
        if case.input.retired {
            super::super::record_plugin_retirement_as(
                &access,
                OWNER,
                None,
                home.path(),
                "acme/demo",
                &gents_inference::resolved::ProviderProfilePolicy,
            )
            .await
            .unwrap();
        } else {
            record_plugin_store_change(
                &access,
                OWNER,
                home.path(),
                "acme/demo",
                None,
                &gents_inference::resolved::ProviderProfilePolicy,
            )
            .await
            .unwrap();
        }
        let rows = access
            .execute("{ PackInstallation { _docID } }")
            .await
            .unwrap();
        let recorded = !rows["data"]["PackInstallation"]
            .as_array()
            .unwrap()
            .is_empty();
        let installed = list_installed_packs(&access, OWNER).await.unwrap();
        assert!(installed.len() <= 1, "{installed:?}");
        let listed = installed.iter().any(|pack| pack.coordinate == "acme/demo");
        let removed = remove_pack(
            &access,
            OWNER,
            "acme/demo",
            DriftPolicy::Refuse,
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await
        .is_ok();
        case.check(notice_family::Output {
            recorded,
            listed,
            removed,
        });
    }
}

async fn create_raw_tools(access: &ConfigAccess, id: &str) {
    let response = access
        .transact_write("test.create_raw_tools", |txn| {
            Box::pin(async move {
                txn.execute(&format!(
                    r#"mutation {{ create_Tools(input: {{ tools_id: "{id}", display_name: "Leftover", node_did: "{OWNER}" }}) {{ _docID }} }}"#
                ))
                .await
            })
        })
        .await
        .unwrap();
    assert!(
        response.get("errors").is_none_or(Value::is_null),
        "{response}"
    );
}

fn recorded_entry(collection: &str, id: &str) -> Value {
    json!({"collection": collection, "id": id, "digest": "sha256:stale", "created": true})
}

async fn record_with_unmanaged_entries(access: &ConfigAccess) {
    create_raw_tools(access, "pkg-leftover").await;
    let doc_id = installation_doc_id(access).await;
    let current = access
        .execute("{ PackInstallation { documents } }")
        .await
        .unwrap();
    let mut documents: Vec<Value> =
        serde_json::from_value(current["data"]["PackInstallation"][0]["documents"].clone())
            .unwrap();
    documents.push(recorded_entry("Tools", "pkg-leftover"));
    documents.push(recorded_entry("RetiredFixture", "old"));
    corrupt_installation_field(access, &doc_id, "documents", json!(documents)).await;
}

#[nuclei::test]
async fn remove_tolerates_unmanaged_collections() {
    let access = access().await;
    install(&access, "1", &config(&[("t1", "T1")]), DriftPolicy::Refuse)
        .await
        .unwrap();
    record_with_unmanaged_entries(&access).await;

    let report = remove_pack(
        &access,
        OWNER,
        "acme/demo",
        DriftPolicy::Refuse,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
    .unwrap();
    assert!(report
        .documents
        .removed
        .contains(&"Tools/pkg-leftover".to_owned()));
    assert_eq!(report.retained.len(), 1);
    assert_eq!(report.retained[0].item, "RetiredFixture old");
    assert_eq!(
        report.retained[0].reason,
        "collection is no longer managed; the document stays dormant"
    );
    assert!(tools_ids(&access).await.is_empty());
    let record = access
        .execute("{ PackInstallation { _docID } }")
        .await
        .unwrap();
    assert_eq!(record["data"]["PackInstallation"], json!([]));
}

#[nuclei::test]
async fn update_over_unmanaged_record() {
    let access = access().await;
    install(&access, "1", &config(&[("t1", "T1")]), DriftPolicy::Refuse)
        .await
        .unwrap();
    record_with_unmanaged_entries(&access).await;

    install(&access, "2", &config(&[("t1", "T1")]), DriftPolicy::Refuse)
        .await
        .unwrap();
    assert_eq!(tools_ids(&access).await, vec!["t1"]);
    let record = access
        .execute("{ PackInstallation { documents } }")
        .await
        .unwrap();
    let documents = record["data"]["PackInstallation"][0]["documents"].to_string();
    assert!(!documents.contains("RetiredFixture"), "{documents}");
    assert!(!documents.contains("pkg-leftover"), "{documents}");
}

#[nuclei::test]
async fn installed_pack_documents_skips_unmanaged_collections() {
    let access = access().await;
    install(&access, "1", &config(&[("t1", "T1")]), DriftPolicy::Refuse)
        .await
        .unwrap();
    let doc_id = installation_doc_id(&access).await;
    corrupt_installation_field(
        &access,
        &doc_id,
        "documents",
        json!([
            recorded_entry("RetiredFixture", "old"),
            recorded_entry("Trigger", "trig"),
        ]),
    )
    .await;

    assert_eq!(
        installed_pack_documents(&access, OWNER, "acme/demo")
            .await
            .unwrap(),
        vec![(Collection::Trigger, "trig".to_owned())]
    );
}

async fn installation_doc_id(access: &ConfigAccess) -> String {
    access
        .execute("{ PackInstallation { _docID } }")
        .await
        .unwrap()["data"]["PackInstallation"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn corrupt_installation_field(
    access: &ConfigAccess,
    doc_id: &str,
    field: &str,
    value: Value,
) {
    let mut input = serde_json::Map::new();
    input.insert(field.to_owned(), value);
    let variables = json!({ "input": Value::Object(input) });
    let document = format!(
        r#"mutation($input: {RECORD}MutationInputArg!) {{ update_{RECORD}(docID: "{}", input: $input) {{ _docID }} }}"#,
        doc_id
    );
    let signed = matches!(access, ConfigAccess::Graphql(_));
    let response = access
        .transact_write("test.corrupt_installation_field", |txn| {
            let document = &document;
            let variables = &variables;
            Box::pin(async move {
                if signed {
                    txn.execute_client_signed_update(
                        document,
                        variables,
                        gents_protocol::schemas::PACK_INSTALLATION,
                    )
                    .await
                } else {
                    txn.execute_with_variables(document, variables).await
                }
            })
        })
        .await
        .unwrap();
    assert!(
        response.get("errors").is_none_or(Value::is_null),
        "{response}"
    );
}

#[nuclei::test]
async fn a_malformed_plugins_field_fails_loudly_instead_of_reading_as_empty() {
    let access = access().await;
    install(
        &access,
        "1",
        &config(&[("alpha", "Alpha")]),
        DriftPolicy::Refuse,
    )
    .await
    .unwrap();
    let doc_id = installation_doc_id(&access).await;
    corrupt_installation_field(&access, &doc_id, "plugins", json!({"not": "an array"})).await;

    let error = install(
        &access,
        "2",
        &config(&[("alpha", "Alpha 2")]),
        DriftPolicy::Refuse,
    )
    .await
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("malformed plugins field"),
        "{error:#}"
    );
}

#[nuclei::test]
async fn list_installed_packs_fails_loudly_on_a_malformed_record() {
    let access = access().await;
    install(
        &access,
        "1",
        &config(&[("alpha", "Alpha")]),
        DriftPolicy::Refuse,
    )
    .await
    .unwrap();
    let doc_id = installation_doc_id(&access).await;
    corrupt_installation_field(&access, &doc_id, "version", Value::Null).await;

    let error = list_installed_packs(&access, OWNER).await.unwrap_err();
    assert!(
        format!("{error:#}").contains("malformed version field"),
        "{error:#}"
    );
}

#[nuclei::test]
async fn read_installed_pack_fails_loudly_on_a_malformed_record() {
    let access = access().await;
    install(
        &access,
        "1",
        &config(&[("alpha", "Alpha")]),
        DriftPolicy::Refuse,
    )
    .await
    .unwrap();
    let doc_id = installation_doc_id(&access).await;
    corrupt_installation_field(&access, &doc_id, "digest", Value::Null).await;

    let error = read_installed_pack(&access, OWNER, "acme/demo")
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("malformed digest field"),
        "{error:#}"
    );
}

#[nuclei::test]
async fn read_installed_pack_fails_loudly_on_more_than_one_record() {
    use gents_store::identity::NodeIdentity as _;
    let home = tempfile::tempdir().unwrap();
    let runtime =
        gents_store::identity::KeyIdentity::load_or_create(home.path().join("node"), None).unwrap();
    let user =
        gents_store::identity::KeyIdentity::load_or_create(home.path().join("user"), None).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let node = Arc::new(
        defra_node::Node::builder()
            .with_node_identity_did(runtime.did())
            .with_node_acp_owner(runtime.did().to_owned())
            .with_http(defra_node::HttpConfig::with_listener(listener).unwrap())
            .build()
            .await
            .unwrap(),
    );
    let context =
        defra_core::RequestContext::default().with_identity(Some(runtime.did().to_owned()));
    node.add_dac_policy_with_counter_as(
        &context,
        gents_protocol::schemas::AGENT_OWNERSHIP_POLICY,
        0,
    )
    .await
    .unwrap();
    node.add_collection(
        &gents_protocol::schemas::HomePolicyIds::node_store().render(gents_protocol::schemas::NODE),
    )
    .await
    .unwrap();
    let schema = gents_protocol::schemas::HomePolicyIds::node_store()
        .render(gents_protocol::schemas::PACK_INSTALLATION)
        .replace(
            r#"@index(fields: ["node_did", "coordinate"], unique: true)"#,
            "",
        );
    node.add_collection(&gents_protocol::schemas::HomePolicyIds::node_store().render(&schema))
        .await
        .unwrap();
    let runtime_access =
        ConfigAccess::local_as(node.clone(), identity::Did::new(runtime.did()).unwrap());
    let user_did = identity::Did::new(user.did()).unwrap();
    for permission in [
        acp::nac::NodePermission::CollectionGet,
        acp::nac::NodePermission::DocumentRead,
        acp::nac::NodePermission::DocumentUpdate,
        acp::nac::NodePermission::DocumentDelete,
        acp::nac::NodePermission::DacRelationAdd,
        acp::nac::NodePermission::DacRelationDelete,
    ] {
        runtime_access
            .grant_node_permission(&user_did, permission)
            .await
            .unwrap();
    }
    let access = ConfigAccess::Graphql(
        gents_store::config_client::GraphqlEndpoint::as_principal(
            format!("http://{address}/api/v0/graphql"),
            user.did(),
        )
        .with_client_signing_capability(user.client_signing_capability().unwrap())
        .unwrap()
        .with_client_signed_agent_creates(),
    );
    let input = json!({"node_did":runtime.did()});
    access
        .transact_write("test.duplicate_installation.node", |txn| {
            let input = &input;
            Box::pin(async move {
                txn.execute_client_signed_create(
                    "mutation($input: NodeMutationInputArg!) {create_Node(input:$input){_docID}}",
                    &json!({"input":input}),
                    gents_protocol::schemas::NODE,
                )
                .await
                .map(|_| ())
            })
        })
        .await
        .unwrap();
    for digest_seed in ["1", "2"] {
        let input = json!({"node_did": runtime.did(), "coordinate":"acme/duplicated",
            "version":"1", "digest":format!("sha256:{}", digest_seed.repeat(64))});
        access.transact_write("test.duplicate_installation", |txn| {
            let input = &input;
            let schema = &schema;
            Box::pin(async move {
                txn.execute_client_signed_create(
                    "mutation($input: PackInstallationMutationInputArg!) {create_PackInstallation(input:$input){_docID}}",
                    &json!({"input":input}), schema).await.map(|_| ())
            })
        }).await.unwrap();
    }
    let error = read_installed_pack(&access, runtime.did(), "acme/duplicated")
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("has more than one installation record"),
        "{error:#}"
    );
    node.shutdown().await.expect("node shutdown");
}

/// The concurrent write changes `installed_at`, a field of the installation
/// record the removal reads and deletes but never selects, so the rebuilt
/// attempt plans the same removal the conflicted one did.
#[nuclei::test]
async fn signed_removal_rebuilds_after_a_concurrent_installation_record_write() {
    use gents_store::config_client::ConfigApplyTxn;
    use gents_store::identity::NodeIdentity;

    let (_directory, root, node, access) = crate::pack::agent_bindings::tests::fixture().await;
    let owner = root.did();
    install_owned(
        &access,
        owner,
        "1",
        &config_owned(owner, &[("alpha", "Alpha")]),
        DriftPolicy::Refuse,
    )
    .await
    .unwrap();
    assert_eq!(tools_ids(&access).await, vec!["alpha"]);
    let doc_id = installation_doc_id(&access).await;

    let (removed, paused) = ConfigApplyTxn::with_concurrent_write_before_commit(
        remove_pack(
            &access,
            owner,
            "acme/demo",
            DriftPolicy::Refuse,
            &gents_inference::resolved::ProviderProfilePolicy,
        ),
        corrupt_installation_field(
            &access,
            &doc_id,
            "installed_at",
            json!("2000-01-01T00:00:00Z"),
        ),
    )
    .await;
    let removed = removed.unwrap();

    assert!(paused, "the removal never reached its first mutation");
    assert_eq!(removed.documents.removed, vec!["Tools/alpha"]);
    assert_eq!(tools_ids(&access).await, Vec::<String>::new());
    let record = access
        .execute("{ PackInstallation { _docID } }")
        .await
        .unwrap();
    assert_eq!(record["data"]["PackInstallation"], json!([]));
    assert_eq!(
        read_installed_pack(&access, owner, "acme/demo")
            .await
            .unwrap(),
        None
    );
    node.shutdown().await.expect("node shutdown");
}

async fn dependency_fixture() -> (Arc<defra_node::Node>, ConfigAccess) {
    use gents_store::identity::NodeIdentity as _;

    let directory = tempfile::tempdir().unwrap();
    let runtime = gents_store::identity::KeyIdentity::load_or_create(
        directory.path().join("runtime.key"),
        None,
    )
    .unwrap();
    let node = Arc::new(
        defra_node::Node::builder()
            .with_node_identity_did(runtime.did())
            .build()
            .await
            .unwrap(),
    );
    gents_store::schema::ensure_runtime_schemas(&node)
        .await
        .unwrap();
    seed_pack_node(&node_access(&node), OWNER).await.unwrap();
    for profile in ["claude", "glm", "grok"] {
        let binding = gents_store::identity::provision_agent_identity(&runtime).unwrap();
        gents_inference::test_support::install_test_agent_binding(&node, OWNER, profile, &binding)
            .await;
    }
    let access = node_access(&node);
    (node, access)
}

/// Installs `dependee_fixture` through the authored slot and graph owners.
async fn install_dependee(
    access: &ConfigAccess,
    node: &Arc<defra_node::Node>,
    runtime: &gents_store::identity::KeyIdentity,
    explicit: bool,
) {
    use gents_store::identity::NodeIdentity as _;
    let (_guard, dir) = crate::test_support::fixture_pack_copy("dependee_fixture", &json!({}));
    let (bytes, _) = crate::pack::archive::pack_dir(&dir).unwrap();
    let archive = crate::pack::archive::PackArchive::from_bytes(&bytes).unwrap();
    let local = ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(access.actor_did().unwrap()).unwrap(),
    );
    let requested = BTreeMap::from([("worker".to_owned(), "profile".to_owned())]);
    let prepared = super::super::prepare_document_pack_archive_with_runtime(
        &crate::pack::InstallTarget {
            access: &local,
            owner: runtime.did(),
            plugin_home: None,
        },
        &archive,
        &crate::pack::PackGraphInputs {
            dependencies: &[],
            requested: &requested,
            environment: &|_| None,
            overrides: &Default::default(),
        },
        runtime,
    )
    .await
    .unwrap();
    super::super::install_prepared_document_graph(
        &crate::pack::InstallTarget {
            access,
            owner: runtime.did(),
            plugin_home: None,
        },
        &archive,
        &prepared,
        crate::pack::DocumentGraphPolicy {
            drift: DriftPolicy::Refuse,
            profiles: &gents_inference::resolved::ProviderProfilePolicy,
        },
        false,
        explicit,
    )
    .await
    .unwrap();
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum ClaimAction {
    Install,
    Remove,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum ClaimOutcome {
    Done,
    Refused,
}

#[nuclei::test]
async fn dependency_claims_conform_to_the_model() {
    use gents_lean_vocab::families::pack_dependency_claims as family;

    let coordinate = |pack: &str| format!("acme/{pack}");
    let named = |coordinate: &str| {
        coordinate
            .strip_prefix("acme/")
            .expect("a modelled pack")
            .to_owned()
    };
    for case in family::cases::<ClaimAction, ClaimOutcome>() {
        let (_directory, runtime, _node, access) =
            super::super::agent_bindings::tests::fixture().await;
        let owner = gents_store::identity::NodeIdentity::did(&runtime);
        let mut outcomes = Vec::new();
        for step in &case.input.steps {
            let done = match step.action {
                ClaimAction::Install => {
                    let pack = PackIdentity {
                        installation_doc_id: None,
                        agent_bindings: BTreeMap::new(),
                        coordinate: coordinate(&step.pack),
                        version: "1".into(),
                        digest: format!("sha256:{}", "d".repeat(64)),
                        collections: Vec::new(),
                        plugins: vec![],
                        dependencies: step
                            .dependencies
                            .iter()
                            .map(|pack| coordinate(pack))
                            .collect(),
                        explicit: step.explicit,
                    };
                    let config: PackConfig = serde_json::from_value(json!({
                    "tools": [{
                            "tools_id": step.pack, "display_name": step.pack, "node_did": owner,
                            "tags": [format!("gents:pack:{}", pack.coordinate)]
                        }],
                    }))
                    .unwrap();
                    super::super::install_pack_documents(
                        &access,
                        owner,
                        &pack,
                        &config,
                        DriftPolicy::Refuse,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                    .is_ok()
                }
                ClaimAction::Remove => remove_pack(
                    &access,
                    owner,
                    &coordinate(&step.pack),
                    DriftPolicy::Refuse,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
                .is_ok(),
            };
            outcomes.push(if done {
                ClaimOutcome::Done
            } else {
                ClaimOutcome::Refused
            });
        }
        let rows = access
            .execute("{ PackInstallation { coordinate explicit required_by } }")
            .await
            .unwrap();
        let mut installations: Vec<family::Installation> = rows["data"]["PackInstallation"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| family::Installation {
                coordinate: named(row["coordinate"].as_str().unwrap()),
                explicit: row["explicit"].as_bool().unwrap(),
                required_by: row["required_by"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|dependent| named(dependent.as_str().unwrap()))
                    .collect(),
            })
            .collect();
        installations.sort_by(|a, b| a.coordinate.cmp(&b.coordinate));
        case.check(family::ClaimResult {
            outcomes,
            documents: tools_ids(&access).await,
            installations,
        });
    }
}

fn demo_identity(dependencies: Vec<String>) -> PackIdentity {
    PackIdentity {
        installation_doc_id: None,
        agent_bindings: BTreeMap::new(),
        coordinate: "acme/demo".into(),
        version: "1".into(),
        digest: format!("sha256:{}", "d".repeat(64)),
        collections: Vec::new(),
        plugins: vec![],
        dependencies,
        explicit: true,
    }
}

#[nuclei::test]
async fn an_upgrade_retires_the_unselected_plugin_of_a_dependency_it_drops() {
    let (_directory, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
    let owner = gents_store::identity::NodeIdentity::did(&runtime);
    install_dependee(&access, &node, &runtime, false).await;
    let dependency_doc = installation_doc_id(&access).await;
    corrupt_installation_field(
        &access,
        &dependency_doc,
        "plugins",
        json!([
            {"name":"echo", "digest":format!("sha256:{}", "e".repeat(64))}
        ]),
    )
    .await;
    super::super::install_pack_documents(
        &access,
        owner,
        &demo_identity(vec!["fixture/dependee_fixture".into()]),
        &config_owned(owner, &[("alpha", "Alpha")]),
        DriftPolicy::Refuse,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
    .unwrap();
    super::super::install_pack_documents(
        &access,
        owner,
        &demo_identity(vec![]),
        &config_owned(owner, &[("alpha", "Changed")]),
        DriftPolicy::Refuse,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
    .unwrap();
    let after = access
        .execute("{ PackInstallation { coordinate } }")
        .await
        .unwrap();
    assert!(
        after["data"]["PackInstallation"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["coordinate"] != "fixture/dependee_fixture"),
        "{after}"
    );
}

#[nuclei::test]
async fn an_upgrade_that_drops_a_documents_dependency_releases_it() {
    let (_directory, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
    let owner = gents_store::identity::NodeIdentity::did(&runtime);
    let (_guards, dependee, dependent) = documents_dependency_pair(false, false);
    install_dependent_with_dependee(&access, &node, &runtime, &dependee, &dependent, None).await;
    let agents = access.execute("{ Agent { agent_did } }").await.unwrap();
    let before = agents["data"]["Agent"].as_array().unwrap().len();
    let (prior, dependency) = access
        .transact_readonly("test.pack.previous_bindings", |txn| {
            Box::pin(async move {
                Ok::<_, anyhow::Error>((
                    read_record(txn, owner, "fixture/dependent_fixture").await?,
                    read_record(txn, owner, "fixture/dependee_fixture").await?,
                ))
            })
        })
        .await
        .unwrap();
    let dependency_agent = dependency.agent_bindings["fixture-dependee"]
        .agent_did
        .clone();
    assert!(agents["data"]["Agent"]
        .as_array()
        .unwrap()
        .iter()
        .any(|agent| agent["agent_did"] == dependency_agent));

    super::super::install_pack_documents(
        &access,
        owner,
        &PackIdentity {
            installation_doc_id: prior.doc_id,
            agent_bindings: prior.agent_bindings,
            coordinate: "fixture/dependent_fixture".into(),
            version: "2".into(),
            digest: format!("sha256:{}", "2".repeat(64)),
            collections: Vec::new(),
            plugins: vec![],
            dependencies: vec![],
            explicit: true,
        },
        &config_owned(owner, &[("alpha", "Alpha")]),
        DriftPolicy::Refuse,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
    .unwrap();

    let rows = access
        .execute("{ PackInstallation { coordinate } }")
        .await
        .unwrap();
    let rows = rows["data"]["PackInstallation"].as_array().unwrap();
    assert!(
        !rows
            .iter()
            .any(|row| row["coordinate"] == "fixture/dependee_fixture"),
        "the dropped documents dependency is released outright: {rows:?}"
    );
    let agents = access.execute("{ Agent { agent_did } }").await.unwrap();
    assert!(
        agents["data"]["Agent"].as_array().unwrap().len() < before,
        "the released dependency's own documents are removed: {agents}"
    );
    assert!(agents["data"]["Agent"]
        .as_array()
        .unwrap()
        .iter()
        .all(|agent| agent["agent_did"] != dependency_agent));
}

#[nuclei::test]
async fn installing_a_pack_keeps_the_users_default_behavior() {
    let (_directory, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
    let owner = gents_store::identity::NodeIdentity::did(&runtime);
    let binding = gents_store::identity::provision_agent_identity(&runtime).unwrap();
    let home = |collection, value: Value| DesiredStateApplyDocument {
        collection,
        add: value.clone(),
        update: value,
    };
    let seed = gents_documents::DesiredStateApplyPlan::new(vec![
        home(
            Collection::Agent,
            json!({"node_did":owner,"agent_did":binding.agent_did,"creation_nonce":binding.creation_nonce,"inference_profile_id":"profile"}),
        ),
        home(Collection::Node, json!({"node_did":owner})),
        home(
            Collection::DefaultAgentSelection,
            json!({"node_did":owner,"default_agent_did":binding.agent_did}),
        ),
    ])
    .unwrap();
    access
        .transact_write("test.seed", |txn| {
            let seed = &seed;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    seed,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .unwrap();

    let manifest: crate::pack::PackManifest = serde_json::from_value(json!({
        "manifest_version":1,"name":"demo","version":"1","description":"Demo",
    "authors":["Demo"],
        "assets":["README.md","pack_config.json"],"config":"pack_config.json",
    }))
    .unwrap();
    let authored = json!({
    "tools": [{"tools_id":"pack-tools","display_name":"Pack tools"}],
    });
    let pack = crate::pack::load_pack_config(
        &manifest,
        &crate::pack::PackInstallOptions {
            node_did: owner.into(),
        },
        &|_| Ok(serde_json::to_vec(&authored)?),
        &|_| None,
    )
    .unwrap();
    install_owned(&access, owner, "1", &pack, DriftPolicy::Refuse)
        .await
        .unwrap();

    let principal = access
        .execute("{ DefaultAgentSelection { default_agent_did } }")
        .await
        .unwrap();
    assert_eq!(
        principal["data"]["DefaultAgentSelection"],
        json!([{"default_agent_did": binding.agent_did}])
    );
    assert_eq!(tools_ids(&access).await, ["pack-tools"]);
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn a_delayed_plugin_notification_projects_the_current_home_pin() {
    let (_directory, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
    let owner = gents_store::identity::NodeIdentity::did(&runtime);
    let home = tempfile::tempdir().unwrap();
    let current = identity("2");
    super::super::write_home_install(
        home.path(),
        &super::super::HomePackInstall {
            coordinate: current.coordinate.clone(),
            version: current.version.clone(),
            digest: current.digest.clone(),
            has_documents: false,
            assets: "packs/.materialized/acme/demo/current".into(),
            dependency_assets: Vec::new(),
            plugins: current.plugins.clone(),
            installed_at: "2026-01-01T00:00:00Z".into(),
            installed_via: None,
            source: None,
            source_history: Vec::new(),
            created_collections: Vec::new(),
            pack_identity: Default::default(),
        },
    )
    .unwrap();
    record_plugin_store_change(
        &access,
        owner,
        home.path(),
        "acme/demo",
        Some(&identity("1")),
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
    .unwrap();
    let response = access
        .execute("{ PackInstallation { version digest } }")
        .await
        .unwrap();
    assert_eq!(
        response["data"]["PackInstallation"][0]["version"],
        current.version
    );
    assert_eq!(
        response["data"]["PackInstallation"][0]["digest"],
        current.digest
    );
    let record_id = access
        .execute("{ PackInstallation { _docID } }")
        .await
        .unwrap()["data"]["PackInstallation"][0]["_docID"]
        .clone();
    super::super::forget_home_install(home.path(), "acme/demo").unwrap();
    record_plugin_store_change(
        &access,
        owner,
        home.path(),
        "acme/demo",
        None,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
    .unwrap();
    let response = access
        .execute("{ PackInstallation { _docID } }")
        .await
        .unwrap();
    assert_eq!(response["data"]["PackInstallation"][0]["_docID"], record_id);
    node.shutdown().await.expect("node shutdown");
}

const NOTE_SDL: &str = "type FixtureNote @index(fields: [\"text\", \"job_row_doc_id\"], unique: true) {\n  text: String\n  job_row_doc_id: String\n  chain_root_doc_id: String\n}\ntype Other { key: String @index(unique: true) }\n";

/// Installs the job fixture pack's plugins into `home`, with its SDL and
/// plugin declaration rewritten by the caller.
fn install_fixture_plugins_into(
    home: &Path,
    sdl: &str,
    edit: impl FnOnce(&mut serde_json::Value),
) -> Result<Vec<crate::plugin::store::InstalledPlugin>> {
    let (_guard, root) = crate::test_support::fixture_pack_copy("job_plugin_fixture", &json!({}));
    std::fs::write(root.join("schemas/fixture_note.graphql"), sdl).unwrap();
    let path = root.join("manifest.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    edit(&mut manifest["plugins"][0]);
    std::fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let (bytes, _) = crate::pack::archive::pack_dir(&root).unwrap();
    let archive = crate::pack::archive::PackArchive::from_bytes(&bytes).unwrap();
    crate::plugin::install::install_pack_plugins(
        home,
        archive.manifest(),
        archive.digest(),
        |path| archive.asset(path),
        false,
    )
}

/// Installs the job fixture pack's plugins into a fresh plugin home.
fn install_fixture_plugins(
    sdl: &str,
    edit: impl FnOnce(&mut serde_json::Value),
) -> (
    tempfile::TempDir,
    Result<Vec<crate::plugin::store::InstalledPlugin>>,
) {
    let home = tempfile::tempdir().unwrap();
    let installed = install_fixture_plugins_into(home.path(), sdl, edit);
    (home, installed)
}

fn refusal(result: Result<Vec<crate::plugin::store::InstalledPlugin>>) -> String {
    format!("{:#}", result.expect_err("the install must be refused"))
}

#[test]
fn data_collection_missing_from_own_sdl_refuses_the_install() {
    let (_home, installed) = install_fixture_plugins("type Other { key: String }", |_| {});
    let message = refusal(installed);
    assert!(message.contains("FixtureNote"), "{message}");
    assert!(message.contains("schemas"), "{message}");
}

#[test]
fn install_records_data_unique_keys() {
    let (home, installed) = install_fixture_plugins(NOTE_SDL, |plugin| {
        plugin["data"]["collections"] = json!(["FixtureNote", "Other"]);
    });
    installed.unwrap();
    let record = crate::plugin::store::read_record(home.path(), "fixture", "job_fixture").unwrap();
    assert_eq!(
        record.data_unique_keys,
        std::collections::BTreeMap::from([
            (
                "FixtureNote".to_owned(),
                vec![vec!["text".to_owned(), "job_row_doc_id".to_owned()]]
            ),
            ("Other".to_owned(), vec![vec!["key".to_owned()]]),
        ])
    );
}

#[test]
fn install_records_data_collection_fields() {
    let (home, installed) = install_fixture_plugins(NOTE_SDL, |plugin| {
        plugin["data"]["collections"] = json!(["FixtureNote", "Other"]);
    });
    installed.unwrap();
    let record = crate::plugin::store::read_record(home.path(), "fixture", "job_fixture").unwrap();
    assert_eq!(
        record.data_collection_fields.keys().collect::<Vec<_>>(),
        ["FixtureNote", "Other"]
    );
    let fields = &record.data_collection_fields;
    for field in ["text", "job_row_doc_id", "chain_root_doc_id"] {
        assert!(fields["FixtureNote"].iter().any(|f| f == field), "{field}");
    }
    assert!(fields["Other"].iter().any(|f| f == "key"));
    assert_eq!(
        record.data_unique_keys,
        std::collections::BTreeMap::from([
            (
                "FixtureNote".to_owned(),
                vec![vec!["text".to_owned(), "job_row_doc_id".to_owned()]]
            ),
            ("Other".to_owned(), vec![vec!["key".to_owned()]]),
        ])
    );
}

#[test]
fn reinstall_with_changed_sdl_rewrites_both_maps() {
    let home = tempfile::tempdir().unwrap();
    let both = |plugin: &mut serde_json::Value| {
        plugin["data"]["collections"] = json!(["FixtureNote", "Other"]);
    };
    install_fixture_plugins_into(home.path(), NOTE_SDL, both).unwrap();
    let changed = NOTE_SDL
        .replace(
            "chain_root_doc_id: String",
            "chain_root_doc_id: String\n  node_did: String",
        )
        .replace("[\"text\", \"job_row_doc_id\"]", "[\"text\"]");
    install_fixture_plugins_into(home.path(), &changed, both).unwrap();
    let record = crate::plugin::store::read_record(home.path(), "fixture", "job_fixture").unwrap();
    assert!(record.data_collection_fields["FixtureNote"]
        .iter()
        .any(|field| field == "node_did"));
    assert_eq!(
        record.data_unique_keys["FixtureNote"],
        vec![vec!["text".to_owned()]]
    );
}

#[test]
fn stamped_key_outside_declared_collections_is_refused() {
    let (_home, installed) = install_fixture_plugins(NOTE_SDL, |plugin| {
        plugin["data"]["stamped"] = json!({"missing_field": "caller_did"});
    });
    let message = refusal(installed);
    assert!(message.contains("missing_field"), "{message}");
    assert!(message.contains("data.stamped"), "{message}");
}

#[test]
fn installed_plugin_record_without_data_unique_keys_decodes() {
    let (home, installed) = install_fixture_plugins(NOTE_SDL, |_| {});
    installed.unwrap();
    let mut record = serde_json::to_value(
        crate::plugin::store::read_record(home.path(), "fixture", "job_fixture").unwrap(),
    )
    .unwrap();
    record.as_object_mut().unwrap().remove("data_unique_keys");
    let record: crate::plugin::store::InstalledPlugin = serde_json::from_value(record).unwrap();
    assert!(record.data_unique_keys.is_empty());
}

fn documents_archive() -> crate::pack::archive::PackArchive {
    let (_guard, root) = crate::test_support::fixture_pack_copy("documents_fixture", &json!({}));
    let path = root.join("manifest.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    manifest.as_object_mut().unwrap().remove("schemas");
    std::fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let (bytes, _) = crate::pack::archive::pack_dir(&root).unwrap();
    crate::pack::archive::PackArchive::from_bytes(&bytes).unwrap()
}

fn prepared() -> PreparedDocumentPackInstall {
    PreparedDocumentPackInstall {
        installation_doc_id: None,
        agent_bindings: BTreeMap::new(),
        node_binding: None,
        config: config(&[("self-config-tools", "Self-config tools")]),
        inference: crate::pack::PackInferenceBindingPreview {
            slots: Vec::new(),
            profiles: Vec::new(),
            bindings: Default::default(),
            automatic: true,
        },
        dependency_inference: BTreeMap::new(),
        dependencies: Vec::new(),
        collections: Vec::new(),
        declared_collections: Vec::new(),
        sources: BTreeMap::new(),
        root_snapshot: None,
        pin_migration: None,
        variables: BTreeMap::new(),
        installer_root_tools: Vec::new(),
    }
}

fn operator_record(archive: &crate::pack::archive::PackArchive) -> crate::pack::HomePackInstall {
    crate::pack::HomePackInstall {
        coordinate: format!(
            "{}/{}",
            archive.manifest().metadata.namespace,
            archive.manifest().name
        ),
        version: "0.9.0".into(),
        digest: format!("sha256:{}", "0".repeat(64)),
        has_documents: archive.manifest().has_documents(),
        assets: String::new(),
        dependency_assets: Vec::new(),
        plugins: Vec::new(),
        installed_at: "2026-01-01T00:00:00Z".into(),
        installed_via: Some(crate::pack::InstalledVia::Operator),
        source: None,
        source_history: Vec::new(),
        created_collections: Vec::new(),
        pack_identity: Default::default(),
    }
}

async fn self_config_install(archive: &crate::pack::archive::PackArchive, home: Option<&Path>) {
    install_prepared_document_pack_with_options(
        &crate::pack::InstallTarget {
            access: &access().await,
            owner: OWNER,
            plugin_home: home
                .map(|home| crate::plugin::store::StoreWriter::Offline(home.to_owned()))
                .as_ref(),
        },
        archive,
        &[],
        &prepared(),
        DocumentPackInstallOptions {
            grant_authority: false,
            installed_via: crate::pack::InstalledVia::SelfConfig,
            policy: crate::pack::DocumentGraphPolicy {
                drift: DriftPolicy::Refuse,
                profiles: &gents_inference::resolved::ProviderProfilePolicy,
            },
            guard: None,
            held: None,
        },
    )
    .await
    .unwrap();
}

fn documents_archive_shipping(files: &[(&str, &str)]) -> crate::pack::archive::PackArchive {
    let (_guard, root) = crate::test_support::fixture_pack_copy("documents_fixture", &json!({}));
    let path = root.join("manifest.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let object = manifest.as_object_mut().unwrap();
    object.remove("schemas");
    let mut assets = vec!["README.md".to_owned(), "pack_config.json".to_owned()];
    for (asset, body) in files {
        let target = root.join(asset);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(target, body).unwrap();
        assets.push((*asset).to_owned());
    }
    object.insert("assets".into(), json!(assets));
    std::fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let (bytes, _) = crate::pack::archive::pack_dir(&root).unwrap();
    crate::pack::archive::PackArchive::from_bytes(&bytes).unwrap()
}

#[nuclei::test]
async fn operator_installs_document_pack_with_its_data_plugin() {
    let (_guard, root) = crate::test_support::fixture_pack_copy("job_plugin_fixture", &json!({}));
    let (bytes, _) = crate::pack::archive::pack_dir(&root).unwrap();
    let archive = crate::pack::archive::PackArchive::from_bytes(&bytes).unwrap();
    let home = crate::test_support::initialized_home("node");
    install_prepared_document_pack_with_options(
        &crate::pack::InstallTarget {
            access: &access().await,
            owner: OWNER,
            plugin_home: Some(&crate::plugin::store::StoreWriter::Offline(
                home.path().to_owned(),
            )),
        },
        &archive,
        &[],
        &prepared(),
        DocumentPackInstallOptions {
            grant_authority: true,
            installed_via: InstalledVia::Operator,
            policy: crate::pack::DocumentGraphPolicy {
                drift: DriftPolicy::Refuse,
                profiles: &gents_inference::resolved::ProviderProfilePolicy,
            },
            guard: None,
            held: None,
        },
    )
    .await
    .unwrap();

    let record = recorded(home.path(), &archive);
    assert!(record.has_documents);
    assert!(record
        .plugins
        .iter()
        .any(|plugin| plugin.name == "job_fixture"));
    let plugin = crate::plugin::store::read_record(home.path(), "fixture", "job_fixture").unwrap();
    assert!(plugin.data_collection_fields.contains_key("FixtureNote"));
}

fn recorded(
    home: &Path,
    archive: &crate::pack::archive::PackArchive,
) -> crate::pack::HomePackInstall {
    crate::pack::read_home_install(home, &operator_record(archive).coordinate)
        .unwrap()
        .unwrap()
}

#[nuclei::test]
async fn documents_pack_shipping_workflows_is_materialized_with_no_plugin_installed() {
    let home = crate::test_support::initialized_home("node");
    let archive = documents_archive_shipping(&[("workflows/hello.rhai", "1")]);
    assert!(archive.manifest().metadata.plugins.is_empty());
    self_config_install(&archive, Some(home.path())).await;
    let root = crate::pack::materialize::cache_root(
        home.path(),
        &archive.manifest().metadata.namespace,
        &archive.manifest().name,
        archive.digest(),
    )
    .unwrap();
    let stored = recorded(home.path(), &archive);
    assert_eq!(
        Path::new(&stored.assets),
        root.strip_prefix(home.path()).unwrap()
    );
    assert!(root.join("workflows/hello.rhai").is_file());
}

/// An Agent's self-config install reaches the shared install owner, so a
/// command Task needs the grant there as it does on the operator's routes.
#[nuclei::test]
async fn a_prepared_install_ships_a_command_task_only_under_the_grant() {
    let access = access().await;
    let archive = documents_archive_shipping(&[]);
    let mut prepared = prepared();
    prepared.config.tasks = vec![serde_json::from_value(json!({
        "node_did": OWNER, "task_id": "tick", "command": {"argv": ["true"]},
        "tags": ["gents:pack:acme/demo"]
    }))
    .unwrap()];
    let target = crate::pack::InstallTarget {
        access: &access,
        owner: OWNER,
        plugin_home: None,
    };
    let install = |grant_authority: bool| {
        install_prepared_document_pack_with_options(
            &target,
            &archive,
            &[],
            &prepared,
            DocumentPackInstallOptions {
                grant_authority,
                installed_via: InstalledVia::SelfConfig,
                policy: crate::pack::DocumentGraphPolicy {
                    drift: DriftPolicy::Refuse,
                    profiles: &gents_inference::resolved::ProviderProfilePolicy,
                },
                guard: None,
                held: None,
            },
        )
    };
    let tasks = || async {
        access
            .execute("{ Task { task_id command } }")
            .await
            .unwrap()["data"]["Task"]
            .clone()
    };
    let refusal = format!("{:#}", install(false).await.unwrap_err());
    assert!(refusal.contains("ships command Tasks (tick)"), "{refusal}");
    assert_eq!(
        tasks().await,
        json!([]),
        "the refused install wrote nothing"
    );
    install(true)
        .await
        .expect("the grant installs the command Task");
    assert_eq!(
        tasks().await,
        json!([{"task_id": "tick", "command": {"argv": ["true"]}}])
    );
    install(false)
        .await
        .expect("reinstalling the same command needs no new grant");
    prepared.config.tasks[0].command = serde_json::from_value(json!({"argv": ["false"]})).unwrap();
    let refusal = format!(
        "{:#}",
        install_prepared_document_pack_with_options(
            &target,
            &archive,
            &[],
            &prepared,
            DocumentPackInstallOptions {
                grant_authority: false,
                installed_via: InstalledVia::SelfConfig,
                policy: crate::pack::DocumentGraphPolicy {
                    drift: DriftPolicy::Refuse,
                    profiles: &gents_inference::resolved::ProviderProfilePolicy,
                },
                guard: None,
                held: None,
            },
        )
        .await
        .unwrap_err()
    );
    assert!(refusal.contains("ships command Tasks (tick)"), "{refusal}");
    assert_eq!(
        tasks().await,
        json!([{"task_id": "tick", "command": {"argv": ["true"]}}]),
        "an upgrade changing the command needs the grant and writes nothing without it"
    );
}

#[nuclei::test]
async fn pack_with_no_asset_class_is_not_materialized() {
    let home = crate::test_support::initialized_home("node");
    let archive = documents_archive_shipping(&[]);
    self_config_install(&archive, Some(home.path())).await;
    let stored = recorded(home.path(), &archive);
    assert_eq!(stored.assets, "");
    assert!(stored.dependency_assets.is_empty());
    assert!(!home.path().join("packs/.materialized").exists());
}

fn job_tools(job: serde_json::Value) -> gents_documents::Tools {
    serde_json::from_value(json!({
        "tools_id": "engine-tools",
        "node_did": OWNER,
        "integrations": {"plugins": [{"plugin": "acme/runner", "job": job}]},
    }))
    .unwrap()
}

fn shipping(targets: &[&str]) -> PackConfig {
    serde_json::from_value(json!({
    "agent_targets": targets
            .iter()
            .map(|id| json!({
                "target_id": id, "node_did": OWNER, "target_node_did": OWNER,
                "agent_did": id, "name": id,
            }))
            .collect::<Vec<_>>(),
    }))
    .unwrap()
}

fn engine_admission(job: serde_json::Value, via: crate::pack::InstalledVia) -> Result<()> {
    let mut metadata = documents_archive().manifest().metadata.clone();
    metadata.dependencies = vec!["acme/base".into()];
    let own = shipping(&["wf-run"]);
    let base = shipping(&["wf-read-only"]);
    crate::pack::job_admission::pack_job_block_admissible(
        &job_tools(job),
        &metadata,
        "acme/engine",
        &[("acme/engine".into(), &own), ("acme/base".into(), &base)],
        via,
    )
}

#[test]
fn a_bare_dependency_name_reaches_the_pack_it_resolves_to() {
    let base_metadata = documents_archive().manifest().metadata.clone();
    let mut metadata = base_metadata.clone();
    metadata.dependencies = vec!["base".into()];
    let mut own = shipping(&["wf-run"]);
    own.tools = vec![job_tools(json!({
        "agent_targets": ["wf-read-only"],
        "policy": {"trusted_packs": ["gents/base"]},
    }))];
    let base = shipping(&["wf-read-only"]);
    crate::pack::job_admission::graph_job_blocks_admissible(
        &[
            ("acme/engine", &metadata, &own),
            ("gents/base", &base_metadata, &base),
        ],
        crate::pack::InstalledVia::Operator,
    )
    .unwrap();
}

#[nuclei::test]
async fn a_prepared_graph_refuses_privileged_tools_without_consent() {
    let archive = documents_archive();
    let mut prepared = prepared();
    prepared.config = serde_json::from_value(json!({
        "tools": [{
            "tools_id": "privileged", "node_did": OWNER,
            "built_ins": {"enable_schema_tool": true},
        }],
    }))
    .unwrap();
    let refused = super::super::install_prepared_document_graph(
        &crate::pack::InstallTarget {
            access: &access().await,
            owner: OWNER,
            plugin_home: None,
        },
        &archive,
        &prepared,
        crate::pack::DocumentGraphPolicy {
            drift: DriftPolicy::Refuse,
            profiles: &gents_inference::resolved::ProviderProfilePolicy,
        },
        false,
        true,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(
            refused,
            PackChangeError::Grant(crate::plugin::authority::GrantError::PrivilegedTools { .. })
        ),
        "{refused:#}"
    );
}

fn operator_refusal(job: serde_json::Value) {
    let message = engine_admission(job, crate::pack::InstalledVia::Operator)
        .unwrap_err()
        .to_string();
    assert!(
        message.contains("job block this install cannot grant"),
        "{message}"
    );
}

#[nuclei::test]
async fn prepare_returns_the_slot_it_cannot_pick_a_model_for() {
    let manifest: crate::pack::PackManifest = serde_json::from_value(json!({
        "manifest_version": 1, "name": "web", "version": "1", "description": "Web",
"authors": ["Demo"],
        "assets": ["README.md", "pack_config.json"], "config": "pack_config.json",
        "inference_slots": [{"name": "web_researcher", "description": "researches", "agents": ["web"]}],
    }))
    .unwrap();
    let (node, access) = dependency_fixture().await;
    let refused = prepare_document_pack_install(
        &crate::pack::InstallTarget {
            access: &access,
            owner: OWNER,
            plugin_home: None,
        },
        &manifest,
        &config(&[]),
        None,
        &crate::pack::PackGraphInputs {
            dependencies: &[],
            requested: &Default::default(),
            environment: &|_| None,
            overrides: &Default::default(),
        },
        crate::pack::InstalledVia::Operator,
    )
    .await;
    let Err(PackChangeError::Slots(crate::pack::SlotBindingError::Unbound { slots, .. })) = refused
    else {
        panic!("more than one usable profile leaves the slot to the person installing");
    };
    assert_eq!(slots, ["web_researcher"]);
    node.shutdown().await.expect("node shutdown");
}

#[test]
fn pack_job_block_dynamic_run_is_refused() {
    operator_refusal(json!({"agent_targets": ["wf-run"], "policy": {"dynamic": "run"}}));
}

// --- Documents dependencies ---------------------------------------------

/// `dependee_fixture` at `version` with its Tools and Context display names
/// rendered from install variables, and its Tools' unique id from
/// `${UPGRADE_ID:-fixture-dependee-tools}`, which the Context selects.
fn dependee_with_variables(
    version: &str,
    tools: &str,
    context: &str,
) -> (tempfile::TempDir, crate::pack::archive::PackArchive) {
    let (guard, dir) = crate::test_support::fixture_pack_copy("dependee_fixture", &json!({}));
    let edit = |name: &str, change: &dyn Fn(&mut Value)| {
        let path = dir.join(name);
        let mut value: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        change(&mut value);
        std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    };
    edit("pack_config.json", &|config| {
        config["tools"][0]["display_name"] = json!(tools);
        config["contexts"][0]["display_name"] = json!(context);
        let id = json!("${UPGRADE_ID:-fixture-dependee-tools}");
        config["tools"][0]["tools_id"] = id.clone();
        config["contexts"][0]["tools_id"] = id;
    });
    edit("manifest.json", &|manifest| {
        manifest["version"] = json!(version)
    });
    let (bytes, _) = crate::pack::archive::pack_dir(&dir).unwrap();
    (
        guard,
        crate::pack::archive::PackArchive::from_bytes(&bytes).unwrap(),
    )
}

/// The same fixture without Agents, so the plain loader can decode it.
fn agentless_dependee(
    display_name: &str,
) -> (tempfile::TempDir, crate::pack::archive::PackArchive) {
    let (guard, dir) = crate::test_support::fixture_pack_copy("dependee_fixture", &json!({}));
    let path = dir.join("pack_config.json");
    let mut config: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    config.as_object_mut().unwrap().remove("agents");
    config["tools"][0]["display_name"] = json!(display_name);
    std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
    let path = dir.join("manifest.json");
    let mut manifest: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    manifest["inference_slots"] = json!([]);
    std::fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let (bytes, _) = crate::pack::archive::pack_dir(&dir).unwrap();
    (
        guard,
        crate::pack::archive::PackArchive::from_bytes(&bytes).unwrap(),
    )
}

#[test]
fn captured_pack_variables_are_limited_to_referenced_values_and_resolved_once() {
    let (_guard, archive) = agentless_dependee("${LABEL}/${LABEL}/${ABSENT:-fallback}");
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let environment = |name: &str| {
        calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        (name == "LABEL").then(|| "configured".to_owned())
    };
    let recorded = BTreeMap::new();
    let resolver =
        crate::pack::DependencyVariableResolver::new(false, &recorded, None, &environment);
    let config = crate::pack::load_pack_config(
        archive.manifest(),
        &crate::pack::PackInstallOptions {
            node_did: OWNER.into(),
        },
        &|path| Ok(archive.asset(path)?.to_vec()),
        &|name| resolver.resolve(name),
    )
    .unwrap();
    let variables = resolver.finish().unwrap();
    assert_eq!(
        config.tools[0].display_name.as_deref(),
        Some("configured/configured/fallback")
    );
    assert_eq!(
        variables,
        BTreeMap::from([
            ("ABSENT".to_owned(), None),
            ("LABEL".to_owned(), Some("configured".to_owned())),
        ])
    );
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[test]
fn dependency_loader_preserves_bindings_and_rejects_unknown_legacy_values() {
    let (_guard, archive) = agentless_dependee("${LABEL}/${ABSENT:-fallback}");
    let options = crate::pack::PackInstallOptions {
        node_did: OWNER.into(),
    };
    let prior = BTreeMap::from([
        ("LABEL".into(), Some("original".into())),
        ("ABSENT".into(), None),
    ]);
    let overrides = BTreeMap::from([("LABEL".into(), Some("override".into()))]);
    let load = |prior: &BTreeMap<String, Option<String>>,
                overrides: &BTreeMap<String, Option<String>>| {
        let resolver =
            crate::pack::DependencyVariableResolver::new(true, prior, Some(overrides), &|_| {
                panic!("an installed dependency must not read ambient values")
            });
        let config = crate::pack::load_pack_config(
            archive.manifest(),
            &options,
            &|path| Ok(archive.asset(path)?.to_vec()),
            &|name| resolver.resolve(name),
        );
        let bindings = resolver.finish()?;
        Ok::<_, anyhow::Error>((config?, bindings))
    };
    let (preserved, bindings) = load(&prior, &BTreeMap::new()).unwrap();
    assert_eq!(
        preserved.tools[0].display_name.as_deref(),
        Some("original/fallback")
    );
    assert_eq!(bindings, prior);
    let (overridden, _) = load(&prior, &overrides).unwrap();
    assert_eq!(
        overridden.tools[0].display_name.as_deref(),
        Some("override/fallback")
    );
    let error =
        load(&BTreeMap::new(), &BTreeMap::new()).expect_err("unknown bindings must be rejected");
    assert!(error.to_string().contains("ABSENT"));
    assert!(error.to_string().contains("LABEL"));
}

/// `dependent_fixture` rewired to depend on `dependee_fixture`, and
/// `dependee_fixture` with the plugin `echo` when `dependee_plugin`; both
/// Packed as an install reads them; a broken dependent plugin rejects the graph.
fn documents_dependency_pair(
    dependee_plugin: bool,
    broken_dependent_plugin: bool,
) -> (
    [tempfile::TempDir; 2],
    crate::pack::archive::PackArchive,
    crate::pack::archive::PackArchive,
) {
    let archive = |dir: &std::path::Path| {
        let (bytes, _) = crate::pack::archive::pack_dir(dir).unwrap();
        crate::pack::archive::PackArchive::from_bytes(&bytes).unwrap()
    };
    let edit = |dir: &std::path::Path, change: &dyn Fn(&mut Value)| {
        let path = dir.join("manifest.json");
        let mut manifest: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        change(&mut manifest);
        std::fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    };
    let (dependee_guard, dependee_dir) =
        crate::test_support::fixture_pack_copy("dependee_fixture", &json!({}));
    if dependee_plugin {
        std::fs::create_dir_all(dependee_dir.join("plugins")).unwrap();
        let wat = crate::plugin::test_fixtures::constant_output_wat(b"{}");
        std::fs::write(
            dependee_dir.join("plugins/echo.afb"),
            crate::plugin::test_fixtures::build_plugin_afb(&wat),
        )
        .unwrap();
        edit(&dependee_dir, &|manifest| {
            manifest["assets"]
                .as_array_mut()
                .unwrap()
                .push(json!("plugins/echo.afb"));
            manifest["plugins"] = json!([{
                "name": "echo",
                "description": "Echoes nothing.",
                "artifact": "plugins/echo.afb",
                "language": "rust",
                "input_schema": {"type": "object"},
            }]);
        });
    }
    let (dependent_guard, dependent_dir) =
        crate::test_support::fixture_pack_copy("dependent_fixture", &json!({}));
    edit(&dependent_dir, &|manifest| {
        manifest["dependencies"] = json!(["fixture/dependee_fixture"]);
    });
    if broken_dependent_plugin {
        std::fs::create_dir_all(dependent_dir.join("plugins")).unwrap();
        std::fs::write(dependent_dir.join("plugins/echo.afb"), b"not a plugin").unwrap();
        edit(&dependent_dir, &|manifest| {
            manifest["assets"]
                .as_array_mut()
                .unwrap()
                .push(json!("plugins/echo.afb"));
            manifest["plugins"] = json!([{
                "name": "echo",
                "description": "Echoes nothing.",
                "artifact": "plugins/echo.afb",
                "language": "rust",
                "input_schema": {"type": "object"},
            }]);
        });
    }
    (
        [dependee_guard, dependent_guard],
        archive(&dependee_dir),
        archive(&dependent_dir),
    )
}

async fn install_dependent_with_dependee(
    access: &ConfigAccess,
    node: &Arc<defra_node::Node>,
    runtime: &gents_store::identity::KeyIdentity,
    dependee: &crate::pack::archive::PackArchive,
    dependent: &crate::pack::archive::PackArchive,
    plugin_home: Option<&std::path::Path>,
) {
    try_install_dependent_with_dependee(access, node, runtime, dependee, dependent, plugin_home)
        .await
        .unwrap();
}

async fn try_install_dependent_with_dependee(
    access: &ConfigAccess,
    node: &Arc<defra_node::Node>,
    runtime: &gents_store::identity::KeyIdentity,
    dependee: &crate::pack::archive::PackArchive,
    dependent: &crate::pack::archive::PackArchive,
    plugin_home: Option<&std::path::Path>,
) -> Result<InstallReport> {
    let on = GraphNode {
        access,
        node,
        runtime,
    };
    let prepared = prepare_graph(
        &on,
        dependent,
        &[dependee],
        &|_| None,
        &Default::default(),
        plugin_home,
    )
    .await?;
    install_prepared_graph(&on, dependent, &prepared, plugin_home).await
}

/// The fixture node a test prepares and installs pack graphs on: the User's
/// access, the embedded Node, and the runtime identity that provisions.
struct GraphNode<'a> {
    access: &'a ConfigAccess,
    node: &'a Arc<defra_node::Node>,
    runtime: &'a gents_store::identity::KeyIdentity,
}

async fn prepare_graph(
    on: &GraphNode<'_>,
    root: &crate::pack::archive::PackArchive,
    dependencies: &[&crate::pack::archive::PackArchive],
    environment: &(dyn Fn(&str) -> Option<String> + Sync),
    overrides: &DependencyVariableOverrides,
    plugin_home: Option<&std::path::Path>,
) -> Result<PreparedDocumentPackInstall> {
    use gents_store::identity::NodeIdentity as _;
    let GraphNode {
        access,
        node,
        runtime,
    } = *on;
    let local = ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(access.actor_did().unwrap())?,
    );
    let requested = BTreeMap::from([("worker".to_owned(), "profile".to_owned())]);
    super::super::prepare_document_pack_archive_with_runtime(
        &crate::pack::InstallTarget {
            access: &local,
            owner: runtime.did(),
            plugin_home: plugin_home
                .map(|home| crate::plugin::store::StoreWriter::Offline(home.to_owned()))
                .as_ref(),
        },
        root,
        &crate::pack::PackGraphInputs {
            dependencies,
            requested: &requested,
            environment,
            overrides,
        },
        runtime,
    )
    .await
    .map_err(super::PackChangeError::into_anyhow)
}

async fn install_prepared_graph(
    on: &GraphNode<'_>,
    root: &crate::pack::archive::PackArchive,
    prepared: &PreparedDocumentPackInstall,
    plugin_home: Option<&std::path::Path>,
) -> Result<InstallReport> {
    let GraphNode {
        access,
        node,
        runtime,
    } = *on;
    use gents_store::identity::NodeIdentity as _;
    let node_access = ConfigAccess::local_as(node.clone(), identity::Did::new(runtime.did())?);
    let applied_schemas = super::super::apply_pack_graph_schemas_for_prepared(
        &node_access,
        runtime.did(),
        root,
        prepared,
    )
    .await?;
    let (report, _) = match super::super::install_prepared_document_graph_with_finality(
        &crate::pack::InstallTarget {
            access,
            owner: runtime.did(),
            plugin_home: plugin_home
                .map(|home| crate::plugin::store::StoreWriter::Offline(home.to_owned()))
                .as_ref(),
        },
        root,
        prepared,
        crate::pack::DocumentGraphPolicy {
            drift: DriftPolicy::Refuse,
            profiles: &gents_inference::resolved::ProviderProfilePolicy,
        },
        false,
        true,
    )
    .await
    {
        Ok(done) => done,
        Err((error, rejected)) => {
            if rejected {
                let _ = applied_schemas.rollback(&node_access).await;
            }
            return Err((*error).into_anyhow());
        }
    };
    Ok(report)
}

/// The dependee Tools document as installed, which a concurrent operator edits.
async fn dependee_tools(access: &ConfigAccess, owner: &str) -> Value {
    let snapshot = access
        .transact_readonly("test.dependee.tools", |txn| {
            Box::pin(async move {
                dependency_snapshot_in_txn(txn, owner, "fixture/dependee_fixture", None).await
            })
        })
        .await
        .unwrap()
        .expect("installed dependee");
    snapshot.documents[&(Collection::Tools, "fixture-dependee-tools".to_owned())]
        .1
        .clone()
}

async fn write_dependee_tools(access: &ConfigAccess, tools: &Value) {
    let edit = gents_documents::DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
        collection: Collection::Tools,
        add: tools.clone(),
        update: tools.clone(),
    }])
    .unwrap();
    access
        .transact_write("test.dependee.edit", |txn| {
            let edit = &edit;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    edit,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .unwrap();
}

/// The dependee's Tools and Context display names, which its variables render.
async fn dependee_names(access: &ConfigAccess) -> (Value, Value) {
    let rows = access
        .execute(r#"{ Tools(filter: {tools_id: {_eq: "fixture-dependee-tools"}}) { display_name } AgentContext(filter: {context_id: {_eq: "fixture-dependee-context"}}) { display_name } }"#)
        .await
        .unwrap();
    (
        rows["data"]["Tools"][0]["display_name"].clone(),
        rows["data"]["AgentContext"][0]["display_name"].clone(),
    )
}

/// The root and a new dependency record their slots in `agent_bindings`
/// alone: a hosted runtime looks a binding up and its client never does, so a
/// binding in `variables` would make the two sides plan different graphs.
#[nuclei::test]
async fn an_installation_records_agent_bindings_only_in_agent_bindings() {
    let (_directory, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
    let owner = gents_store::identity::NodeIdentity::did(&runtime);
    let (_guards, dependee, dependent) = documents_dependency_pair(false, false);
    install_dependent_with_dependee(&access, &node, &runtime, &dependee, &dependent, None).await;
    let records = access
        .transact_readonly("test.pack.recorded_bindings", |txn| {
            Box::pin(async move {
                Ok::<_, anyhow::Error>([
                    read_record(txn, owner, "fixture/dependent_fixture").await?,
                    read_record(txn, owner, "fixture/dependee_fixture").await?,
                ])
            })
        })
        .await
        .unwrap();
    for record in records {
        assert!(!record.agent_bindings.is_empty());
        assert!(
            !record
                .variables
                .keys()
                .any(|name| crate::pack::is_agent_binding_variable(name)),
            "{:?}",
            record.variables
        );
    }
}

#[nuclei::test]
async fn a_documents_dependency_installs_non_explicitly_before_its_dependent() {
    let (_directory, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
    let (_guards, dependee, dependent) = documents_dependency_pair(false, false);
    install_dependent_with_dependee(&access, &node, &runtime, &dependee, &dependent, None).await;

    let rows = access
        .execute("{ PackInstallation { coordinate explicit required_by } }")
        .await
        .unwrap();
    let rows = rows["data"]["PackInstallation"].as_array().unwrap();
    let row = |coordinate: &str| {
        rows.iter()
            .find(|row| row["coordinate"] == coordinate)
            .unwrap_or_else(|| panic!("no record for {coordinate}: {rows:?}"))
    };
    let dependency = row("fixture/dependee_fixture");
    assert_eq!(dependency["explicit"], false, "{rows:?}");
    assert_eq!(
        dependency["required_by"],
        json!(["fixture/dependent_fixture"])
    );
    assert_eq!(row("fixture/dependent_fixture")["explicit"], true);
}

#[nuclei::test]
async fn installing_a_dependent_preserves_the_installed_dependency_environment() {
    use gents_store::identity::NodeIdentity as _;
    let (_directory, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
    let on = GraphNode {
        access: &access,
        node: &node,
        runtime: &runtime,
    };
    let (_dependee_guard, dependee) = dependee_with_variables(
        "1.0.0",
        "${DEPENDEE_LABEL:-unset}",
        "${DEPENDEE_NAME:-old name}",
    );
    let (_guards, _, dependent) = documents_dependency_pair(false, false);
    let original = |name: &str| (name == "DEPENDEE_LABEL").then(|| "original".to_owned());
    let changed = |name: &str| (name == "DEPENDEE_LABEL").then(|| "dependent".to_owned());
    let none = DependencyVariableOverrides::new();
    let prepared = prepare_graph(&on, &dependee, &[], &original, &none, None)
        .await
        .unwrap();
    install_prepared_graph(&on, &dependee, &prepared, None)
        .await
        .unwrap();

    let prepared = prepare_graph(&on, &dependent, &[&dependee], &changed, &none, None)
        .await
        .unwrap();
    let installed_tools = dependee_tools(&access, runtime.did()).await;
    let mut edited_tools = installed_tools.clone();
    edited_tools["display_name"] = json!("concurrent edit");
    write_dependee_tools(&access, &edited_tools).await;
    let error = install_prepared_graph(&on, &dependent, &prepared, None)
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("changed during preparation"),
        "{error:#}"
    );
    write_dependee_tools(&access, &installed_tools).await;
    let prepared = prepare_graph(&on, &dependent, &[&dependee], &changed, &none, None)
        .await
        .unwrap();
    install_prepared_graph(&on, &dependent, &prepared, None)
        .await
        .unwrap();
    assert_eq!(
        dependee_names(&access).await,
        (json!("original"), json!("old name"))
    );

    let overrides = BTreeMap::from([(
        "fixture/dependee_fixture".to_owned(),
        BTreeMap::from([("DEPENDEE_LABEL".to_owned(), Some("explicit".to_owned()))]),
    )]);
    let prepared = prepare_graph(&on, &dependent, &[&dependee], &changed, &overrides, None)
        .await
        .unwrap();
    install_prepared_graph(&on, &dependent, &prepared, None)
        .await
        .unwrap();
    assert_eq!(
        dependee_names(&access).await,
        (json!("explicit"), json!("old name"))
    );
    let rows = access
        .execute(r#"{ PackInstallation(filter: {coordinate: {_eq: "fixture/dependee_fixture"}}) { variables } }"#)
        .await
        .unwrap();
    assert_eq!(
        rows["data"]["PackInstallation"][0]["variables"],
        json!({"DEPENDEE_LABEL": "explicit", "DEPENDEE_NAME": null, "UPGRADE_ID": null})
    );
    let refused = BTreeMap::from([(
        "fixture/dependee_fixture".to_owned(),
        BTreeMap::from([(
            "GENTS_PACK_NODE_DID".to_owned(),
            Some("did:key:other".to_owned()),
        )]),
    )]);
    let error = prepare_graph(&on, &dependent, &[&dependee], &changed, &refused, None)
        .await
        .err()
        .expect("the node identity is not a pack variable");
    assert!(format!("{error:#}").contains("GENTS_PACK_NODE_DID"));
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn upgrading_a_pack_preserves_omitted_install_values() {
    let (_directory, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
    let on = GraphNode {
        access: &access,
        node: &node,
        runtime: &runtime,
    };
    let (_first_guard, first) =
        dependee_with_variables("1.0.0", "${UPGRADE_LABEL}", "${UPGRADE_DEFAULT:-first}");
    let original = |name: &str| (name == "UPGRADE_LABEL").then(|| "original".to_owned());
    let none = DependencyVariableOverrides::new();
    let prepared = prepare_graph(&on, &first, &[], &original, &none, None)
        .await
        .unwrap();
    install_prepared_graph(&on, &first, &prepared, None)
        .await
        .unwrap();
    let (_next_guard, next) = dependee_with_variables(
        "1.0.1",
        "updated: ${UPGRADE_LABEL}",
        "${UPGRADE_DEFAULT:-second}",
    );
    let prepared = prepare_graph(&on, &next, &[], &|_| None, &none, None)
        .await
        .unwrap();
    assert!(prepared.preserves_root_values());
    install_prepared_graph(&on, &next, &prepared, None)
        .await
        .unwrap();
    assert_eq!(
        dependee_names(&access).await,
        (json!("updated: original"), json!("second"))
    );
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn installed_dependency_inference_uses_recorded_agent_profile() {
    use gents_store::identity::NodeIdentity as _;
    let (_directory, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
    let on = GraphNode {
        access: &access,
        node: &node,
        runtime: &runtime,
    };
    let (_guards, dependee, _) = documents_dependency_pair(false, false);
    let prepared = prepare_graph(&on, &dependee, &[], &|_| None, &Default::default(), None)
        .await
        .unwrap();
    install_prepared_graph(&on, &dependee, &prepared, None)
        .await
        .unwrap();
    let snapshot = access
        .transact_readonly("test.dependency.bindings", |txn| {
            let owner = runtime.did();
            Box::pin(async move {
                dependency_snapshot_in_txn(txn, owner, "fixture/dependee_fixture", None).await
            })
        })
        .await
        .unwrap()
        .expect("installed dependee");
    assert_eq!(
        documents::installed_dependency_bindings(
            dependee.manifest(),
            &snapshot.record.agent_bindings,
            &snapshot.config().unwrap(),
            None,
            runtime.did(),
        )
        .unwrap(),
        BTreeMap::from([("worker".to_owned(), "profile".to_owned())])
    );
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn a_failing_dependent_does_not_publish_its_documents_dependency() {
    let (_directory, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
    let (_guards, dependee, dependent) = documents_dependency_pair(false, true);
    let home = tempfile::tempdir().unwrap();
    try_install_dependent_with_dependee(
        &access,
        &node,
        &runtime,
        &dependee,
        &dependent,
        Some(home.path()),
    )
    .await
    .unwrap_err();

    let rows = access
        .execute("{ PackInstallation { coordinate explicit } }")
        .await
        .unwrap();
    assert_eq!(rows["data"]["PackInstallation"], json!([]));
}

#[nuclei::test]
async fn a_documents_dependency_plugin_installs_before_the_dependent_documents() {
    let (_directory, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
    let owner = gents_store::identity::NodeIdentity::did(&runtime);
    let (_guards, dependee, dependent) = documents_dependency_pair(true, false);
    let home = tempfile::tempdir().unwrap();
    install_dependent_with_dependee(
        &access,
        &node,
        &runtime,
        &dependee,
        &dependent,
        Some(home.path()),
    )
    .await;

    let record = crate::plugin::store::read_record(home.path(), "fixture", "echo").unwrap();
    assert_eq!(
        record.owner_pack_coordinate.as_deref(),
        Some("fixture/dependee_fixture")
    );
    let installed = read_installed_pack(&access, owner, "fixture/dependee_fixture")
        .await
        .unwrap();
    assert_eq!(installed.unwrap().digest, dependee.digest());
}

#[nuclei::test]
async fn a_failing_dependent_does_not_publish_dependency_plugin() {
    let (_directory, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
    let owner = gents_store::identity::NodeIdentity::did(&runtime);
    let (_guards, dependee, dependent) = documents_dependency_pair(true, true);
    let home = tempfile::tempdir().unwrap();
    try_install_dependent_with_dependee(
        &access,
        &node,
        &runtime,
        &dependee,
        &dependent,
        Some(home.path()),
    )
    .await
    .unwrap_err();

    assert!(crate::plugin::store::read_record(home.path(), "fixture", "echo").is_err());
    assert!(
        read_installed_pack(&access, owner, "fixture/dependee_fixture")
            .await
            .unwrap()
            .is_none()
    );
    let dependent = read_installed_pack(&access, owner, "fixture/dependent_fixture")
        .await
        .unwrap();
    assert!(dependent.is_none(), "the dependent installed nothing");
}

/// The error `prepare_document_pack_install` gives `dependent_fixture` when
/// it names `dependee_fixture` after `change` edited its manifest; with
/// `dependee_plugin` the dependee also ships the plugin `echo`.
async fn refused_dependency(dependee_plugin: bool, change: &dyn Fn(&mut Value)) -> String {
    let archive = |dir: &std::path::Path| {
        let (bytes, _) = crate::pack::archive::pack_dir(dir).unwrap();
        crate::pack::archive::PackArchive::from_bytes(&bytes).unwrap()
    };
    let edit = |dir: &std::path::Path, change: &dyn Fn(&mut Value)| {
        let path = dir.join("manifest.json");
        let mut manifest: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        change(&mut manifest);
        std::fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    };
    let (_dependee_guard, dependee_dir) =
        crate::test_support::fixture_pack_copy("dependee_fixture", &json!({}));
    if dependee_plugin {
        std::fs::create_dir_all(dependee_dir.join("plugins")).unwrap();
        let wat = crate::plugin::test_fixtures::constant_output_wat(b"{}");
        std::fs::write(
            dependee_dir.join("plugins/echo.afb"),
            crate::plugin::test_fixtures::build_plugin_afb(&wat),
        )
        .unwrap();
        edit(&dependee_dir, &|manifest| {
            manifest["assets"]
                .as_array_mut()
                .unwrap()
                .push(json!("plugins/echo.afb"));
            manifest["plugins"] = json!([{
                "name": "echo",
                "description": "Echoes nothing.",
                "artifact": "plugins/echo.afb",
                "language": "rust",
                "input_schema": {"type": "object"},
            }]);
        });
    }
    edit(&dependee_dir, change);
    let (_dependent_guard, dependent_dir) =
        crate::test_support::fixture_pack_copy("dependent_fixture", &json!({}));
    edit(&dependent_dir, &|manifest| {
        manifest["dependencies"] = json!(["fixture/dependee_fixture"]);
    });
    let (dependee, dependent) = (archive(&dependee_dir), archive(&dependent_dir));
    let (_directory, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
    let local = ConfigAccess::local_as(
        node,
        identity::Did::new(access.actor_did().unwrap()).unwrap(),
    );
    let error = super::super::prepare_document_pack_archive_with_runtime(
        &crate::pack::InstallTarget {
            access: &local,
            owner: gents_store::identity::NodeIdentity::did(&runtime),
            plugin_home: None,
        },
        &dependent,
        &crate::pack::PackGraphInputs {
            dependencies: &[&dependee],
            requested: &BTreeMap::from([("worker".to_owned(), "profile".to_owned())]),
            environment: &|_| None,
            overrides: &Default::default(),
        },
        &runtime,
    )
    .await
    .err()
    .expect("the dependency is refused");
    format!("{error:#}")
}

const DEPENDENCY_NEXT_STEP: &str = "install it with `gents config pack install` or `gents config pack plugin install`, then remove it from `dependencies`";

#[nuclei::test]
async fn an_assets_dependency_is_refused_with_a_next_step() {
    let error = refused_dependency(false, &|manifest| {
        manifest.as_object_mut().unwrap().remove("config");
        manifest["inference_slots"] = json!([]);
    })
    .await;
    assert!(error.contains(DEPENDENCY_NEXT_STEP), "{error}");
}

#[nuclei::test]
async fn a_plugins_dependency_is_refused_with_a_next_step() {
    let error = refused_dependency(true, &|manifest| {
        manifest.as_object_mut().unwrap().remove("config");
        manifest["inference_slots"] = json!([]);
    })
    .await;
    assert!(error.contains(DEPENDENCY_NEXT_STEP), "{error}");
}

#[nuclei::test]
async fn a_documents_dependency_with_its_own_dependencies_is_refused() {
    let error = refused_dependency(false, &|manifest| {
        manifest["dependencies"] = json!(["fixture/other_fixture"]);
    })
    .await;
    assert!(
        error.contains("declares dependencies of its own"),
        "{error}"
    );
    assert!(
        error.contains(
            "install it with `gents config pack install`, then remove it from `dependencies`"
        ),
        "{error}"
    );
}

fn plugin_pack_manifest(name: &str, kind: &str, plugins: &[&str]) -> crate::pack::PackManifest {
    let mut manifest: crate::pack::PackManifest = serde_json::from_value(json!({
        "manifest_version": 1, "name": name, "version": "1.0.0", "namespace": "acme",
        "description": "d", "authors": ["tests"],
        "assets": std::iter::once("README.md".to_owned())
            .chain(plugins.iter().map(|plugin| format!("plugins/{plugin}.afb")))
            .collect::<Vec<_>>(),
        "plugins": plugins.iter().map(|plugin| json!({
            "name": plugin, "description": "d", "artifact": format!("plugins/{plugin}.afb"),
            "language": "rust", "input_schema": {"type": "object"},
        })).collect::<Vec<_>>(),
    }))
    .unwrap();
    if kind == "documents" {
        manifest.config = Some("config.json".to_owned());
        manifest.metadata.assets.push("config.json".to_owned());
    }
    manifest
}

fn config_naming_plugin(plugin: &str) -> PackConfig {
    serde_json::from_value(json!({
    "tools": [{"tools_id": "web_persona:tools", "node_did": OWNER,
            "integrations": {"plugins": [{"plugin": plugin}]}}],
    }))
    .unwrap()
}

async fn prepare_naming_plugin(
    manifest: &crate::pack::PackManifest,
    plugin_home: Option<&Path>,
) -> Result<PreparedDocumentPackInstall> {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .unwrap(),
    );
    gents_store::schema::ensure_runtime_schemas(&node)
        .await
        .unwrap();
    seed_pack_node(&node_access(&node), OWNER).await.unwrap();
    prepare_document_pack_install(
        &crate::pack::InstallTarget {
            access: &node_access(&node),
            owner: OWNER,
            plugin_home: plugin_home
                .map(|home| crate::plugin::store::StoreWriter::Offline(home.to_owned()))
                .as_ref(),
        },
        manifest,
        &config_naming_plugin("acme/web_search"),
        None,
        &crate::pack::PackGraphInputs {
            dependencies: &[],
            requested: &crate::pack::PackInferenceBindings::new(),
            environment: &|_| None,
            overrides: &Default::default(),
        },
        crate::pack::InstalledVia::Operator,
    )
    .await
    .map_err(PackChangeError::into_anyhow)
}

#[nuclei::test]
async fn an_install_naming_an_unresolved_plugin_is_refused_before_writing() {
    let home = tempfile::tempdir().unwrap();
    let manifest = plugin_pack_manifest("workflow", "documents", &[]);
    let error = match prepare_naming_plugin(&manifest, Some(home.path())).await {
        Ok(_) => panic!("an unresolved plugin reference must be refused"),
        Err(error) => format!("{error:#}"),
    };
    assert!(
        error.contains("acme/web_search")
            && error.contains("web_persona:tools")
            && error.contains("gents config pack install"),
        "{error}"
    );
}

#[nuclei::test]
async fn remote_install_refuses_unverifiable_plugin_before_writes_and_installs_plugin_free_pack() {
    use gents_store::identity::NodeIdentity;

    let (_directory, identity, node, access) = super::super::agent_bindings::tests::fixture().await;
    let (_guard, directory) =
        crate::test_support::fixture_pack_copy("documents_fixture", &json!({}));
    let manifest_path = directory.join("manifest.json");
    let mut manifest: Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
    manifest.as_object_mut().unwrap().remove("schemas");
    manifest.as_object_mut().unwrap().remove("inference_slots");
    manifest["assets"].as_array_mut().unwrap().retain(|asset| {
        !asset
            .as_str()
            .is_some_and(|path| path.starts_with("schemas/"))
    });
    std::fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let (bytes, _) = crate::pack::archive::pack_dir(&directory).unwrap();
    let archive = crate::pack::archive::PackArchive::from_bytes(&bytes).unwrap();
    let config = |plugin: Option<&str>| -> PackConfig {
        serde_json::from_value(json!({
        "tools": [{"tools_id": "remote-tools", "node_did": identity.did(),
                "integrations": {"plugins": plugin.map(|name| vec![json!({"plugin": name})])}}],
        }))
        .unwrap()
    };
    async fn prepare_remote(
        access: &ConfigAccess,
        owner: &str,
        archive: &crate::pack::archive::PackArchive,
        config: &PackConfig,
    ) -> Result<PreparedDocumentPackInstall> {
        prepare_document_pack_install(
            &crate::pack::InstallTarget {
                access,
                owner,
                plugin_home: None,
            },
            archive.manifest(),
            config,
            Some(archive),
            &crate::pack::PackGraphInputs {
                dependencies: &[],
                requested: &crate::pack::PackInferenceBindings::new(),
                environment: &|_| None,
                overrides: &Default::default(),
            },
            crate::pack::InstalledVia::Operator,
        )
        .await
        .map_err(PackChangeError::into_anyhow)
    }
    let error = match prepare_remote(
        &access,
        identity.did(),
        &archive,
        &config(Some("acme/web_search")),
    )
    .await
    {
        Ok(_) => panic!("remote plugin reference must be refused"),
        Err(error) => format!("{error:#}"),
    };
    assert!(
        error.contains("acme/web_search") && error.contains("without --graphql"),
        "{error}"
    );
    assert!(tools_ids(&access).await.is_empty());
    assert!(list_installed_packs(&access, identity.did())
        .await
        .unwrap()
        .is_empty());

    let prepared = prepare_remote(&access, identity.did(), &archive, &config(None))
        .await
        .unwrap();
    install_prepared_document_pack_with_options(
        &crate::pack::InstallTarget {
            access: &access,
            owner: identity.did(),
            plugin_home: None,
        },
        &archive,
        &[],
        &prepared,
        DocumentPackInstallOptions {
            grant_authority: false,
            installed_via: crate::pack::InstalledVia::Operator,
            policy: crate::pack::DocumentGraphPolicy {
                drift: DriftPolicy::Refuse,
                profiles: &gents_inference::resolved::ProviderProfilePolicy,
            },
            guard: None,
            held: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(tools_ids(&access).await, vec!["remote-tools"]);
    assert_eq!(
        list_installed_packs(&access, identity.did())
            .await
            .unwrap()
            .len(),
        1
    );
    node.shutdown().await.expect("node shutdown");
}

#[test]
fn a_documents_dependency_naming_an_unresolved_plugin_is_refused() {
    let home = tempfile::tempdir().unwrap();
    let manifest = plugin_pack_manifest("workflow", "documents", &["web_search"]);
    let config = config_naming_plugin("acme/web_search");
    let dependency = plugin_pack_manifest("base", "documents", &[]);
    let dependency_config = config_naming_plugin("acme/missing");
    let error = super::documents::ensure_plugin_references_resolve(
        &[(&manifest, &config), (&dependency, &dependency_config)],
        Some(home.path()),
        &BTreeMap::new(),
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("pack base") && error.contains("acme/missing"),
        "{error}"
    );
}

fn acme_names(plugins: &[String]) -> Vec<&str> {
    plugins
        .iter()
        .map(|plugin| plugin.strip_prefix("acme/").unwrap())
        .collect()
}

fn reference_config(references: &[String]) -> PackConfig {
    serde_json::from_value(json!({
    "tools": [{"tools_id": "reference-tools", "node_did": OWNER,
            "integrations": {"plugins": references.iter()
                .map(|plugin| json!({"plugin": plugin})).collect::<Vec<_>>()}}],
    }))
    .unwrap()
}

#[test]
fn plugin_reference_availability_follows_the_lean_model() {
    gents_lean_vocab::families::contracts_pack_installation_reference_availability::replay(|i| {
        let home = tempfile::tempdir().unwrap();
        let root = plugin_pack_manifest("workflow", "documents", &acme_names(&i.root_ships));
        let dependency =
            plugin_pack_manifest("dependency", "documents", &acme_names(&i.dependency_ships));
        assert!((1..=2).contains(&i.references.len()));
        let root_config = reference_config(&i.references[0]);
        let mut dependency_config =
            reference_config(i.references.get(1).map_or(&[][..], |group| &group[..]));
        dependency_config.tools[0].tools_id = "dependency-tools".into();
        for plugin in acme_names(&i.installed) {
            let record: crate::plugin::store::InstalledPlugin = serde_json::from_value(json!({
                "namespace": "acme", "name": plugin, "version": "1.0.0",
                "digest": format!("sha256:{}", "a".repeat(64)), "language": "rust",
                "declaration": plugin_pack_manifest("installed", "plugins", &[plugin]).metadata.plugins[0],
            })).unwrap();
            crate::plugin::store::write_record(home.path(), &record).unwrap();
        }
        super::documents::ensure_plugin_references_resolve(
            &[(&root, &root_config), (&dependency, &dependency_config)],
            i.local.then_some(home.path()),
            &BTreeMap::new(),
        )
        .is_ok()
    });
}

#[nuclei::test]
async fn plugin_reference_removal_follows_the_lean_model() {
    let cases = nuclei::task::spawn_blocking(|| {
        gents_lean_vocab::families::contracts_pack_installation_reference_removal::cases()
    })
    .join()
    .await
    .unwrap();
    for case in cases {
        let (_directory, runtime, _node, access) =
            super::super::agent_bindings::tests::fixture().await;
        let owner = gents_store::identity::NodeIdentity::did(&runtime);
        let references = case.input.references.iter().flatten().collect::<Vec<_>>();
        let bindings = references
            .iter()
            .map(|_| gents_store::identity::provision_agent_identity(&runtime).unwrap())
            .collect::<Vec<_>>();
        let config: PackConfig = serde_json::from_value(json!({
"agents": bindings.iter().enumerate().map(|(index, binding)| json!({
                "agent_did": binding.agent_did, "creation_nonce": binding.creation_nonce, "node_did": owner,
                "context_id": format!("context-{index}"), "inference_profile_id": "profile"
            })).collect::<Vec<_>>(),
            "contexts": references.iter().enumerate().map(|(index, _)| json!({
                "context_id": format!("context-{index}"), "node_did": owner,
                "tools_id": format!("tools-{index}")
            })).collect::<Vec<_>>(),
            "tools": references.iter().enumerate().map(|(index, plugin)| json!({
                "tools_id": format!("tools-{index}"), "node_did": owner,
                "integrations": {"plugins": [{"plugin": plugin}]}
            })).collect::<Vec<_>>(),
        }))
        .unwrap();
        let mut pack_identity = identity("1");
        pack_identity.plugins.clear();
        super::super::install_pack_documents(
            &access,
            owner,
            &pack_identity,
            &config,
            DriftPolicy::Refuse,
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await
        .unwrap();
        let removed: std::collections::BTreeSet<String> = case
            .input
            .root_ships
            .iter()
            .chain(&case.input.dependency_ships)
            .cloned()
            .collect();
        let removal = super::ensure_plugins_unreferenced(&access, owner, &removed).await;
        case.check(removal.is_ok());
    }
}

#[nuclei::test]
async fn plugin_store_record_retention_follows_the_lean_model() {
    let cases = nuclei::task::spawn_blocking(|| {
        gents_lean_vocab::families::contracts_pack_installation_store_record_retention::cases()
    })
    .join()
    .await
    .unwrap();
    for case in cases {
        let access = access().await;
        let home = tempfile::tempdir().unwrap();
        let mut pack = identity("1");
        if case.input.root_ships.is_empty() {
            pack.plugins.clear();
        }
        record_plugin_store_change(
            &access,
            OWNER,
            home.path(),
            "acme/demo",
            Some(&pack),
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await
        .unwrap();
        let recorded = |access: ConfigAccess| async move {
            !access
                .execute("{ PackInstallation { _docID } }")
                .await
                .unwrap()["data"]["PackInstallation"]
                .as_array()
                .unwrap()
                .is_empty()
        };
        assert!(recorded(access.clone()).await);
        record_plugin_store_change(
            &access,
            OWNER,
            home.path(),
            "acme/demo",
            None,
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await
        .unwrap();
        let retain_notification_record = recorded(access.clone()).await;
        super::super::record_plugin_retirement_as(
            &access,
            OWNER,
            None,
            home.path(),
            "acme/demo",
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await
        .unwrap();
        let retain_retired_record = recorded(access.clone()).await;
        case.check(
            gents_lean_vocab::families::contracts_pack_installation_store_record_retention::RetentionObservation {
                retain_notification_record,
                retain_retired_record,
            },
        );
    }
}

#[nuclei::test]
async fn plugin_removal_does_not_treat_dangling_scope_as_no_references() {
    let (_directory, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
    let owner = gents_store::identity::NodeIdentity::did(&runtime);
    let binding = gents_store::identity::provision_agent_identity(&runtime).unwrap();
    let removed = BTreeSet::from(["acme/echo".to_owned()]);
    let input = json!({"agent_did":binding.agent_did, "creation_nonce":binding.creation_nonce,
        "node_did":owner, "context_id":"missing", "inference_profile_id":"profile"});
    access
        .transact_write("test.dangling_plugin_scope", |txn| {
            let input = &input;
            Box::pin(async move {
                txn.execute_client_signed_create(
                "mutation($input: AgentMutationInputArg!) { create_Agent(input: $input) {_docID} }",
                &json!({"input":input}), gents_protocol::schemas::AGENT,
            ).await.map(|_| ())
            })
        })
        .await
        .unwrap();
    let missing_context = ensure_plugins_unreferenced(&access, owner, &removed)
        .await
        .unwrap_err();
    assert!(missing_context.to_string().contains("missing context"));
    let input = json!({"context_id":"missing", "node_did":owner, "tools_id":"absent"});
    let created = access.transact_write("test.dangling_plugin_tools", |txn| {
        let input = &input;
        Box::pin(async move {
            txn.execute_client_signed_create(
                "mutation($input: AgentContextMutationInputArg!) { create_AgentContext(input: $input) {_docID} }",
                &json!({"input":input}), gents_protocol::schemas::AGENT_CONTEXT,
            ).await
        })
    }).await.unwrap();
    let doc = gents_store::graphql::created_doc_id(&created, "AgentContext").unwrap();
    let missing_tools = ensure_plugins_unreferenced(&access, owner, &removed)
        .await
        .unwrap_err();
    assert!(missing_tools.to_string().contains("missing Tools"));
    access.transact_write("test.no_plugin_scope", |txn| {
        let doc = &doc;
        Box::pin(async move {
            let mutation = format!("mutation($input: AgentContextMutationInputArg!) {{ update_AgentContext(docID: \"{}\", input: $input) {{_docID}} }}",
                gents_store::graphql::escape_graphql_string(doc));
            txn.execute_client_signed_update(&mutation, &json!({"input":{"tools_id":null}}),
                gents_protocol::schemas::AGENT_CONTEXT).await.map(|_| ())
        })
    }).await.unwrap();
    ensure_plugins_unreferenced(&access, owner, &removed)
        .await
        .unwrap();
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn pinned_plugin_references_match_executable_model_before_install_or_update() {
    let cases = nuclei::task::spawn_blocking(|| {
        gents_lean_vocab::families::contracts_pack_installation_pin_prepare::cases::<String>()
    })
    .join()
    .await
    .unwrap();
    let bytes = crate::plugin::test_fixtures::build_plugin_afb(
        &crate::plugin::test_fixtures::constant_output_wat(br#"{"ok":true}"#),
    );
    let digest = format!(
        "sha256:{}",
        crate::plugin::store::content_digest_hex(&bytes)
    );
    let other = format!("sha256:{}", "b".repeat(64));
    for case in cases {
        let home = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let shipped = case.input.source == "shipped";
        let manifest = plugin_pack_manifest(
            "pin_fixture",
            "documents",
            if shipped { &["web_search"] } else { &[] },
        );
        std::fs::write(
            dir.path().join("manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        std::fs::write(dir.path().join("README.md"), "fixture").unwrap();
        std::fs::write(dir.path().join("config.json"), "{}").unwrap();
        if shipped {
            std::fs::create_dir_all(dir.path().join("plugins")).unwrap();
            std::fs::write(dir.path().join("plugins/web_search.afb"), &bytes).unwrap();
        } else {
            let record: crate::plugin::store::InstalledPlugin = serde_json::from_value(json!({
                "namespace": "acme", "name": "web_search", "version": "1.0.0",
                "digest": digest, "language": "rust",
                "declaration": plugin_pack_manifest("web", "plugins", &["web_search"]).metadata.plugins[0],
            })).unwrap();
            crate::plugin::store::write_record(home.path(), &record).unwrap();
        }
        let (packed, _) = crate::pack::archive::pack_dir(dir.path()).unwrap();
        let archive = crate::pack::archive::PackArchive::from_bytes(&packed).unwrap();
        let mut config = config_naming_plugin("acme/web_search");
        let plugin = &mut config.tools[0]
            .integrations
            .as_mut()
            .unwrap()
            .plugins
            .as_mut()
            .unwrap()[0];
        plugin.digest = case.input.pin.as_deref().map(|pin| {
            if pin == "a" {
                digest.clone()
            } else {
                other.clone()
            }
        });
        let (node, access) = dependency_fixture().await;
        let previous: PackConfig = serde_json::from_value(json!({
        "tools": [{"tools_id": "existing", "node_did": OWNER}]
        }))
        .unwrap();
        let identity = PackIdentity::new(archive.manifest(), archive.digest(), Vec::new());
        assert_eq!(case.input.actual, "a");
        let mut accepted = Vec::new();
        for update in [false, true] {
            if update {
                super::super::install_pack_documents(
                    &access,
                    OWNER,
                    &identity,
                    &previous,
                    DriftPolicy::Refuse,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
                .unwrap();
            }
            let before = access
                .execute(
                    "{Tools {tools_id integrations} PackInstallation {coordinate version digest}}",
                )
                .await
                .unwrap();
            let result = prepare_document_pack_install(
                &crate::pack::InstallTarget {
                    access: &access,
                    owner: OWNER,
                    plugin_home: Some(&crate::plugin::store::StoreWriter::Offline(
                        home.path().to_owned(),
                    )),
                },
                archive.manifest(),
                &config,
                Some(&archive),
                &crate::pack::PackGraphInputs {
                    dependencies: &[],
                    requested: &crate::pack::PackInferenceBindings::new(),
                    environment: &|_| None,
                    overrides: &Default::default(),
                },
                crate::pack::InstalledVia::Operator,
            )
            .await;
            accepted.push(result.is_ok());
            if result.is_err() {
                let after = access.execute("{Tools {tools_id integrations} PackInstallation {coordinate version digest}}").await.unwrap();
                assert_eq!(
                    after, before,
                    "refused pin cannot change installed documents (update={update})"
                );
            }
        }
        node.shutdown().await.expect("node shutdown");
        assert_eq!(accepted[0], accepted[1], "{:?}", case.input);
        case.check(accepted[0]);
    }
}

#[nuclei::test]
async fn failed_transaction_begin_restores_the_previous_plugin_record() {
    let home = tempfile::tempdir().unwrap();
    let (node, access) = dependency_fixture().await;
    let manifest = plugin_pack_manifest("begin_failure", "documents", &["web_search"]);
    let old = crate::plugin::test_fixtures::build_plugin_afb(
        &crate::plugin::test_fixtures::constant_output_wat(br#"{"version":1}"#),
    );
    let new = crate::plugin::test_fixtures::build_plugin_afb(
        &crate::plugin::test_fixtures::constant_output_wat(br#"{"version":2}"#),
    );
    let config: PackConfig = serde_json::from_value(json!({})).unwrap();
    let bindings = crate::pack::PackInferenceBindings::new();
    let assets = |bytes| BTreeMap::from([("plugins/web_search.afb".to_owned(), bytes)]);
    super::documents::install_documents_with_plugins(
        &crate::pack::InstallTarget {
            access: &access,
            owner: OWNER,
            plugin_home: Some(&crate::plugin::store::StoreWriter::Offline(
                home.path().to_owned(),
            )),
        },
        &manifest,
        &format!("sha256:{}", "1".repeat(64)),
        &config,
        DriftPolicy::Refuse,
        assets(old),
        &bindings,
    )
    .await
    .unwrap();
    let before = crate::plugin::store::read_record(home.path(), "acme", "web_search").unwrap();
    node.shutdown().await.expect("node shutdown");
    let error = super::documents::install_documents_with_plugins(
        &crate::pack::InstallTarget {
            access: &access,
            owner: OWNER,
            plugin_home: Some(&crate::plugin::store::StoreWriter::Offline(
                home.path().to_owned(),
            )),
        },
        &manifest,
        &format!("sha256:{}", "2".repeat(64)),
        &config,
        DriftPolicy::Refuse,
        assets(new),
        &bindings,
    )
    .await
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("transaction was rejected"),
        "{error:#}"
    );
    assert_eq!(
        crate::plugin::store::read_record(home.path(), "acme", "web_search").unwrap(),
        before
    );
}

#[nuclei::test]
async fn plugin_update_rolls_back_files_when_surviving_pin_rejects_and_accepts_updated_pin() {
    let home = tempfile::tempdir().unwrap();
    let (_directory, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
    let owner = gents_store::identity::NodeIdentity::did(&runtime);
    let binding = gents_store::identity::provision_agent_identity(&runtime).unwrap();
    let manifest = plugin_pack_manifest("pin_fixture", "documents", &["web_search"]);
    let old_bytes = crate::plugin::test_fixtures::build_plugin_afb(
        &crate::plugin::test_fixtures::constant_output_wat(br#"{"version":1}"#),
    );
    let new_bytes = crate::plugin::test_fixtures::build_plugin_afb(
        &crate::plugin::test_fixtures::constant_output_wat(br#"{"version":2}"#),
    );
    let old_digest = format!(
        "sha256:{}",
        crate::plugin::store::content_digest_hex(&old_bytes)
    );
    let new_digest = format!(
        "sha256:{}",
        crate::plugin::store::content_digest_hex(&new_bytes)
    );
    let empty: PackConfig = serde_json::from_value(json!({})).unwrap();
    let assets = |bytes: Vec<u8>| BTreeMap::from([("plugins/web_search.afb".to_owned(), bytes)]);
    let bindings = crate::pack::PackInferenceBindings::new();
    let initial = super::documents::install_documents_with_plugins(
        &crate::pack::InstallTarget {
            access: &access,
            owner,
            plugin_home: Some(&crate::plugin::store::StoreWriter::Offline(
                home.path().to_owned(),
            )),
        },
        &manifest,
        &format!("sha256:{}", "1".repeat(64)),
        &empty,
        DriftPolicy::Refuse,
        assets(old_bytes),
        &bindings,
    )
    .await
    .unwrap();
    assert_eq!(initial.1[0].digest, old_digest);
    let external: PackConfig = serde_json::from_value(json!({
"agents": [{"agent_did": binding.agent_did, "creation_nonce": binding.creation_nonce, "node_did": owner, "context_id": "survivor-context", "inference_profile_id": "profile"}],
        "contexts": [{"context_id": "survivor-context", "node_did": owner, "tools_id": "survivor-tools"}],
        "tools": [{"tools_id": "survivor-tools", "node_did": owner,
            "integrations": {"plugins": [{"plugin": "acme/web_search", "digest": old_digest}]}}],
    })).unwrap();
    install_owned(&access, owner, "1", &external, DriftPolicy::Refuse)
        .await
        .unwrap();
    let before = crate::plugin::store::read_record(home.path(), "acme", "web_search").unwrap();
    let before_docs = access
        .execute(
            "{Agent {agent_did} Tools {tools_id integrations} PackInstallation {coordinate digest}}",
        )
        .await
        .unwrap();
    let rejected = super::documents::install_documents_with_plugins(
        &crate::pack::InstallTarget {
            access: &access,
            owner,
            plugin_home: Some(&crate::plugin::store::StoreWriter::Offline(
                home.path().to_owned(),
            )),
        },
        &manifest,
        &format!("sha256:{}", "2".repeat(64)),
        &empty,
        DriftPolicy::Refuse,
        assets(new_bytes.clone()),
        &bindings,
    )
    .await
    .unwrap_err();
    assert!(
        format!("{rejected:#}").contains(&binding.agent_did),
        "{rejected:#}"
    );
    assert_eq!(
        crate::plugin::store::read_record(home.path(), "acme", "web_search").unwrap(),
        before
    );
    assert_eq!(access.execute("{Agent {agent_did} Tools {tools_id integrations} PackInstallation {coordinate digest}}").await.unwrap(), before_docs);
    let updated: PackConfig = serde_json::from_value(json!({
    "tools": [{"tools_id": "survivor-tools", "node_did": owner,
            "integrations": {"plugins": [{"plugin": "acme/web_search", "digest": new_digest}]}}],
    }))
    .unwrap();
    let updated = super::super::provenance::stamp_pack_origin(&manifest, &updated).unwrap();
    let accepted = super::documents::install_documents_with_plugins(
        &crate::pack::InstallTarget {
            access: &access,
            owner,
            plugin_home: Some(&crate::plugin::store::StoreWriter::Offline(
                home.path().to_owned(),
            )),
        },
        &manifest,
        &format!("sha256:{}", "2".repeat(64)),
        &updated,
        DriftPolicy::Overwrite,
        assets(new_bytes),
        &bindings,
    )
    .await;
    accepted.unwrap();
    assert_eq!(
        crate::plugin::store::read_record(home.path(), "acme", "web_search")
            .unwrap()
            .digest,
        new_digest
    );
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn cancelling_pack_install_caller_does_not_cancel_owned_commit() {
    let home = tempfile::tempdir().unwrap();
    let (node, access) = dependency_fixture().await;
    let manifest = plugin_pack_manifest("cancelled_caller", "documents", &["web_search"]);
    let bytes = crate::plugin::test_fixtures::build_plugin_afb(
        &crate::plugin::test_fixtures::constant_output_wat(br#"{"ok":true}"#),
    );
    let expected = format!(
        "sha256:{}",
        crate::plugin::store::content_digest_hex(&bytes)
    );
    let config: PackConfig = serde_json::from_value(json!({})).unwrap();
    let reached = Arc::new(nuclei::sync::Notify::new());
    let release = Arc::new(nuclei::sync::Notify::new());
    let completed = Arc::new(nuclei::sync::Notify::new());
    super::documents::InstallationPause {
        coordinate: "acme/cancelled_caller".into(),
        reached: reached.clone(),
        release: release.clone(),
        completed: completed.clone(),
    }
    .arm();
    let home_path = home.path().to_owned();
    let child_access = access.clone();
    let caller = nuclei::spawn(async move {
        super::documents::install_documents_with_plugins(
            &crate::pack::InstallTarget {
                access: &child_access,
                owner: OWNER,
                plugin_home: Some(&crate::plugin::store::StoreWriter::Offline(
                    home_path.to_owned(),
                )),
            },
            &manifest,
            &format!("sha256:{}", "3".repeat(64)),
            &config,
            DriftPolicy::Refuse,
            BTreeMap::from([("plugins/web_search.afb".to_owned(), bytes)]),
            &crate::pack::PackInferenceBindings::new(),
        )
        .await
    });
    nuclei::time::timeout(std::time::Duration::from_secs(10), reached.notified())
        .await
        .expect("plugin publication did not reach the transaction gate");
    caller.abort();
    assert!(caller.join().await.unwrap_err().is_cancelled());
    release.notify_one();
    nuclei::time::timeout(std::time::Duration::from_secs(10), completed.notified())
        .await
        .expect("owned installation did not complete");
    assert_eq!(
        crate::plugin::store::read_record(home.path(), "acme", "web_search")
            .unwrap()
            .digest,
        expected
    );
    assert!(
        super::read_installed_pack(&access, OWNER, "acme/cancelled_caller")
            .await
            .unwrap()
            .is_some()
    );
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn cancelling_pack_documents_caller_does_not_restore_owned_plugin_commit() {
    let home = tempfile::tempdir().unwrap();
    let (node, access) = dependency_fixture().await;
    let manifest = plugin_pack_manifest("cancelled_documents_caller", "documents", &["web_search"]);
    let bytes = crate::plugin::test_fixtures::build_plugin_afb(
        &crate::plugin::test_fixtures::constant_output_wat(br#"{"ok":true}"#),
    );
    let expected = format!(
        "sha256:{}",
        crate::plugin::store::content_digest_hex(&bytes)
    );
    let config: PackConfig = serde_json::from_value(json!({})).unwrap();
    let reached = Arc::new(nuclei::sync::Notify::new());
    let release = Arc::new(nuclei::sync::Notify::new());
    let completed = Arc::new(nuclei::sync::Notify::new());
    super::documents::InstallationPause {
        coordinate: "acme/cancelled_documents_caller".into(),
        reached: reached.clone(),
        release: release.clone(),
        completed: completed.clone(),
    }
    .arm();
    let home_path = home.path().to_owned();
    let child_access = access.clone();
    let caller = nuclei::spawn(async move {
        let pack = PackIdentity::new(&manifest, format!("sha256:{}", "4".repeat(64)), Vec::new());
        crate::pack::install_pack_documents_with_plugins(
            &crate::pack::InstallTarget {
                access: &child_access,
                owner: OWNER,
                plugin_home: Some(&crate::plugin::store::StoreWriter::Offline(home_path)),
            },
            &pack,
            &config,
            crate::pack::ShippedPlugins {
                manifest: &manifest,
                assets: BTreeMap::from([("plugins/web_search.afb".to_owned(), bytes)]),
                bindings: &crate::pack::PackInferenceBindings::new(),
                variables: BTreeMap::new(),
                consent: false,
                held_user: None,
            },
            DocumentGraphPolicy {
                drift: DriftPolicy::Refuse,
                profiles: &gents_inference::resolved::ProviderProfilePolicy,
            },
        )
        .await
    });
    reached.notified().await;
    caller.abort();
    assert!(caller.join().await.unwrap_err().is_cancelled());
    release.notify_one();
    completed.notified().await;
    assert_eq!(
        crate::plugin::store::read_record(home.path(), "acme", "web_search")
            .unwrap()
            .digest,
        expected
    );
    let installed = super::read_installed_pack(&access, OWNER, "acme/cancelled_documents_caller")
        .await
        .unwrap()
        .expect("the owned task committed the pack's record");
    assert_eq!(installed.digest, format!("sha256:{}", "4".repeat(64)));
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn staging_returns_plugin_records_as_their_slots_were_bound() {
    let home = tempfile::tempdir().unwrap();
    let mut manifest = plugin_pack_manifest("bound_stage", "plugins", &["web_search"]);
    manifest.metadata.plugins[0].model_slot = Some("helper".to_owned());
    let bytes = nuclei::task::spawn_blocking(|| {
        crate::plugin::test_fixtures::build_plugin_afb(
            &crate::plugin::test_fixtures::constant_output_wat(br#"{"ok":true}"#),
        )
    })
    .join()
    .await
    .unwrap();
    let stage = crate::plugin::install::stage_pack_graph(
        &crate::plugin::store::StoreWriter::Offline(home.path().to_owned()),
        vec![crate::plugin::install::PluginStageInput {
            manifest,
            digest: format!("sha256:{}", "5".repeat(64)),
            assets: BTreeMap::from([("plugins/web_search.afb".to_owned(), bytes)]),
            bindings: BTreeMap::from([("helper".to_owned(), "profile".to_owned())]),
            variables: BTreeMap::new(),
        }],
        false,
        OWNER,
        gents_store::drop_cleanup::DropCleanup::on(gents_store::test_support::test_edge()),
    )
    .await
    .unwrap();
    assert_eq!(
        stage.installed[0].model_binding,
        Some(crate::plugin::model_binding::ModelBinding {
            node_did: OWNER.to_owned(),
            profile_id: "profile".to_owned(),
        })
    );
    assert_eq!(
        stage.installed,
        [crate::plugin::store::read_record(home.path(), "acme", "web_search").unwrap()]
    );
    stage.finish(true).await.unwrap();
}

#[nuclei::test]
async fn dependency_and_root_pin_update_commit_as_one_graph() {
    use super::documents::{install_document_graph, DocumentPackStage};
    let home = tempfile::tempdir().unwrap();
    let (_directory, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
    let owner = gents_store::identity::NodeIdentity::did(&runtime);
    let binding = gents_store::identity::provision_agent_identity(&runtime).unwrap();
    let dependency = plugin_pack_manifest("pin_dependency", "documents", &["web_search"]);
    let root = plugin_pack_manifest("demo", "documents", &[]);
    let old_bytes = crate::plugin::test_fixtures::build_plugin_afb(
        &crate::plugin::test_fixtures::constant_output_wat(br#"{"version":1}"#),
    );
    let new_bytes = crate::plugin::test_fixtures::build_plugin_afb(
        &crate::plugin::test_fixtures::constant_output_wat(br#"{"version":2}"#),
    );
    let old_digest = format!(
        "sha256:{}",
        crate::plugin::store::content_digest_hex(&old_bytes)
    );
    let new_digest = format!(
        "sha256:{}",
        crate::plugin::store::content_digest_hex(&new_bytes)
    );
    let empty: PackConfig = serde_json::from_value(json!({})).unwrap();
    let root_config = |pin: &str| {
        let config = serde_json::from_value::<PackConfig>(json!({
"agents": [{"agent_did": binding.agent_did, "creation_nonce": binding.creation_nonce, "node_did":owner,"context_id":"graph-context","inference_profile_id":"profile"}],
        "contexts": [{"context_id":"graph-context", "node_did":owner,"tools_id":"graph-tools"}],
        "tools": [{"tools_id":"graph-tools", "node_did":owner,"integrations":{"plugins":[{"plugin":"acme/web_search","digest":pin}]}}]
    })).unwrap();
        super::super::provenance::stamp_pack_origin(&root, &config).unwrap()
    };
    let stage = |manifest: &crate::pack::PackManifest,
                 digest: &str,
                 config: PackConfig,
                 bytes: Option<Vec<u8>>,
                 dependencies: Vec<String>| DocumentPackStage {
        installation_doc_id: None,
        agent_bindings: BTreeMap::new(),
        manifest: manifest.clone(),
        digest: format!("sha256:{}", digest.repeat(64)),
        collections: Vec::new(),
        config,
        assets: bytes
            .map(|bytes| BTreeMap::from([("plugins/web_search.afb".to_owned(), bytes)]))
            .unwrap_or_default(),
        bindings: Default::default(),
        dependencies,
        explicit: true,
        source: None,
        snapshot: None,
        variables: None,
        reconfigure: false,
        reuse_plugins: false,
        pin_migration: None,
        installer_root_tools: Vec::new(),
    };
    let initial = vec![
        stage(&dependency, "1", empty.clone(), Some(old_bytes), vec![]),
        stage(
            &root,
            "1",
            root_config(&old_digest),
            None,
            vec!["acme/pin_dependency".into()],
        ),
    ];
    install_document_graph(
        &access,
        owner,
        initial,
        documents::DocumentGraphPolicy {
            drift: DriftPolicy::Refuse,
            profiles: &gents_inference::resolved::ProviderProfilePolicy,
        },
        Some(&crate::plugin::store::StoreWriter::Offline(
            home.path().to_owned(),
        )),
        false,
        None,
    )
    .await
    .unwrap();
    let replacement = vec![
        stage(&dependency, "2", empty, Some(new_bytes), vec![]),
        stage(
            &root,
            "2",
            root_config(&new_digest),
            None,
            vec!["acme/pin_dependency".into()],
        ),
    ];
    install_document_graph(
        &access,
        owner,
        replacement,
        documents::DocumentGraphPolicy {
            drift: DriftPolicy::Refuse,
            profiles: &gents_inference::resolved::ProviderProfilePolicy,
        },
        Some(&crate::plugin::store::StoreWriter::Offline(
            home.path().to_owned(),
        )),
        false,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        crate::plugin::store::read_record(home.path(), "acme", "web_search")
            .unwrap()
            .digest,
        new_digest
    );
    let rows = access
        .execute("{Tools(filter: {tools_id: {_eq: \"graph-tools\"}}) {integrations}}")
        .await
        .unwrap();
    assert_eq!(
        rows["data"]["Tools"][0]["integrations"]["plugins"][0]["digest"],
        new_digest
    );
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn installed_plugin_pin_is_rechecked_at_graph_commit() {
    let cases =
        nuclei::task::spawn_blocking(|| {
            gents_lean_vocab::families::contracts_pack_installation_pin_installed_commit::cases::<
                String,
            >()
        })
        .join()
        .await
        .unwrap();
    for case in cases {
        let home = tempfile::tempdir().unwrap();
        let (node, access) = dependency_fixture().await;
        let (_source, _, old_archive) =
            crate::pack::plugin_lifecycle::tests::fixture("1.0.0", false);
        crate::pack::plugin_lifecycle::install(
            home.path(),
            &old_archive,
            false,
            crate::pack::plugin_lifecycle::PluginSlotBindings {
                owner: None,
                bindings: &BTreeMap::new(),
            },
            crate::pack::InstalledVia::Operator,
            crate::pack::PackSource::Local { file_name: None },
            |_, _| async { Ok(()) },
        )
        .await
        .unwrap();
        let old = crate::plugin::store::read_record(home.path(), "fixture", "native_echo").unwrap();
        let (updated_dir, _, _) = crate::pack::plugin_lifecycle::tests::fixture("2.0.0", false);
        std::fs::write(
            updated_dir.path().join("source/plugins/native_echo.afb"),
            crate::plugin::test_fixtures::build_plugin_afb(
                &crate::plugin::test_fixtures::constant_output_wat(br#"{"changed":true}"#),
            ),
        )
        .unwrap();
        let (packed, _) =
            crate::pack::archive::pack_dir(&updated_dir.path().join("source")).unwrap();
        let updated = crate::pack::archive::PackArchive::from_bytes(&packed).unwrap();
        crate::pack::plugin_lifecycle::install(
            home.path(),
            &updated,
            false,
            crate::pack::plugin_lifecycle::PluginSlotBindings {
                owner: None,
                bindings: &BTreeMap::new(),
            },
            crate::pack::InstalledVia::Operator,
            crate::pack::PackSource::Local { file_name: None },
            |_, _| async { Ok(()) },
        )
        .await
        .unwrap();
        let current =
            crate::plugin::store::read_record(home.path(), "fixture", "native_echo").unwrap();
        assert_ne!(old.digest, current.digest);
        assert_eq!(case.input.actual, "a");
        let pin = case.input.pin.as_deref().map(|pin| {
            if pin == "a" {
                current.digest.clone()
            } else {
                old.digest.clone()
            }
        });
        let config: PackConfig = serde_json::from_value(json!({
"tools": [{"tools_id":"stale-pin", "node_did":OWNER,"integrations":{"plugins":[{"plugin":"fixture/native_echo","digest":pin}]}}]
        })).unwrap();
        let manifest = plugin_pack_manifest("stale_pin", "documents", &[]);
        let result = super::documents::install_documents_with_plugins(
            &crate::pack::InstallTarget {
                access: &access,
                owner: OWNER,
                plugin_home: Some(&crate::plugin::store::StoreWriter::Offline(
                    home.path().to_owned(),
                )),
            },
            &manifest,
            &format!("sha256:{}", "4".repeat(64)),
            &config,
            DriftPolicy::Refuse,
            BTreeMap::new(),
            &BTreeMap::new(),
        )
        .await;
        assert_eq!(
            crate::plugin::store::read_record(home.path(), "fixture", "native_echo").unwrap(),
            current
        );
        let rows = access
            .execute("{Tools(filter:{tools_id:{_eq:\"stale-pin\"}}){tools_id}}")
            .await
            .unwrap();
        assert_eq!(
            rows["data"]["Tools"].as_array().unwrap().is_empty(),
            result.is_err(),
            "{result:?}"
        );
        node.shutdown().await.expect("node shutdown");
        case.check(result.is_ok());
    }
}

#[nuclei::test]
async fn installed_plugin_pin_stays_locked_through_document_commit() {
    let home = tempfile::tempdir().unwrap();
    let (_directory, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
    let owner = gents_store::identity::NodeIdentity::did(&runtime).to_owned();
    let binding = gents_store::identity::provision_agent_identity(&runtime).unwrap();
    let (_source, _, old_archive) = crate::pack::plugin_lifecycle::tests::fixture("1.0.0", false);
    crate::pack::plugin_lifecycle::install(
        home.path(),
        &old_archive,
        false,
        crate::pack::plugin_lifecycle::PluginSlotBindings {
            owner: None,
            bindings: &BTreeMap::new(),
        },
        crate::pack::InstalledVia::Operator,
        crate::pack::PackSource::Local { file_name: None },
        |_, _| async { Ok(()) },
    )
    .await
    .unwrap();
    let old = crate::plugin::store::read_record(home.path(), "fixture", "native_echo").unwrap();
    let manifest = plugin_pack_manifest("installed_pin", "documents", &[]);
    let config: PackConfig = serde_json::from_value(json!({
"agents": [{"agent_did":binding.agent_did, "creation_nonce":binding.creation_nonce, "node_did":owner,"context_id":"pin-context","inference_profile_id":"profile"}],
        "contexts": [{"context_id":"pin-context", "node_did":owner,"tools_id":"pin-tools"}],
        "tools": [{"tools_id":"pin-tools", "node_did":owner,"integrations":{"plugins":[{"plugin":"fixture/native_echo","digest":old.digest}]}}]
    })).unwrap();
    let reached = Arc::new(nuclei::sync::Notify::new());
    let release = Arc::new(nuclei::sync::Notify::new());
    let completed = Arc::new(nuclei::sync::Notify::new());
    super::documents::InstallationPause {
        coordinate: "acme/installed_pin".into(),
        reached: reached.clone(),
        release: release.clone(),
        completed,
    }
    .arm();
    let access_for_install = access.clone();
    let home_for_install = home.path().to_owned();
    let install_owner = owner.clone();
    let installer = nuclei::spawn(async move {
        super::documents::install_documents_with_plugins(
            &crate::pack::InstallTarget {
                access: &access_for_install,
                owner: &install_owner,
                plugin_home: Some(&crate::plugin::store::StoreWriter::Offline(
                    home_for_install.to_owned(),
                )),
            },
            &manifest,
            &format!("sha256:{}", "3".repeat(64)),
            &config,
            DriftPolicy::Refuse,
            BTreeMap::new(),
            &BTreeMap::new(),
        )
        .await
    });
    nuclei::time::timeout(std::time::Duration::from_secs(20), reached.notified())
        .await
        .unwrap();
    let (updated_dir, _, _) = crate::pack::plugin_lifecycle::tests::fixture("2.0.0", false);
    std::fs::write(
        updated_dir.path().join("source/plugins/native_echo.afb"),
        crate::plugin::test_fixtures::build_plugin_afb(
            &crate::plugin::test_fixtures::constant_output_wat(br#"{"changed":true}"#),
        ),
    )
    .unwrap();
    let (packed, _) = crate::pack::archive::pack_dir(&updated_dir.path().join("source")).unwrap();
    let updated = crate::pack::archive::PackArchive::from_bytes(&packed).unwrap();
    let notify_access = access.clone();
    let notify_home = home.path().to_owned();
    let notify_owner = owner.clone();
    let update = crate::pack::plugin_lifecycle::install_with_lease_wait(
        home.path(),
        &updated,
        false,
        crate::pack::plugin_lifecycle::PluginSlotBindings {
            owner: None,
            bindings: &BTreeMap::new(),
        },
        crate::pack::plugin_lifecycle::PluginInstallOrigin {
            installed_via: crate::pack::InstalledVia::Operator,
            source: crate::pack::PackSource::Local { file_name: None },
            lease_wait: std::time::Duration::from_millis(200),
            held: None,
        },
        move |identity, _| async move {
            super::record_plugin_store_change(
                &notify_access,
                &notify_owner,
                &notify_home,
                &identity.coordinate,
                Some(&identity),
                &gents_inference::resolved::ProviderProfilePolicy,
            )
            .await
        },
    )
    .await;
    let refused = update.expect_err("concurrent update must not change the locked store");
    assert!(
        crate::plugin::store::PublishedPluginReadError::error_chain_is_busy(&refused),
        "{refused:?}"
    );
    assert_eq!(
        crate::plugin::store::read_record(home.path(), "fixture", "native_echo").unwrap(),
        old
    );
    release.notify_one();
    installer.join().await.unwrap().unwrap();
    let notify_access = access.clone();
    let notify_home = home.path().to_owned();
    let notify_owner = owner.clone();
    let after_commit = crate::pack::plugin_lifecycle::install(
        home.path(),
        &updated,
        false,
        crate::pack::plugin_lifecycle::PluginSlotBindings {
            owner: None,
            bindings: &BTreeMap::new(),
        },
        crate::pack::InstalledVia::Operator,
        crate::pack::PackSource::Local { file_name: None },
        move |identity, _| async move {
            super::record_plugin_store_change(
                &notify_access,
                &notify_owner,
                &notify_home,
                &identity.coordinate,
                Some(&identity),
                &gents_inference::resolved::ProviderProfilePolicy,
            )
            .await
        },
    )
    .await;
    assert!(
        after_commit.is_err(),
        "the committed pin must reject the later update"
    );
    assert_eq!(
        crate::plugin::store::read_record(home.path(), "fixture", "native_echo").unwrap(),
        old
    );
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn standalone_plugin_update_restores_store_and_home_on_pin_conflict() {
    let home = tempfile::tempdir().unwrap();
    let (_directory, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
    let owner = gents_store::identity::NodeIdentity::did(&runtime).to_owned();
    let binding = gents_store::identity::provision_agent_identity(&runtime).unwrap();
    let (_source, _, old_archive) = crate::pack::plugin_lifecycle::tests::fixture("1.0.0", false);
    let (old_home, _) = crate::pack::plugin_lifecycle::install(
        home.path(),
        &old_archive,
        false,
        crate::pack::plugin_lifecycle::PluginSlotBindings {
            owner: None,
            bindings: &BTreeMap::new(),
        },
        crate::pack::InstalledVia::Operator,
        crate::pack::PackSource::Local { file_name: None },
        |_, _| async { Ok(()) },
    )
    .await
    .unwrap();
    let old = crate::plugin::store::read_record(home.path(), "fixture", "native_echo").unwrap();
    let external: PackConfig = serde_json::from_value(json!({
"agents": [{"agent_did":binding.agent_did, "creation_nonce":binding.creation_nonce, "node_did": owner, "context_id":"standalone-context", "inference_profile_id":"profile"}],
        "contexts": [{"context_id":"standalone-context", "node_did":owner,"tools_id":"standalone-tools"}],
        "tools": [{"tools_id":"standalone-tools", "node_did":owner, "integrations":{"plugins":[{"plugin":"fixture/native_echo","digest":old.digest}]}}]
    })).unwrap();
    install_owned(&access, &owner, "1", &external, DriftPolicy::Refuse)
        .await
        .unwrap();
    let (updated_dir, _, _) = crate::pack::plugin_lifecycle::tests::fixture("2.0.0", false);
    let changed = crate::plugin::test_fixtures::build_plugin_afb(
        &crate::plugin::test_fixtures::constant_output_wat(br#"{"changed":true}"#),
    );
    std::fs::write(
        updated_dir.path().join("source/plugins/native_echo.afb"),
        changed,
    )
    .unwrap();
    let (packed, _) = crate::pack::archive::pack_dir(&updated_dir.path().join("source")).unwrap();
    let updated = crate::pack::archive::PackArchive::from_bytes(&packed).unwrap();
    let notify_access = access.clone();
    let notify_home = home.path().to_owned();
    let notify_owner = owner.clone();
    let error = crate::pack::plugin_lifecycle::install(
        home.path(),
        &updated,
        false,
        crate::pack::plugin_lifecycle::PluginSlotBindings {
            owner: None,
            bindings: &BTreeMap::new(),
        },
        crate::pack::InstalledVia::Operator,
        crate::pack::PackSource::Local { file_name: None },
        move |identity, _| async move {
            super::record_plugin_store_change(
                &notify_access,
                &notify_owner,
                &notify_home,
                &identity.coordinate,
                Some(&identity),
                &gents_inference::resolved::ProviderProfilePolicy,
            )
            .await
        },
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains(&binding.agent_did), "{error:#}");
    assert_eq!(
        crate::plugin::store::read_record(home.path(), "fixture", "native_echo").unwrap(),
        old
    );
    assert_eq!(
        crate::pack::read_home_install(home.path(), "fixture/native_echo_pack")
            .unwrap()
            .unwrap(),
        old_home
    );
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn root_schema_rejection_publishes_no_dependency_schema() {
    let (_directory, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
    let (guards, _, _) = documents_dependency_pair(false, false);
    let dependency_root = guards[0].path().join("dependee_fixture");
    let root = guards[1].path().join("dependent_fixture");
    for (dir, filename, schema) in [
        (
            &dependency_root,
            "dependency.graphql",
            "type PackSchemaDependency { name: String }",
        ),
        (
            &root,
            "root.graphql",
            "type PackSchemaRoot { dependency: PackSchemaDependency }",
        ),
    ] {
        std::fs::create_dir_all(dir.join("schemas")).unwrap();
        std::fs::write(dir.join("schemas").join(filename), schema).unwrap();
        let path = dir.join("manifest.json");
        let mut manifest: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        manifest["assets"]
            .as_array_mut()
            .unwrap()
            .push(json!(format!("schemas/{filename}")));
        std::fs::write(path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    }
    let archive = |dir: &std::path::Path| {
        let (bytes, _) = crate::pack::archive::pack_dir(dir).unwrap();
        crate::pack::archive::PackArchive::from_bytes(&bytes).unwrap()
    };
    let dependency = archive(&dependency_root);
    let dependent = archive(&root);
    let error = try_install_dependent_with_dependee(
        &access,
        &node,
        &runtime,
        &dependency,
        &dependent,
        None,
    )
    .await
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("PackSchemaDependency"),
        "{error:#}"
    );
    assert!(
        node.get_collection("PackSchemaDependency")
            .unwrap()
            .is_none(),
        "dependency schema must not be published when root schema validation fails"
    );
    std::fs::write(
        root.join("schemas/root.graphql"),
        "type PackSchemaRoot { name: String }",
    )
    .unwrap();
    let corrected = archive(&root);
    install_dependent_with_dependee(&access, &node, &runtime, &dependency, &corrected, None).await;
    let result = access
        .execute("{PackSchemaDependency {_docID} PackSchemaRoot {_docID}}")
        .await
        .unwrap();
    assert!(result["data"]["PackSchemaDependency"].is_array());
    assert!(result["data"]["PackSchemaRoot"].is_array());
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn definitive_document_drift_rejection_restores_previously_pinned_plugin() {
    let home = tempfile::tempdir().unwrap();
    let (_directory, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
    let owner = gents_store::identity::NodeIdentity::did(&runtime);
    let binding = gents_store::identity::provision_agent_identity(&runtime).unwrap();
    let manifest = plugin_pack_manifest("drift_fixture", "documents", &["web_search"]);
    let old_bytes = crate::plugin::test_fixtures::build_plugin_afb(
        &crate::plugin::test_fixtures::constant_output_wat(br#"{"v":1}"#),
    );
    let new_bytes = crate::plugin::test_fixtures::build_plugin_afb(
        &crate::plugin::test_fixtures::constant_output_wat(br#"{"v":2}"#),
    );
    let pin = format!(
        "sha256:{}",
        crate::plugin::store::content_digest_hex(&old_bytes)
    );
    let config: PackConfig = serde_json::from_value(json!({
"agents": [{"agent_did": binding.agent_did, "creation_nonce": binding.creation_nonce, "node_did":owner,"context_id":"drift-context","inference_profile_id":"profile"}],
        "contexts": [{"context_id":"drift-context", "node_did":owner,"tools_id":"drift-tools"}],
        "tools": [{"tools_id":"drift-tools", "node_did":owner,"display_name":"original",
            "integrations":{"plugins":[{"plugin":"acme/web_search","digest":pin}]}}]
    })).unwrap();
    let assets = |bytes| BTreeMap::from([("plugins/web_search.afb".to_owned(), bytes)]);
    let bindings = crate::pack::PackInferenceBindings::new();
    super::documents::install_documents_with_plugins(
        &crate::pack::InstallTarget {
            access: &access,
            owner,
            plugin_home: Some(&crate::plugin::store::StoreWriter::Offline(
                home.path().to_owned(),
            )),
        },
        &manifest,
        &format!("sha256:{}", "1".repeat(64)),
        &config,
        DriftPolicy::Refuse,
        assets(old_bytes),
        &bindings,
    )
    .await
    .unwrap();
    edit_tools_owned(&access, owner, "drift-tools", "operator edit").await;
    let before = crate::plugin::store::read_record(home.path(), "acme", "web_search").unwrap();
    let docs = access.execute("{Tools(filter: {tools_id: {_eq: \"drift-tools\"}}) {display_name integrations} PackInstallation {coordinate digest}}").await.unwrap();
    let error = super::documents::install_documents_with_plugins(
        &crate::pack::InstallTarget {
            access: &access,
            owner,
            plugin_home: Some(&crate::plugin::store::StoreWriter::Offline(
                home.path().to_owned(),
            )),
        },
        &manifest,
        &format!("sha256:{}", "2".repeat(64)),
        &config,
        DriftPolicy::Refuse,
        assets(new_bytes),
        &bindings,
    )
    .await
    .unwrap_err();
    assert!(format!("{error:#}").contains("drift"), "{error:#}");
    assert_eq!(
        crate::plugin::store::read_record(home.path(), "acme", "web_search").unwrap(),
        before
    );
    assert_eq!(access.execute("{Tools(filter: {tools_id: {_eq: \"drift-tools\"}}) {display_name integrations} PackInstallation {coordinate digest}}").await.unwrap(), docs);
    node.shutdown().await.expect("node shutdown");
}

#[test]
fn staging_ignores_schema_patches_but_collects_sdl_and_plugin_assets() {
    let mut manifest = plugin_pack_manifest("staging_patch", "documents", &["web_search"]);
    manifest.metadata.assets.extend([
        "schemas/base.graphql".to_owned(),
        "schemas/add-field.patch.json".to_owned(),
        "schemas/other.json-patch".to_owned(),
    ]);
    let paths = crate::plugin::install::stage_asset_paths(&manifest).unwrap();
    assert!(paths.contains("schemas/base.graphql"));
    assert!(paths.contains("plugins/web_search.afb"));
    assert!(!paths.contains("schemas/add-field.patch.json"));
    assert!(!paths.contains("schemas/other.json-patch"));
    assert!(crate::pack::document_pack_schema_paths(&manifest).is_err());
}

#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn committed_ack_timeout_retains_staged_plugin_records() {
    let home = tempfile::tempdir().unwrap();
    let manifest = plugin_pack_manifest("ack_timeout", "documents", &["web_search"]);
    let bytes = nuclei::task::spawn_blocking(|| {
        crate::plugin::test_fixtures::build_plugin_afb(
            &crate::plugin::test_fixtures::constant_output_wat(br#"{"version":2}"#),
        )
    })
    .join()
    .await
    .unwrap();
    let expected_digest = format!(
        "sha256:{}",
        crate::plugin::store::content_digest_hex(&bytes)
    );
    let stage = crate::plugin::install::stage_pack_graph(
        &crate::plugin::store::StoreWriter::Offline(home.path().to_owned()),
        vec![crate::plugin::install::PluginStageInput {
            manifest,
            digest: format!("sha256:{}", "2".repeat(64)),
            assets: BTreeMap::from([("plugins/web_search.afb".to_owned(), bytes)]),
            bindings: BTreeMap::new(),
            variables: BTreeMap::new(),
        }],
        false,
        OWNER,
        gents_store::drop_cleanup::DropCleanup::on(gents_store::test_support::test_edge()),
    )
    .await
    .unwrap();
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .unwrap(),
    );
    let access = ConfigAccess::local(node.clone());
    access
        .add_collection("type AckProbe { value: String }")
        .await
        .unwrap();
    let reached = Arc::new(nuclei::sync::Notify::new());
    let mut write = Box::pin(
        gents_store::config_client::ConfigApplyTxn::with_embedded_commit_ack_pause(
            reached.clone(),
            access.transact_write_with_finality("test.pack.ack_timeout", |txn| {
                Box::pin(async move {
                    txn.execute(
                        "mutation { create_AckProbe(input: {value: \"committed\"}) { _docID } }",
                    )
                    .await?;
                    Ok::<_, anyhow::Error>(())
                })
            }),
        ),
    );
    nuclei::select! {
        () = reached.notified() => {},
        result = &mut write => panic!("commit did not reach acknowledgement pause: {result:?}"),
    }
    nuclei::time::pause();
    nuclei::time::advance(gents_store::config_client::EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT)
        .await;
    nuclei::time::resume();
    let error = write.await.unwrap_err();
    let cases = nuclei::task::spawn_blocking(|| {
        gents_lean_vocab::families::contracts_pack_installation_finality_staged_plugin::cases::<
            String,
        >()
    })
    .join()
    .await
    .unwrap();
    for case in cases {
        assert_eq!(case.input.attempts, ["unknown_commit"]);
        case.check(
            gents_lean_vocab::families::contracts_pack_installation_finality_staged_plugin::FinalityOutput {
                unconfirmed: error.unconfirmed,
            },
        );
    }
    stage.finish(error.unconfirmed).await.unwrap();
    assert_eq!(
        crate::plugin::store::read_record(home.path(), "acme", "web_search")
            .unwrap()
            .digest,
        expected_digest
    );
    let rows = access.execute("{ AckProbe { value } }").await.unwrap();
    assert_eq!(rows["data"]["AckProbe"], json!([{"value":"committed"}]));
    node.shutdown().await.expect("node shutdown");
}

#[nuclei::test]
async fn client_signs_pack_installation_record_and_dependency_updates() -> Result<()> {
    use gents_store::identity::NodeIdentity as _;

    let directory = tempfile::tempdir()?;
    let key_path = directory.path().join("client.key");
    let actor = nuclei::task::spawn_blocking(move || {
        gents_store::identity::KeyIdentity::load_or_create(key_path, None)
    })
    .await?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let node = Arc::new(
        defra_node::Node::builder()
            .with_node_identity_did(actor.did())
            .with_node_acp_owner(actor.did().to_owned())
            .with_http(defra_node::HttpConfig::with_listener(listener)?)
            .build()
            .await?,
    );
    gents_store::schema::ensure_runtime_schemas(&node).await?;
    seed_pack_node(&node_access(&node), actor.did()).await?;
    let endpoint = gents_store::config_client::GraphqlEndpoint::as_principal(
        format!("http://{address}/api/v0/graphql"),
        actor.did(),
    )
    .with_client_signing_capability(actor.client_signing_capability()?)?
    .with_client_signed_agent_creates();
    let access = ConfigAccess::Graphql(endpoint);
    let owner = actor.did().to_owned();
    let first = identity("1");
    access
        .transact_write("test.client_pack_create", |txn| {
            let first = &first;
            let owner = &owner;
            Box::pin(async move {
                write_record_in_txn(
                    txn,
                    owner,
                    &Record::default(),
                    RecordWrite {
                        pack: first,
                        documents: Vec::new(),
                        explicit: true,
                        plugin_store: true,
                        source: None,
                    },
                    None,
                )
                .await
            })
        })
        .await?;
    let observe = || async {
        access
            .execute("{ PackInstallation { _docID _version { cid } version required_by } }")
            .await
    };
    let created = observe().await?;
    let row = &created["data"]["PackInstallation"][0];
    let doc_id = row["_docID"].as_str().unwrap().to_owned();
    let initial = row["_version"][0]["cid"].as_str().unwrap().to_owned();
    assert_eq!(node.verified_block_signer_did(&initial).await?, actor.did());

    let next = identity("2");
    access
        .transact_write("test.client_pack_update", |txn| {
            let next = &next;
            let owner = &owner;
            Box::pin(async move {
                let prior = read_record(txn, owner, &next.coordinate).await?;
                write_record_in_txn(
                    txn,
                    owner,
                    &prior,
                    RecordWrite {
                        pack: next,
                        documents: Vec::new(),
                        explicit: true,
                        plugin_store: true,
                        source: None,
                    },
                    None,
                )
                .await
            })
        })
        .await?;
    let updated = observe().await?;
    let cid = updated["data"]["PackInstallation"][0]["_version"][0]["cid"]
        .as_str()
        .unwrap();
    assert_ne!(cid, initial);
    assert_eq!(node.verified_block_signer_did(cid).await?, actor.did());
    assert_eq!(updated["data"]["PackInstallation"][0]["version"], "2");

    access
        .transact_write("test.client_pack_dependency", |txn| {
            let owner = &owner;
            Box::pin(async move {
                dependencies::claim_in_txn(
                    txn,
                    owner,
                    "acme/consumer",
                    &["acme/demo".to_owned()],
                    DriftPolicy::Keep,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await?;
    let claimed = observe().await?;
    let row = &claimed["data"]["PackInstallation"][0];
    assert_eq!(row["_docID"], doc_id);
    assert_eq!(row["required_by"], json!(["acme/consumer"]));
    let cid = row["_version"][0]["cid"].as_str().unwrap();
    assert_eq!(node.verified_block_signer_did(cid).await?, actor.did());
    node.shutdown().await?;
    Ok(())
}

#[nuclei::test]
async fn hosted_plugin_root_preserves_existing_pack_documents() -> Result<()> {
    let access = access().await;
    let (_directory, _path, archive) =
        crate::pack::plugin_lifecycle::tests::fixture("1.0.0", false);
    let home = tempfile::tempdir()?;
    let mut existing = identity("1");
    existing.coordinate = "fixture/native_echo_pack".into();
    existing.plugins.clear();
    super::super::install_pack_documents(
        &access,
        OWNER,
        &existing,
        &config(&[("retained", "Retained")]),
        DriftPolicy::Refuse,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await?;
    let prepared = prepare_document_pack_archive(
        &crate::pack::InstallTarget {
            access: &access,
            owner: OWNER,
            plugin_home: Some(&crate::plugin::store::StoreWriter::Offline(
                home.path().to_owned(),
            )),
        },
        &archive,
        &crate::pack::PackGraphInputs {
            dependencies: &[],
            requested: &crate::pack::PackInferenceBindings::new(),
            environment: &|_| None,
            overrides: &Default::default(),
        },
        InstalledVia::Operator,
    )
    .await?;
    let graph = hosted_document_graph(&archive, &prepared, true)?;
    let result = access
        .transact_write("test.hosted_plugin.graph", |txn| {
            let graph = &graph;
            Box::pin(async move {
                apply_hosted_document_graph(
                    txn,
                    OWNER,
                    graph,
                    DriftPolicy::Refuse,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
                .map_err(PackChangeError::into_anyhow)
            })
        })
        .await;
    result?;
    let record = access
        .transact_readonly("test.hosted_plugin.read", |txn| {
            Box::pin(async move { read_record(txn, OWNER, "fixture/native_echo_pack").await })
        })
        .await?;
    assert!(!record.plugin_store);
    assert!(record.documents.contains_key("Tools/retained"));
    assert_eq!(record.plugins.len(), 1);
    Ok(())
}

/// A plugin pack's bytes go only after the node recorded the retirement: a
/// retirement the node did not record keeps the bytes it still lists. The
/// home record is gone by then, so a repeated removal has no pack to remove.
#[nuclei::test]
async fn a_retirement_the_node_did_not_record_keeps_the_plugin_bytes() {
    let access = access().await;
    let home = tempfile::tempdir().unwrap();
    let (_dir, _, archive) = crate::pack::plugin_lifecycle::tests::fixture("1.0.0", false);
    let (record, plugins) = crate::pack::plugin_lifecycle::install(
        home.path(),
        &archive,
        false,
        crate::pack::plugin_lifecycle::PluginSlotBindings {
            owner: None,
            bindings: &BTreeMap::new(),
        },
        InstalledVia::Operator,
        crate::pack::PackSource::Local { file_name: None },
        |_, _| async { Ok(()) },
    )
    .await
    .unwrap();
    let digests: std::collections::BTreeSet<String> =
        plugins.iter().map(|plugin| plugin.digest.clone()).collect();
    let writer = crate::plugin::store::StoreWriter::Offline(home.path().to_owned());
    let packs = crate::pack::node_packs::NodePacks {
        access: &access,
        node_did: OWNER,
        registry_url: crate::pack::registry::DEFAULT_REGISTRY_URL,
        store: Some(&writer),
        grants_authority: false,
        runtime: None,
    };
    // An actor that is not the node's cannot write its record.
    let stranger =
        identity::Did::new("did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK").unwrap();
    let coordinate = record.coordinate.clone();
    let failed = packs
        .remove_home_pack(
            &coordinate,
            record,
            Some(stranger),
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await;
    assert!(failed.is_err(), "the retirement was recorded");
    assert_eq!(
        crate::pack::read_home_install(home.path(), &coordinate).unwrap(),
        None,
        "the home record a repeated removal would need was kept"
    );
    assert_eq!(
        crate::plugin::store::release_unreferenced_bytes(&writer, &digests)
            .unwrap()
            .len(),
        digests.len(),
        "the bytes were still in the store after the failed retirement"
    );
}

/// The installation record marks the Tools whose root its install supplied,
/// omits the mark otherwise, and reads a record written before the mark
/// existed as unmarked.
#[test]
fn a_recorded_document_carries_the_installer_root_mark_only_when_set() {
    let plain = super::RecordedDocument {
        collection: "Tools".to_owned(),
        id: "own-root".to_owned(),
        digest: "sha256:1".to_owned(),
        created: true,
        installer_root: false,
    };
    let written = serde_json::to_value(&plain).unwrap();
    assert_eq!(
        written,
        json!({"collection": "Tools", "id": "own-root", "digest": "sha256:1", "created": true}),
        "an unmarked document is written as records were before the mark"
    );
    assert_eq!(
        serde_json::from_value::<super::RecordedDocument>(written).unwrap(),
        plain
    );
    let marked = super::RecordedDocument {
        installer_root: true,
        ..plain
    };
    let written = serde_json::to_value(&marked).unwrap();
    assert_eq!(written["installer_root"], true);
    assert_eq!(
        serde_json::from_value::<super::RecordedDocument>(written).unwrap(),
        marked
    );
}

#[nuclei::test]
async fn plugin_port_variable_installs_retains_on_reinstall_and_reconfigures_same_archive() {
    use gents_store::identity::NodeIdentity as _;

    let (_directory, runtime, node, access) = super::super::agent_bindings::tests::fixture().await;
    let home = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    std::fs::create_dir(source.path().join("plugins")).unwrap();
    std::fs::write(source.path().join("README.md"), "# Browser port pack").unwrap();
    std::fs::write(source.path().join("pack_config.json"), r#"{}"#).unwrap();
    let afb =
        crate::plugin::test_fixtures::build_plugin_afb(crate::plugin::test_fixtures::ECHO_WAT);
    std::fs::write(source.path().join("plugins/browser_exec.afb"), &afb).unwrap();
    let declaration = json!({
        "name": "browser_exec",
        "description": "Browser worker",
        "artifact": "plugins/browser_exec.afb",
        "language": "rust",
        "input_schema": {"type": "object"},
        "manifold": {
            "fs": "None",
            "net": {"OutboundHttp": ["http://127.0.0.1:${GENTS_BROWSER_WORKER_PORT:-18765}"]},
            "env": "None",
            "crypto": false,
            "child_process": true
        },
        "service": {
            "argv": ["uv", "run", "--port", "${GENTS_BROWSER_WORKER_PORT:-18765}"],
            "startup_timeout_secs": 30
        }
    });
    let manifest = json!({
        "manifest_version": 1,
        "namespace": "fixture",
        "name": "browser_port",
        "version": "1.0.0",
        "description": "Documents pack with configurable plugin port",
        "authors": ["gents"],
        "tags": [],
        "config": "pack_config.json",
        "assets": ["README.md", "pack_config.json", "plugins/browser_exec.afb"],
        "plugins": [declaration]
    });
    std::fs::write(
        source.path().join("manifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    let (bytes, _) = crate::pack::archive::pack_dir(source.path()).unwrap();
    let archive = crate::pack::archive::PackArchive::from_bytes(&bytes).unwrap();
    let archived_plugin = archive.manifest().metadata.plugins[0].clone();
    let writer = crate::plugin::store::StoreWriter::Offline(home.path().to_owned());
    let target = InstallTarget {
        access: &access,
        owner: runtime.did(),
        plugin_home: Some(&writer),
    };
    let policy = DocumentGraphPolicy {
        drift: DriftPolicy::Refuse,
        profiles: &gents_inference::resolved::ProviderProfilePolicy,
    };

    let prepared_default = prepare_document_pack_archive(
        &target,
        &archive,
        &PackGraphInputs {
            dependencies: &[],
            requested: &BTreeMap::new(),
            environment: &|_| None,
            overrides: &DependencyVariableOverrides::new(),
        },
        InstalledVia::Operator,
    )
    .await
    .unwrap();
    install_prepared_document_graph(&target, &archive, &prepared_default, policy, true, true)
        .await
        .unwrap();
    let record = crate::plugin::store::read_record(home.path(), "fixture", "browser_exec").unwrap();
    assert_eq!(record.declaration, archived_plugin);
    assert_eq!(
        record.granted.as_ref().unwrap().net,
        afterburner_core::manifold::NetAccess::OutboundHttp(Some(vec![
            "http://127.0.0.1:18765".into()
        ]))
    );
    assert_eq!(
        record
            .install_variables
            .get("GENTS_BROWSER_WORKER_PORT")
            .map(String::as_str),
        Some("18765")
    );

    let prepared_custom = prepare_document_pack_archive(
        &target,
        &archive,
        &PackGraphInputs {
            dependencies: &[],
            requested: &BTreeMap::new(),
            environment: &|name| (name == "GENTS_BROWSER_WORKER_PORT").then(|| "19442".into()),
            overrides: &DependencyVariableOverrides::new(),
        },
        InstalledVia::Operator,
    )
    .await
    .unwrap();
    let refused =
        install_prepared_document_graph(&target, &archive, &prepared_custom, policy, false, true)
            .await
            .unwrap_err();
    assert!(
        format!("{refused:#}").contains("http://127.0.0.1:19442"),
        "{refused:#}"
    );
    install_prepared_document_graph(&target, &archive, &prepared_custom, policy, true, true)
        .await
        .unwrap();
    let record = crate::plugin::store::read_record(home.path(), "fixture", "browser_exec").unwrap();
    assert_eq!(record.declaration, archived_plugin);
    assert_eq!(
        record.granted.as_ref().unwrap().net,
        afterburner_core::manifold::NetAccess::OutboundHttp(Some(vec![
            "http://127.0.0.1:19442".into()
        ]))
    );
    assert_eq!(
        record
            .install_variables
            .get("GENTS_BROWSER_WORKER_PORT")
            .map(String::as_str),
        Some("19442")
    );

    let prepared_reinstall = prepare_document_pack_archive(
        &target,
        &archive,
        &PackGraphInputs {
            dependencies: &[],
            requested: &BTreeMap::new(),
            environment: &|_| None,
            overrides: &DependencyVariableOverrides::new(),
        },
        InstalledVia::Operator,
    )
    .await
    .unwrap();
    assert!(prepared_reinstall.preserves_root_values());
    install_prepared_document_graph(&target, &archive, &prepared_reinstall, policy, false, true)
        .await
        .unwrap();
    let record = crate::plugin::store::read_record(home.path(), "fixture", "browser_exec").unwrap();
    assert_eq!(record.declaration, archived_plugin);
    assert_eq!(
        record.granted.as_ref().unwrap().net,
        afterburner_core::manifold::NetAccess::OutboundHttp(Some(vec![
            "http://127.0.0.1:19442".into()
        ]))
    );
    assert_eq!(
        record
            .install_variables
            .get("GENTS_BROWSER_WORKER_PORT")
            .map(String::as_str),
        Some("19442")
    );

    node.shutdown().await.expect("node shutdown");
}

#[path = "tests/host_roots.rs"]
mod root_preservation;

#[path = "tests/plugin_retirement.rs"]
mod plugin_retirement;

/// A runtime whose key cannot be exported (a Secure Enclave or keychain home)
/// derives no pack identity, so the install is refused before it publishes a
/// collection or commits a document: the node gains nothing and the home
/// records nothing.
#[nuclei::test]
async fn a_nonexportable_runtime_is_refused_before_the_install_writes() {
    use gents_store::identity::{NodeIdentity as _, RegisteredIdentity};

    let (_guard, root) = crate::test_support::fixture_pack_copy("job_plugin_fixture", &json!({}));
    let (bytes, _) = crate::pack::archive::pack_dir(&root).unwrap();
    let archive = crate::pack::archive::PackArchive::from_bytes(&bytes).unwrap();
    let home = crate::test_support::initialized_home("node");
    let key_path = gents_store::local::home::default_key_path(home.path(), "node");
    let registered = RegisteredIdentity::from_registered_did(
        gents_store::identity::KeyIdentity::load_existing(&key_path, None)
            .unwrap()
            .did(),
        None,
    )
    .unwrap();
    let access = access().await;
    let before = access.collection_names().await.unwrap();
    let failure = install_prepared_document_pack_with_options(
        &crate::pack::InstallTarget {
            access: &access,
            owner: OWNER,
            plugin_home: Some(&crate::plugin::store::StoreWriter::Offline(
                home.path().to_owned(),
            )),
        },
        &archive,
        &[],
        &prepared(),
        DocumentPackInstallOptions {
            grant_authority: true,
            installed_via: InstalledVia::Operator,
            policy: crate::pack::DocumentGraphPolicy {
                drift: DriftPolicy::Refuse,
                profiles: &gents_inference::resolved::ProviderProfilePolicy,
            },
            guard: None,
            held: Some(&registered),
        },
    )
    .await
    .expect_err("an exportable root is required to bind a pack identity");
    assert!(
        matches!(
            failure.downcast_ref::<crate::pack::install_identity::InstallIdentityError>(),
            Some(
                crate::pack::install_identity::InstallIdentityError::Identity(
                    gents_store::identity::PackIdentityError::DerivationUnavailable { .. }
                )
            )
        ),
        "the install must be refused for want of an exportable root: {failure:#}"
    );
    assert_eq!(access.collection_names().await.unwrap(), before);
    assert!(
        crate::pack::read_home_install_record(home.path(), "fixture/job_plugin_fixture")
            .unwrap()
            .is_none(),
        "a refused install wrote a home record"
    );
}
