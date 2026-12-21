mod inventory;
mod refusals;
pub(in crate::local::document_acp) mod switching;

use gents_lean_vocab::families::document_acp_choice_reopened as family;
use gents_protocol::operations::install_repair::IncompatibleStoreKind;
use serde::{Deserialize, Serialize};

use crate::local::backend_protection::BackendProtectionError;
use crate::local::document_acp::{
    ensure_present, ensure_recorded, node_dir, record, refused, Deployment, DocumentAcpError,
};
use crate::local::storage_backend::incompatible_store;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reopening {
    Served,
    DeploymentMissing,
    DeploymentDiffers,
    DeploymentReplaced,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Refusal {
    OtherVersion,
    Damaged,
}

fn vera_refuses_another_identity() -> defra_node::Error {
    defra_node::Error::EmbeddedVera(
        vera_embedded::HostError::Start(vera_node::EmbedError::Deployment(
            vera_node::SoloError::Mismatch("seeded policies"),
        ))
        .into(),
    )
}

fn deployment(consensus_key: &str) -> Deployment {
    Deployment {
        consensus_key: consensus_key.into(),
        keys: Some(crate::local::document_acp::HeldKeys::Sealed),
        joined: false,
        connection: Default::default(),
        transport: None,
        listen: None,
        interface: None,
        dialable: None,
        devices: Vec::new(),
        membership: None,
        pending: None,
        pending_handover: None,
        pending_device_add: None,
        pending_pairing_grants: Vec::new(),
    }
}

#[test]
fn reopening_matches_the_lean_model() {
    family::replay::<Refusal, Reopening>(|input| {
        let store = tempfile::tempdir().unwrap();
        record(store.path(), &deployment("recorded")).unwrap();
        if input.present {
            std::fs::create_dir_all(node_dir(store.path())).unwrap();
        }
        let started = deployment(if input.same_key {
            "recorded"
        } else {
            "another"
        });
        let reopened = ensure_present(store.path())
            .and_then(|()| match input.same_identity {
                true => Ok(()),
                false => Err(refused(&vera_refuses_another_identity()).expect("typed refusal")),
            })
            .and_then(|()| ensure_recorded(store.path(), Some(&started)));
        let Err(error) = reopened else {
            return family::Reopened {
                reopening: Reopening::Served,
                refusal: None,
            };
        };
        let reopening = match &error {
            DocumentAcpError::DeploymentMissing { .. } => Reopening::DeploymentMissing,
            DocumentAcpError::DeploymentDiffers { .. } => Reopening::DeploymentDiffers,
            DocumentAcpError::DeploymentReplaced { .. } => Reopening::DeploymentReplaced,
            error => panic!("{input:?}: {error}"),
        };
        let error = BackendProtectionError::from(error);
        let refusal = incompatible_store(&error, store.path()).map(|store| match store.kind {
            IncompatibleStoreKind::OtherVersionSchema => Refusal::OtherVersion,
            IncompatibleStoreKind::UnsupportedOrCorrupt => Refusal::Damaged,
            kind => panic!("{input:?}: {kind:?}"),
        });
        family::Reopened { reopening, refusal }
    });
}

#[test]
fn initial_administration_matches_the_lean_model() {
    use gents_lean_vocab::families::document_acp_choice_initial_administration as family;
    let account =
        identity::Did::new("did:key:z6MkeXBLjYiSvqnhFb6D7sHm8yKm4jV45wwBFRaatf1cfZ76").unwrap();
    let node = "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK";
    let dealer = vera_embedded::DeviceKey::generate().unwrap();
    family::replay(|input| {
        let deployment =
            super::deployment(node, input.shared.then_some(&account), Some(&dealer), false);
        let administrator = match deployment.operator_keys.as_slice() {
            [only] if only == account.as_str() => super::Administrator::Account,
            [only] if only == node => super::Administrator::Node,
            keys => panic!("{input:?}: operators {keys:?}"),
        };
        let lists_own_device = match deployment.devices.as_slice() {
            [] => false,
            [listed] if *listed == dealer.public_key() => true,
            devices => panic!("{input:?}: devices {devices:?}"),
        };
        family::Administration {
            administrator,
            threshold: deployment.threshold.into(),
            lists_own_device,
        }
    });
}

#[test]
fn v2_genesis_ids_match_its_seeds() {
    use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};

    let account =
        identity::Did::new("did:key:z6MkeXBLjYiSvqnhFb6D7sHm8yKm4jV45wwBFRaatf1cfZ76").unwrap();
    let device = "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK";
    let deployment = super::deployment(device, Some(&account), None, false);
    let ids = HomePolicyIds::embedded_vera_transport_v2();
    assert_eq!(deployment.policies.len(), BuiltInPolicy::ALL.len());
    for (seed, policy) in deployment.policies.iter().zip(BuiltInPolicy::ALL) {
        assert_eq!(seed.id().unwrap(), ids.id(policy), "{policy:?}");
    }
}

#[nuclei::test]
async fn a_new_home_keeps_its_signing_keys_out_of_the_node_directory() -> anyhow::Result<()> {
    use crate::identity::{KeyIdentity, NodeIdentity};
    use crate::local::backend_protection::{FreshBackendStore, ProtectedBackendStore};
    use crate::local::document_acp::{vera_dir, DocumentAcp};
    use crate::local::store_key::StoreKey;
    use std::sync::Arc;

    let home = tempfile::tempdir()?;
    let data = home.path().join("data");
    let (lock_home, lock_data) = (home.path().to_owned(), data.clone());
    let lock = nuclei::task::spawn_blocking(move || {
        std::fs::create_dir_all(&lock_data)?;
        Ok::<_, anyhow::Error>(crate::local::home::lock_store(&lock_home, &lock_data)?)
    })
    .await?;
    let key = StoreKey::from_host(&[13; 32])?;
    let (node_path, owner_path) = (home.path().join("node.key"), home.path().join("owner.key"));
    let (node, owner) = nuclei::task::spawn_blocking(move || -> anyhow::Result<_> {
        let node: Arc<dyn NodeIdentity> = Arc::new(KeyIdentity::load_or_create(node_path, None)?);
        Ok((node, KeyIdentity::load_or_create(owner_path, None)?))
    })
    .await?;
    FreshBackendStore::observe(&data, &lock)
        .await?
        .initialize(
            &key,
            &node,
            &identity::Did::new(owner.did())?,
            DocumentAcp::Vera,
        )
        .await?;

    let node_files: Vec<String> = std::fs::read_dir(node_dir(&data))?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<std::io::Result<_>>()?;
    assert!(
        node_files.iter().any(|name| name == "solo-genesis.json"),
        "{node_files:?}"
    );
    for kept_in_files in ["validator.key", "secrets.json"] {
        assert!(
            !node_files.iter().any(|name| name == kept_in_files),
            "{node_files:?}"
        );
    }

    let reopened = ProtectedBackendStore::open(&data, &key, &lock)
        .await?
        .preflight(&key, &node, DocumentAcp::Vera)
        .await;
    assert!(reopened.is_ok(), "{:?}", reopened.err());

    std::fs::remove_dir_all(vera_dir(&data).join("signing"))?;
    let refused = ProtectedBackendStore::open(&data, &key, &lock)
        .await?
        .preflight(&key, &node, DocumentAcp::Vera)
        .await;
    assert!(
        matches!(
            refused,
            Err(BackendProtectionError::DocumentAcp(
                DocumentAcpError::KeysMissing
            ))
        ),
        "{:?}",
        refused.err()
    );
    let error = BackendProtectionError::DocumentAcp(DocumentAcpError::KeysMissing);
    assert_eq!(
        incompatible_store(&error, &data).map(|store| store.kind),
        Some(IncompatibleStoreKind::UnsupportedOrCorrupt)
    );
    Ok(())
}

#[nuclei::test]
async fn a_backup_is_created_only_by_pairing() -> anyhow::Result<()> {
    use crate::identity::{KeyIdentity, NodeIdentity};
    use crate::local::document_acp::{configure_fresh, DocumentAcp, SharedDevice, VeraConnection};
    use crate::local::store_key::StoreKey;
    use std::sync::Arc;

    let dir = tempfile::tempdir()?;
    let device: Arc<dyn NodeIdentity> = Arc::new(KeyIdentity::load_or_create(
        dir.path().join("device.key"),
        None,
    )?);
    let refused = configure_fresh(
        defra_node::Node::builder(),
        dir.path(),
        &StoreKey::from_host(&[17; 32])?,
        DocumentAcp::Vera,
        &device,
        &VeraConnection::Shared {
            account: identity::Did::new(
                "did:key:z6MkeXBLjYiSvqnhFb6D7sHm8yKm4jV45wwBFRaatf1cfZ76",
            )?,
            device: SharedDevice::Backup {
                active: "127.0.0.1:9".parse()?,
            },
        },
    )
    .await;
    assert!(matches!(refused, Err(DocumentAcpError::PairingRequired)));
    assert!(std::fs::read_dir(dir.path())?
        .all(|entry| entry.is_ok_and(|entry| entry.file_name() == "device.key")));
    Ok(())
}
