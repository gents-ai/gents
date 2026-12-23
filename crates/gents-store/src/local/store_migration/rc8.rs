use std::{fs, path::Path, sync::Arc};

use super::{
    self as migration, ChangeKind, DocumentAcp, ManifestPolicyIds, OpenDisposition, StoreManifest,
    LINEAGE_VERSION,
};
use crate::{
    identity::{verify_did_signature, NodeIdentity},
    local::{
        backend_protection, document_acp, home,
        storage_backend::StoreMemory,
        store_compat,
        store_key::{home_key_file, persistent_builder, StoreKey},
    },
    node_scope::ContextCalls,
    schema::catalog,
};
use anyhow::{ensure, Context, Result};
use defra_core::RequestContext;
use defra_node::Node;
use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};
use serde_json::json;
mod policy;

const HOUSEHOLD: &str = "53d3fa6df54fc150def66ec98c52002e5d8a44fe9e7f3ddf71d8803b3a8c6b18";
const MARKER: &str = ".gents-private-backend-v3";
const FROM: u64 = 3;
const TO: u64 = 4;
const FINGERPRINT: &str = "737c6708f5d4069da91fd17c50447c141ecf42c131cd48991cda86afc7b01ce1";

fn source(data: &Path) -> Result<()> {
    let mut expected = StoreManifest::for_fresh_store(
        FROM,
        DocumentAcp::Local,
        HomePolicyIds::node_store(),
        FINGERPRINT.into(),
    );
    expected.policy_ids.household = HOUSEHOLD.into();
    ensure!(
        LINEAGE_VERSION == TO
            && migration::exists_no_symlink(data)?
            && migration::inspect_store_disposition(data, TO, true, false)?
                == OpenDisposition::Migrate
            && migration::read_manifest(data)?.as_ref() == Some(&expected)
            && document_acp::recorded_deployment(data)?.is_none(),
        "only the released RC8 local-ACP store can be migrated"
    );
    Ok(())
}

pub async fn migrate(
    home: &Path,
    node: &dyn NodeIdentity,
    user: &dyn NodeIdentity,
    apply: bool,
) -> Result<()> {
    let data = home::default_data_dir(home);
    let _reservation = home::reserve_runtime_startup(home).await?;
    let lock = home::lock_home_store(home)?;
    let init = home::read_init_config::<serde_json::Value, serde_json::Value>(home)?
        .context("missing home configuration")?;
    ensure!(node.did() == init.node_did, "wrong node identity");
    let encryption = init
        .store_encryption
        .context("missing encryption configuration")?;
    let journal = migration::load_journal(&data)?;
    if journal.is_none()
        || journal
            .as_ref()
            .is_some_and(|j| j.phase == migration::MigrationPhase::Staging)
    {
        source(&data)?;
    }
    let key = encryption.load(&home_key_file(home), &data)?;
    let upgrade = Upgrade {
        node,
        user,
        key: &key,
    };
    if !apply {
        ensure!(journal.is_none(), "a migration is already in progress");
        let temp = tempfile::Builder::new()
            .prefix(".rc8-check-")
            .tempdir_in(home)?;
        return upgrade.stage(&data, temp.path()).await;
    }
    migration::begin_staged_migration(&data, FROM, TO, ChangeKind::PolicyIdOrRuleChange)?;
    let upgrade = &upgrade;
    migration::run_staged_migration(
        &data,
        |src, dst| async move { upgrade.stage(&src, &dst).await },
    )
    .await?;
    backend_protection::ProtectedBackendStore::open(&data, &key, &lock).await?;
    Ok(())
}

struct Upgrade<'a> {
    node: &'a dyn NodeIdentity,
    user: &'a dyn NodeIdentity,
    key: &'a StoreKey,
}

impl Upgrade<'_> {
    async fn open(&self, path: &Path) -> Result<Arc<Node>> {
        home::wait_for_engine_release(path).await?;
        let node = persistent_builder(path, self.key, StoreMemory::SERVER)?
            .with_node_identity_did(self.node.did().to_owned())
            .with_node_acp_enabled()
            .build()
            .await?;
        Ok(Arc::new(node))
    }

    async fn stage(&self, source_dir: &Path, stage: &Path) -> Result<()> {
        source(source_dir)?;
        migration::copy_store_tree(source_dir, stage)?;
        backend_protection::verify_marker(
            stage,
            self.key,
            MARKER,
            b"gents private backend fresh store v3\0",
        )
        .await?;
        let staged = self.open(stage).await?;
        let result = self.transform(&staged).await;
        staged.shutdown().await?;
        drop(staged);
        let count = result?;
        let staged = self.open(stage).await?;
        let verified = async {
            policy::verify(&staged, count).await?;
            patch(&staged, self.node.did()).await?;
            catalog::ensure_runtime(&staged).await?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        staged.shutdown().await?;
        drop(staged);
        verified?;
        let reopened = self.open(stage).await?;
        let ids = HomePolicyIds::node_store();
        let checked = async {
            catalog::validate_existing_schema(&reopened, ids).await?;
            policy::verify(&reopened, count).await
        }
        .await;
        reopened.shutdown().await?;
        drop(reopened);
        checked?;
        home::wait_for_engine_release(stage).await?;
        let manifest = StoreManifest::for_migrated_store(
            FROM,
            TO,
            DocumentAcp::Local,
            ManifestPolicyIds::from_home_policy_ids(ids),
            store_compat::fingerprint(ids),
        );
        migration::write_manifest(stage, &manifest)?;
        backend_protection::write_provenance_marker_for_lineage(
            stage,
            self.key,
            TO,
            storage::backends::DurabilityMode::Immediate,
        )
        .await?;
        fs::remove_file(stage.join(MARKER))?;
        Ok(())
    }

    async fn transform(&self, node: &Node) -> Result<usize> {
        let owner = identity::Did::new(self.user.did())?;
        ensure!(
            node.nac_manager().is_enabled().await && node.nac_manager().is_owner(&owner).await,
            "the local client must own this node"
        );
        let bindings = policy::source(node).await?;
        let target = HomePolicyIds::node_store().id(BuiltInPolicy::Household);
        let authorization = serde_json::to_vec(&(
            "gents rc8 local household migration",
            self.node.did(),
            HOUSEHOLD,
            target,
            uuid::Uuid::new_v4().to_string(),
        ))?;
        let signature = self.user.sign(&authorization).await?;
        ensure!(
            verify_did_signature(self.user.did(), &authorization, &signature)?,
            "invalid owner signature"
        );
        let ctx = RequestContext::default().with_identity(Some(self.node.did().to_owned()));
        let id = node
            .add_dac_policy_with_counter_as(&ctx, BuiltInPolicy::Household.definition(), 0)
            .await?;
        ensure!(id == target, "unexpected target household policy");
        policy::rebind(node, &bindings, target).await
    }
}

async fn patch(node: &Node, did: &str) -> Result<()> {
    let ctx = RequestContext::default().with_identity(Some(did.to_owned()));
    for step in catalog::rc8::UPGRADES {
        let ops: Vec<_> = step
            .fields
            .iter()
            .map(|(name, kind)| {
                json!({
                    "op": "add",
                    "path": format!("/{}/Fields/-", step.name),
                    "value": {"Name": name, "Kind": kind}
                })
            })
            .collect();
        node.patch_collection_as(&ctx, &serde_json::to_string(&ops)?)
            .await?;
        ensure!(
            node.get_collection(step.name)?
                .is_some_and(|v| v.version_id == step.successor),
            "unexpected migrated version of {}",
            step.name
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_released_local_homes_qualify() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let mut manifest = StoreManifest::for_fresh_store(
            FROM,
            DocumentAcp::Local,
            HomePolicyIds::node_store(),
            FINGERPRINT.into(),
        );
        manifest.policy_ids.household = HOUSEHOLD.into();
        fs::write(data.join(MARKER), []).unwrap();
        migration::write_manifest(data, &manifest).unwrap();
        source(data).unwrap();
        for field in ["schema_fingerprint", "household", "document_acp"] {
            let mut other = manifest.clone();
            match field {
                "household" => other.policy_ids.household.clear(),
                "document_acp" => other.document_acp = DocumentAcp::Vera,
                _ => other.schema_fingerprint.clear(),
            }
            migration::write_manifest(data, &other).unwrap();
            assert!(source(data).is_err());
            assert_eq!(migration::read_manifest(data).unwrap(), Some(other));
        }
    }
}
