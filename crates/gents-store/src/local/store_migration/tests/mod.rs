use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use defra_core::RequestContext;
use gents_protocol::operations::install_repair::IncompatibleStoreKind;
use sha2::{Digest as _, Sha256};

use super::*;
use crate::graphql::created_doc_id;
use crate::identity::{KeyIdentity, NodeIdentity};
use crate::local::backend_protection::{refuse_other_lineage, FreshBackendStore};
use crate::local::document_acp::DocumentAcp;
use crate::local::home;
use crate::local::storage_backend::{incompatible_store, StoreMemory};
use crate::local::store_compat::{check_home_store, StoreCompatibility};
use crate::local::store_key::{persistent_builder, StoreKey};
use crate::node_scope::ContextCalls;

mod acp_backfill_regressions;
mod batch_replay_regressions;
mod concurrent_wave_regressions;
mod conformance;
mod crash_recovery;
mod create_gates_conformance;
mod custom_relation_cycle_e2e;
mod custom_relation_vector_e2e;
mod deployment_refusals;
mod enrollment_grant_e2e;
mod ephemeral_schema_regressions;
mod external_owners;
mod fk_reference_regressions;
mod legacy_fixtures;
mod lineage3_e2e;
mod lineage4_e2e;
mod lineage4_seed;
mod question_e2e;
mod refusals;
mod remediation_regressions;
mod spill_e2e;
mod synthetic_policy_id;
mod synthetic_resource_rebind;
mod synthetic_schema;

pub(super) type TestResult<T = ()> =
    std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub(super) fn store_bytes(root: &Path) -> TestResult<Vec<(PathBuf, [u8; 32])>> {
    let mut contents = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            contents.extend(store_bytes(&entry.path())?);
        } else {
            contents.push((entry.path(), Sha256::digest(fs::read(entry.path())?).into()));
        }
    }
    contents.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(contents)
}

pub(super) struct FreshTestHome {
    pub(super) _dir: tempfile::TempDir,
    pub(super) home: PathBuf,
    pub(super) data: PathBuf,
    pub(super) key: StoreKey,
    pub(super) node: Arc<dyn NodeIdentity>,
    pub(super) owner: identity::Did,
}

pub(super) async fn create_fresh_1_0_home(key_seed: u8) -> TestResult<FreshTestHome> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().to_path_buf();
    let data = home.join("data");
    let (lock_home, lock_data) = (home.clone(), data.clone());
    let lock = nuclei::task::spawn_blocking(move || -> TestResult<home::StoreLock> {
        fs::create_dir_all(&lock_data)?;
        Ok(home::lock_store(&lock_home, &lock_data)?)
    })
    .await?;
    let key = StoreKey::from_host(&[key_seed; 32])?;
    let node_key_path = home.join("node.key");
    let node: Arc<dyn NodeIdentity> =
        nuclei::task::spawn_blocking(move || -> TestResult<Arc<dyn NodeIdentity>> {
            Ok(Arc::new(KeyIdentity::load_or_create(node_key_path, None)?))
        })
        .await?;
    let owner_key_path = home.join("owner.key");
    let owner_identity: Arc<dyn NodeIdentity> =
        nuclei::task::spawn_blocking(move || -> TestResult<Arc<dyn NodeIdentity>> {
            Ok(Arc::new(KeyIdentity::load_or_create(owner_key_path, None)?))
        })
        .await?;
    let owner = identity::Did::new(owner_identity.did())?;
    FreshBackendStore::observe(&data, &lock)
        .await?
        .initialize(&key, &node, &owner, DocumentAcp::Local)
        .await?;
    drop(lock);
    Ok(FreshTestHome {
        _dir: dir,
        home,
        data,
        key,
        node,
        owner,
    })
}

pub(super) async fn exec_as(
    node: &defra_node::Node,
    actor: &identity::Did,
    query: &str,
) -> TestResult<serde_json::Value> {
    let request = defra_node::QueryRequest::new(query)
        .with_identity(Some(actor.clone()))
        .with_context(actor_context(actor.as_str()));
    let response = node.execute_request(request).await;
    if response.has_errors() {
        return Err(format!("GraphQL errors for {actor}: {:?}", response.errors).into());
    }
    Ok(serde_json::json!({ "data": response.data }))
}

pub(super) async fn create_as(
    node: &defra_node::Node,
    actor: &identity::Did,
    collection: &str,
    mutation: &str,
) -> TestResult<String> {
    let response = exec_as(node, actor, mutation).await?;
    Ok(created_doc_id(&response, collection)?)
}

pub(super) async fn create_actor_did(dir: &Path, name: &str) -> TestResult<identity::Did> {
    let key_path = dir.join(format!("{name}.key"));
    nuclei::task::spawn_blocking(move || -> TestResult<identity::Did> {
        let key = KeyIdentity::load_or_create(key_path, None)?;
        Ok(identity::Did::new(key.did())?)
    })
    .await
}

pub(super) async fn open_encrypted_node(
    data: &Path,
    key: &StoreKey,
    node_did: &str,
) -> TestResult<Arc<defra_node::Node>> {
    let node = persistent_builder(data, key, StoreMemory::SERVER)?
        .with_node_identity_did(node_did.to_owned())
        .with_node_acp_enabled()
        .build()
        .await?;
    Ok(Arc::new(node))
}

pub(super) fn actor_context(did: &str) -> RequestContext {
    RequestContext::default().with_identity(Some(did.to_owned()))
}

pub(super) async fn grant_read_nac(
    node: &defra_node::Node,
    owner: &identity::Did,
    actor: &identity::Did,
) -> TestResult {
    let owner_ctx = actor_context(owner.as_str());
    for permission in ["get-collection", "read-document"] {
        node.add_nac_actor_relationship_as(&owner_ctx, permission, actor.as_str())
            .await?;
    }
    Ok(())
}

pub(super) async fn grant_node_runtime_nac(
    node: &defra_node::Node,
    owner: &identity::Did,
    node_did: &str,
) -> TestResult {
    let owner_ctx = actor_context(owner.as_str());
    for permission in crate::identity::node_runtime_permissions() {
        node.add_nac_actor_relationship_as(&owner_ctx, permission.as_str(), node_did)
            .await?;
    }
    Ok(())
}

pub(super) async fn assert_refused_byte_identical(
    home: &Path,
    data: &Path,
    expected_kind: IncompatibleStoreKind,
    expected_older: bool,
) -> TestResult {
    let before = store_bytes(home)?;
    let pre_lock = refuse_other_lineage(data).expect_err("incompatible store refused pre-lock");
    let pre_lock_store = incompatible_store(&pre_lock, data).expect("typed pre-lock refusal");
    assert_eq!(pre_lock_store.kind, expected_kind);
    assert_eq!(pre_lock_store.kind.is_older(), expected_older);
    assert_eq!(store_bytes(home)?, before, "pre-lock refusal untouched");

    let verdict = check_home_store(home).await?;
    match verdict {
        StoreCompatibility::Refused(store) => {
            assert_eq!(store.kind, expected_kind);
            assert_eq!(store.kind.is_older(), expected_older);
        }
        other => panic!("expected refusal {expected_kind:?}, got {other:?}"),
    }
    assert_eq!(store_bytes(home)?, before, "check_home_store untouched");
    Ok(())
}

pub(super) async fn grant_agent_nac(
    node: &defra_node::Node,
    owner: &identity::Did,
    agent_did: &str,
) -> TestResult {
    let owner_ctx = actor_context(owner.as_str());
    for perm in crate::identity::GrantSet::AgentBaseline.permissions() {
        node.add_nac_actor_relationship_as(&owner_ctx, perm.as_str(), agent_did)
            .await?;
    }
    Ok(())
}

pub(super) async fn stamp_legacy_lineage(
    data: &Path,
    key: &StoreKey,
    lineage: u64,
    contract_version: u32,
    include_mailbox_policy: bool,
) -> TestResult {
    use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};
    let household_id = HomePolicyIds::node_store().id(BuiltInPolicy::Household);
    stamp_legacy_lineage_with_household_id(
        data,
        key,
        lineage,
        contract_version,
        include_mailbox_policy,
        household_id,
    )
    .await
}

pub(super) async fn stamp_legacy_lineage_with_household_id(
    data: &Path,
    key: &StoreKey,
    lineage: u64,
    contract_version: u32,
    include_mailbox_policy: bool,
    household_id: &str,
) -> TestResult {
    use crate::local::backend_protection::{
        write_provenance_marker_for_lineage, PROVENANCE_MARKER,
    };
    use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};

    let ids = HomePolicyIds::node_store();
    let mut policy_ids = serde_json::Map::new();
    policy_ids.insert("household".to_owned(), serde_json::json!(household_id));
    policy_ids.insert(
        "client_journal".to_owned(),
        serde_json::json!(ids.id(BuiltInPolicy::ClientJournal)),
    );
    policy_ids.insert(
        "tool_file_change".to_owned(),
        serde_json::json!(ids.id(BuiltInPolicy::ToolFileChange)),
    );
    if include_mailbox_policy {
        policy_ids.insert(
            "mailbox".to_owned(),
            serde_json::json!("legacy-mailbox-policy-id"),
        );
    }
    fs::write(
        manifest_path(data),
        serde_json::to_vec_pretty(&serde_json::json!({
            "contract_version": contract_version,
            "lineage": lineage,
            "storage_backend": STORAGE_BACKEND_REGOLITH,
            "document_acp": "local",
            "policy_ids": policy_ids,
            "schema_fingerprint": "legacy-fingerprint",
        }))?,
    )?;
    if data.join(PROVENANCE_MARKER).exists() {
        fs::remove_file(data.join(PROVENANCE_MARKER))?;
    }
    write_provenance_marker_for_lineage(
        data,
        key,
        lineage,
        storage::backends::DurabilityMode::Immediate,
    )
    .await?;
    Ok(())
}
