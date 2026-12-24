use super::{decode_state, encode_state, persist_bytes_atomically, JournalState};
use crate::client_journal::{
    goal_delivery, paths::DesktopPaths, principal_identity::PrincipalIdentity, records::publication,
};
use crate::config_client::ConfigAccess;
use crate::local::{
    home,
    storage_backend::StoreMemory,
    store_key::{persistent_builder, StoreEncryption},
    store_migration::copy_store_tree,
};
use anyhow::{ensure, Result};
use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};
use serde::Deserialize;
use std::{fs, path::Path, sync::Arc};

#[derive(Deserialize)]
#[serde(tag = "kind", content = "record", deny_unknown_fields)]
enum Envelope {
    #[serde(rename = "goalCallerReceipt-v1")]
    Goal(Box<goal_delivery::Record>),
    #[serde(rename = "agentPublication-v3")]
    Publication(Box<publication::Record>),
}
#[derive(Deserialize)]
struct Sequence {
    client_did: String,
    node_did: String,
    next_ordinal: i64,
}
#[derive(Deserialize)]
struct Pending {
    request_id: String,
    payload: String,
}

fn state(data: serde_json::Value, client: &str) -> Result<JournalState> {
    let mut state = JournalState {
        authored: serde_json::from_value(data["ClientAuthoredSubmission"].clone())?,
        ..Default::default()
    };
    for row in serde_json::from_value::<Vec<Sequence>>(data["ClientOutboxSequence"].clone())? {
        ensure!(
            row.client_did == client
                && row.next_ordinal >= 0
                && state
                    .sequences
                    .insert(row.node_did, row.next_ordinal)
                    .is_none(),
            "invalid RC8 outbox sequence"
        );
    }
    for record in &state.authored {
        ensure!(
            record.ordinal >= 0
                && state
                    .sequences
                    .get(&record.node_did)
                    .is_some_and(|n| *n > record.ordinal),
            "invalid RC8 submission ordinal"
        );
        if record.pending {
            record.authored()?;
        }
    }
    for row in serde_json::from_value::<Vec<Pending>>(data["PendingChatSubmission"].clone())? {
        match serde_json::from_str(&row.payload)? {
            Envelope::Goal(record) => ensure!(
                state.goals.insert(row.request_id, *record).is_none(),
                "duplicate goal"
            ),
            Envelope::Publication(record) => ensure!(
                state.publications.insert(row.request_id, *record).is_none(),
                "duplicate publication"
            ),
        }
    }
    state.validate(client)?;
    Ok(state)
}

async fn read(node: Arc<defra_node::Node>, client: &str) -> Result<JournalState> {
    let ids = HomePolicyIds::node_store();
    let versions = node.get_all_collection_versions().await?;
    ensure!(
        versions.len() == 3 && node.node_identity_did() == Some(client),
        "not a released RC8 client journal"
    );
    for name in [
        "ClientAuthoredSubmission",
        "ClientOutboxSequence",
        "PendingChatSubmission",
    ] {
        let pin = crate::schema::catalog::rc8::UPGRADES
            .iter()
            .find(|step| step.name == name)
            .map(|step| step.root)
            .or_else(|| {
                crate::schema::catalog::baseline(ids)
                    .iter()
                    .find(|entry| entry.name == name)
                    .and_then(|entry| entry.expected_version)
            });
        ensure!(
            versions.iter().any(|v| v.name == name
                && v.is_active
                && Some(v.version_id.as_str()) == pin
                && v.policy
                    .as_ref()
                    .is_some_and(|p| p.id == ids.id(BuiltInPolicy::ClientJournal)
                        && p.resource_name == "journals")),
            "unexpected RC8 client schema for {name}"
        );
    }
    let response=ConfigAccess::local_as(node,identity::Did::new(client)?).execute(
        "{ ClientAuthoredSubmission { submission_id client_did node_did ordinal digest pending payload prepared }
           ClientOutboxSequence { client_did node_did next_ordinal }
           PendingChatSubmission { request_id payload } }").await?;
    state(response["data"].clone(), client)
}

pub async fn migrate(root: &Path, apply: bool) -> Result<()> {
    let paths = DesktopPaths::from_root(root);
    let data = paths.node_data_dir();
    ensure!(
        data.join("MANIFEST").is_file() && !data.is_symlink(),
        "expected an RC8 client journal"
    );
    let _lease = home::lock_store(root, data)?;
    ensure!(
        !paths.journal_path().try_exists()?,
        "Desktop already has a journal"
    );
    let identity = PrincipalIdentity::load_existing(&paths)?;
    let encryption: StoreEncryption =
        serde_json::from_slice(&fs::read(paths.store_encryption_path())?)?;
    let key = encryption.load(paths.store_key_path(), data)?;
    let stage = tempfile::Builder::new()
        .prefix(".journal-check-")
        .tempdir_in(root)?;
    copy_store_tree(data, stage.path())?;
    let node = Arc::new(
        persistent_builder(stage.path(), &key, StoreMemory::DESKTOP)?
            .with_signing_key(defra_node::SigningKey::Ed25519(
                identity.private_key_bytes().to_vec(),
            ))
            .build()
            .await?,
    );
    let loaded = read(node.clone(), identity.did()).await;
    node.shutdown().await?;
    drop(node);
    let state = loaded?;
    let secret = key.copy_bytes();
    let bytes = encode_state(&state, &secret, identity.did())?;
    let check = stage.path().join(super::CLIENT_JOURNAL_FILE_NAME);
    persist_bytes_atomically(&check, &bytes)?;
    let saved = fs::read(&check)?;
    let restored = decode_state(&saved, stage.path(), &secret, identity.did())?;
    ensure!(
        serde_json::to_value(&state)? == serde_json::to_value(&restored)?,
        "client journal verification failed"
    );
    if apply {
        fs::hard_link(&check, paths.journal_path())?;
        #[cfg(unix)]
        fs::File::open(data)?.sync_all()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn delivered() -> serde_json::Value {
        json!({
            "ClientAuthoredSubmission":[{"submission_id":"msg","node_did":"node","client_did":"client","ordinal":0,"pending":false,"payload":null,"prepared":null,"digest":"delivered"}],
            "ClientOutboxSequence":[{"client_did":"client","node_did":"node","next_ordinal":1}],
            "PendingChatSubmission":[]
        })
    }

    #[test]
    fn keeps_delivery_and_ordinal_without_resending() {
        let migrated = state(delivered(), "client").unwrap();
        assert_eq!(migrated.sequences["node"], 1);
        assert_eq!(migrated.authored.len(), 1);
        assert!(!migrated.authored[0].pending);
        assert!(migrated.authored[0].withdrawn.is_none());
    }

    #[test]
    fn refuses_identity_confusion_missing_rows_and_ambiguous_delivery() {
        assert!(state(delivered(), "other").is_err());
        let mut data = delivered();
        data["ClientOutboxSequence"] = json!([]);
        assert!(state(data, "client").is_err());
        let mut data = delivered();
        data["ClientAuthoredSubmission"][0]["pending"] = json!(true);
        assert!(state(data, "client").is_err());
        let mut data = delivered();
        data["PendingChatSubmission"] = json!([{"request_id":"unknown","payload":"{}"}]);
        assert!(state(data, "client").is_err());
    }
}
