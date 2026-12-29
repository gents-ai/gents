use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};
use gents_service::args::ToolCeilingArg;
use gents_service::state::StoredInitConfig;
use gents_store::identity::{KeyIdentity, NodeIdentity};
use gents_store::local::backend_protection::{
    FreshBackendStore, LINEAGE_VERSION, PROVENANCE_MARKER,
};
use gents_store::local::document_acp::DocumentAcp;
use gents_store::local::home::{self, write_init_config};
use gents_store::local::store_key::{open_home_store_key_with_custody, StoreKeyCustodyChoice};
use gents_store::local::store_migration::{
    load_journal, manifest_path, read_manifest, retired_path, STORAGE_BACKEND_REGOLITH,
};
use serde_json::json;
use sha2::{Digest as _, Sha256};

use super::migrate;
use crate::cli::MigrateArgs;

fn tree_digest(root: &Path) -> Vec<(PathBuf, [u8; 32])> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(root).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            entries.extend(tree_digest(&entry.path()));
        } else {
            entries.push((
                entry.path(),
                Sha256::digest(fs::read(entry.path()).unwrap()).into(),
            ));
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries
}

#[nuclei::test]
async fn migrate_dry_run_is_read_only_and_explicit_migrate_upgrades_lineage_4_home() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let data = home.join("data");
    fs::create_dir_all(home.join("keys")).unwrap();
    fs::create_dir_all(&data).unwrap();

    let key_path = home.join("keys/local.key");
    let node_id: Arc<dyn NodeIdentity> =
        Arc::new(KeyIdentity::load_or_create(&key_path, None).unwrap());
    let owner_id: Arc<dyn NodeIdentity> =
        Arc::new(KeyIdentity::load_or_create(home.join("owner.key"), None).unwrap());
    let owner_did = identity::Did::new(owner_id.did()).unwrap();

    let init_config = StoredInitConfig {
        home: home.to_string_lossy().into_owned(),
        node_name: "local".to_owned(),
        node_did: node_id.did().to_owned(),
        key_path: Some(key_path.to_string_lossy().into_owned()),
        identity_backend: None,
        keychain_label: None,
        secure_enclave_label: None,
        tool_package: None,
        tool_ceiling: ToolCeilingArg::Readonly,
        tool_root: None,
        store_encryption: None,
        document_acp: DocumentAcp::Local,
        client_identity: None,
        registry: None,
    };
    write_init_config(&home, &init_config).unwrap();

    let lock = home::lock_store(&home, &data).unwrap();
    let key = open_home_store_key_with_custody(&home, &data, StoreKeyCustodyChoice::File)
        .await
        .unwrap();
    FreshBackendStore::observe(&data, &lock)
        .await
        .unwrap()
        .initialize(&key, &node_id, &owner_did, DocumentAcp::Local)
        .await
        .unwrap();
    drop(lock);

    let ids = HomePolicyIds::node_store();
    fs::write(
        manifest_path(&data),
        serde_json::to_vec_pretty(&json!({
            "contract_version": 1,
            "lineage": 4,
            "storage_backend": STORAGE_BACKEND_REGOLITH,
            "document_acp": "local",
            "policy_ids": {
                "household": ids.id(BuiltInPolicy::Household),
                "mailbox": "legacy-mailbox-policy",
                "client_journal": ids.id(BuiltInPolicy::ClientJournal),
                "tool_file_change": ids.id(BuiltInPolicy::ToolFileChange),
            },
            "schema_fingerprint": "legacy-v4",
        }))
        .unwrap(),
    )
    .unwrap();
    fs::rename(
        data.join(PROVENANCE_MARKER),
        data.join(".gents-private-backend-v4"),
    )
    .unwrap();

    let before = tree_digest(&home);
    migrate(MigrateArgs {
        home: Some(home.clone()),
        dry_run: true,
    })
    .await
    .expect("dry-run should succeed");
    assert_eq!(
        tree_digest(&home),
        before,
        "dry-run must be strictly read-only"
    );

    migrate(MigrateArgs {
        home: Some(home.clone()),
        dry_run: false,
    })
    .await
    .expect("explicit migrate should succeed");

    let final_manifest = read_manifest(&data).unwrap().expect("migrated manifest");
    assert_eq!(final_manifest.lineage, LINEAGE_VERSION);
    assert_eq!(final_manifest.migrated_from, Some(4));
    assert!(retired_path(&data).exists());
    assert!(load_journal(&data).unwrap().is_some());
}

#[nuclei::test]
async fn migrate_refuses_solo_vera_without_mutating_disk() {
    use gents_store::local::document_acp::{self, Deployment, HeldKeys, VeraConnection};

    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let data = home.join("data");
    fs::create_dir_all(home.join("keys")).unwrap();
    fs::create_dir_all(&data).unwrap();

    let key_path = home.join("keys/local.key");
    let node_id: Arc<dyn NodeIdentity> =
        Arc::new(KeyIdentity::load_or_create(&key_path, None).unwrap());
    let owner_id: Arc<dyn NodeIdentity> =
        Arc::new(KeyIdentity::load_or_create(home.join("owner.key"), None).unwrap());
    let owner_did = identity::Did::new(owner_id.did()).unwrap();

    let init_config = StoredInitConfig {
        home: home.to_string_lossy().into_owned(),
        node_name: "local".to_owned(),
        node_did: node_id.did().to_owned(),
        key_path: Some(key_path.to_string_lossy().into_owned()),
        identity_backend: None,
        keychain_label: None,
        secure_enclave_label: None,
        tool_package: None,
        tool_ceiling: ToolCeilingArg::Readonly,
        tool_root: None,
        store_encryption: None,
        document_acp: DocumentAcp::Vera,
        client_identity: None,
        registry: None,
    };
    write_init_config(&home, &init_config).unwrap();

    let lock = home::lock_store(&home, &data).unwrap();
    let key = open_home_store_key_with_custody(&home, &data, StoreKeyCustodyChoice::File)
        .await
        .unwrap();
    FreshBackendStore::observe(&data, &lock)
        .await
        .unwrap()
        .initialize(&key, &node_id, &owner_did, DocumentAcp::Local)
        .await
        .unwrap();
    drop(lock);

    let ids = HomePolicyIds::node_store();
    fs::write(
        manifest_path(&data),
        serde_json::to_vec_pretty(&json!({
            "contract_version": 2,
            "lineage": 6,
            "storage_backend": STORAGE_BACKEND_REGOLITH,
            "document_acp": "vera",
            "policy_ids": {
                "household": ids.id(BuiltInPolicy::Household),
                "client_journal": ids.id(BuiltInPolicy::ClientJournal),
                "tool_file_change": ids.id(BuiltInPolicy::ToolFileChange),
            },
            "schema_fingerprint": "legacy-v6",
        }))
        .unwrap(),
    )
    .unwrap();
    fs::rename(
        data.join(PROVENANCE_MARKER),
        data.join(".gents-private-backend-v6"),
    )
    .unwrap();
    document_acp::record(
        &data,
        &Deployment {
            consensus_key: "00".repeat(32),
            keys: Some(HeldKeys::Sealed),
            connection: VeraConnection::Solo {
                sealed_bulletin: false,
            },
            transport: None,
            listen: None,
            interface: None,
            dialable: None,
            devices: Vec::new(),
            membership: None,
            joined: false,
            pending: None,
            pending_handover: None,
            pending_device_add: None,
            pending_pairing_grants: Vec::new(),
        },
    )
    .unwrap();

    let before = tree_digest(&home);
    migrate(MigrateArgs {
        home: Some(home.clone()),
        dry_run: true,
    })
    .await
    .expect("dry-run should report Solo Vera refusal cleanly");
    assert_eq!(tree_digest(&home), before);

    let err = migrate(MigrateArgs {
        home: Some(home.clone()),
        dry_run: false,
    })
    .await
    .expect_err("explicit migrate must refuse Solo Vera");
    assert!(
        err.to_string().contains("RefuseSoloVeraUnsupported")
            || err.to_string().contains("RefuseVeraUnavailable"),
        "unexpected Solo Vera error: {err}"
    );
    assert!(load_journal(&data).unwrap().is_none());
    assert_eq!(tree_digest(&home), before);
}
