use super::*;
use crate::local::storage_backend::incompatible_store;
#[cfg(not(target_os = "ios"))]
use serde_json::json;
#[cfg(not(target_os = "ios"))]
use storage::corekv::{AppendLog, Reader, Store, Writer};

#[cfg(not(target_os = "ios"))]
const ACCESS_TOKEN: &str = "at-rest-access-token-5f0c1d";
#[cfg(not(target_os = "ios"))]
const REFRESH_TOKEN: &str = "at-rest-refresh-token-9a7e42";

#[cfg(not(target_os = "ios"))]
fn arrival_log() -> AppendLog {
    AppendLog::new(b"s/arrival/c1/head".to_vec(), b"s/arrival/c1/row/".to_vec())
}

#[cfg(not(target_os = "ios"))]
async fn append_log_entry(store: &dyn Store, log: &AppendLog, entry: &[u8], once: &[u8]) {
    let mut txn = store.new_txn(false).await.unwrap();
    txn.append(log, entry, Some(once)).await.unwrap();
    txn.commit().await.unwrap();
}

#[cfg(not(target_os = "ios"))]
async fn read_log_head(store: &dyn Store, log: &AppendLog) -> Option<Vec<u8>> {
    let txn = store.new_txn(true).await.unwrap();
    let head = txn
        .get(log.head_key())
        .await
        .unwrap()
        .map(|value| value.to_vec());
    txn.discard();
    head
}

#[cfg(not(target_os = "ios"))]
async fn as_node(node: &defra_node::Node, document: &str) -> defra_node::QueryResponse {
    let actor = node
        .node_identity_did()
        .map(|did| did.parse().expect("the node's DID"));
    node.execute_request(defra_node::QueryRequest::new(document).with_identity(actor))
        .await
}

#[cfg(not(target_os = "ios"))]
async fn write_credential(node: &defra_node::Node) {
    crate::schema::ensure_runtime_schemas(node)
        .await
        .expect("schemas");
    let published = as_node(
        node,
        r#"mutation { create_Node(input: { node_did: "did:key:zA" }) { _docID } }"#,
    )
    .await;
    assert!(!published.has_errors(), "{:?}", published.errors);
    let node_doc =
        crate::graphql::created_doc_id(&json!({"data": published.data}), "Node").unwrap();
    let response = as_node(node, &format!(
            r#"mutation {{ create_OAuthCredential(input: {{ _nodeID: "{node_doc}", credential_id: "claude-oauth:did:key:zA", node_did: "did:key:zA", provider: "claude-oauth", access_token: "{ACCESS_TOKEN}", refresh_token: "{REFRESH_TOKEN}", is_fedramp: false, enabled: true }}) {{ _docID }} }}"#
        ))
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);
}

#[cfg(not(target_os = "ios"))]
async fn read_refresh_token(node: &defra_node::Node) -> Option<String> {
    let response = as_node(node, "{ OAuthCredential { refresh_token } }").await;
    assert!(!response.has_errors(), "{:?}", response.errors);
    response.data.as_ref()?["OAuthCredential"][0]["refresh_token"]
        .as_str()
        .map(str::to_owned)
}

#[cfg(not(target_os = "ios"))]
fn files_containing(root: &Path, needle: &[u8]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).expect("read store dir") {
            let path = entry.expect("store entry").path();
            if path.is_dir() {
                pending.push(path);
            } else if std::fs::read(&path)
                .expect("read store file")
                .windows(needle.len())
                .any(|window| window == needle)
            {
                found.push(path);
            }
        }
    }
    found
}

#[cfg(not(target_os = "ios"))]
fn file_key(temp: &tempfile::TempDir) -> (StoreEncryption, StoreKey, PathBuf) {
    let key_file = home_key_file(temp.path());
    let data = temp.path().join("data");
    let record = StoreEncryption::prepare(StoreKeyCustodyChoice::File, &key_file, &data).unwrap();
    let record_path = temp.path().join("store-encryption.json");
    std::fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
    std::fs::File::open(record_path)
        .unwrap()
        .sync_all()
        .unwrap();
    let key = record.initialize(&key_file, &data).expect("file store key");
    (record, key, key_file)
}

#[cfg(not(target_os = "ios"))]
#[nuclei::test]
async fn an_encrypted_store_keeps_credential_tokens_off_disk_and_reopens_with_its_key() {
    use crate::config_client::ConfigAccess;
    use crate::graphql::escape_graphql_string;
    use std::sync::Arc;

    let temp = tempfile::tempdir().unwrap();
    let identity =
        crate::identity::KeyIdentity::load_or_create(temp.path().join("identity.key"), None)
            .unwrap();
    let node_did = crate::identity::NodeIdentity::did(&identity);
    let (record, key, key_file) = file_key(&temp);
    assert_eq!(record.custody, StoreKeyCustody::File);
    let data = temp.path().join("data");

    let node = Arc::new(
        persistent_builder(
            &data,
            &key,
            crate::local::storage_backend::StoreMemory::SERVER,
        )
        .unwrap()
        .with_node_identity_did(node_did)
        .build()
        .await
        .unwrap(),
    );
    write_credential(&node).await;
    let access = ConfigAccess::local(node.clone());
    access
        .add_collection("type BudgetDocument { payload: String }")
        .await
        .unwrap();
    let payload = "large durable transcript ".repeat(44_000);
    access
        .write(
            "test.storage_budget",
            &format!(
                "mutation {{ create_BudgetDocument(input: {{ payload: \"{}\" }}) {{ _docID }} }}",
                escape_graphql_string(&payload),
            ),
        )
        .await
        .unwrap();
    drop(access);
    node.shutdown().await.expect("node shutdown");
    drop(node);
    for token in [ACCESS_TOKEN, REFRESH_TOKEN] {
        let leaked = files_containing(&data, token.as_bytes());
        assert!(leaked.is_empty(), "{token} is on disk in {leaked:?}");
    }

    let key = record.load(&key_file, &data).expect("recorded key");
    let reopened = Arc::new(
        persistent_builder(
            &data,
            &key,
            crate::local::storage_backend::StoreMemory::SERVER,
        )
        .unwrap()
        .with_node_identity_did(node_did)
        .build()
        .await
        .unwrap(),
    );
    assert_eq!(
        read_refresh_token(&reopened).await.as_deref(),
        Some(REFRESH_TOKEN)
    );
    let budget = ConfigAccess::local(reopened.clone())
        .execute("{ BudgetDocument { payload } }")
        .await
        .unwrap();
    assert_eq!(
        budget["data"]["BudgetDocument"][0]["payload"].as_str(),
        Some(payload.as_str())
    );
    reopened.shutdown().await.expect("node shutdown");

    let plain = temp.path().join("plain");
    reject_unrecorded_store(&plain).expect("an absent store has nothing to refuse");
    let mut plain_options = crate::local::storage_backend::regolith_options(
        crate::local::storage_backend::StoreMemory::SERVER,
    );
    plain_options.engine = plain_options
        .engine
        .compression(regolith::CompressionType::None);
    let control = defra_node::Node::builder()
        .with_node_identity_did(node_did)
        .data_path(&plain)
        .with_regolith_options(plain_options)
        .build()
        .await
        .unwrap();
    write_credential(&control).await;
    control.shutdown().await.expect("node shutdown");
    drop(control);
    assert!(
        !files_containing(&plain, REFRESH_TOKEN.as_bytes()).is_empty(),
        "the control store must expose the token, or the scan proves nothing"
    );
    let unrecorded = reject_unrecorded_store(&plain).unwrap_err();
    assert_eq!(
        incompatible_store(&unrecorded, &plain).map(|store| store.kind),
        Some(IncompatibleStoreKind::UnencryptedStore)
    );
}

#[cfg(not(target_os = "ios"))]
#[test]
fn a_removed_key_file_is_a_missing_key_refusal() {
    let temp = tempfile::tempdir().unwrap();
    let (record, _key, key_file) = file_key(&temp);
    std::fs::remove_file(&key_file).unwrap();
    let data = temp.path().join("data");

    let error = record.load(&key_file, &data).unwrap_err();
    let store = incompatible_store(&error, &data).expect("typed refusal");
    assert_eq!(store.kind, IncompatibleStoreKind::MissingStoreKey);
    assert!(!store.kind.made_by_older_version());
    assert!(
        error.to_string().contains("choose to set it aside"),
        "{error}"
    );
}

#[test]
fn only_a_definitely_absent_keychain_item_is_a_missing_key() {
    let data = Path::new("/tmp/gents-home/data");
    let missing = keychain_failure(crate::identity::macos::ERR_SEC_ITEM_NOT_FOUND, data);
    assert_eq!(
        incompatible_store(&missing, data).map(|store| store.kind),
        Some(IncompatibleStoreKind::MissingStoreKey)
    );

    for code in [-25308, -25293, -128, -34018] {
        let unavailable = keychain_failure(code, data);
        assert!(
            incompatible_store(&unavailable, data).is_none(),
            "Keychain status {code} must not refuse the store"
        );
        let typed = unavailable.unavailable().expect("typed unavailable key");
        assert_eq!(
            typed,
            &StoreKeyUnavailable::Refused {
                data_path: data.to_path_buf(),
                code
            }
        );
        assert!(unavailable.to_string().contains("the store is unchanged"));
    }
}

#[test]
fn an_unanswered_keychain_lookup_is_an_unavailable_key_naming_its_item() {
    let data = Path::new("/tmp/gents-home/data");
    let (release, held) = std::sync::mpsc::channel::<()>();
    let waited = std::time::Duration::from_millis(50);
    let error = read_keychain_key("store-unanswered", data, waited, move || {
        let _ = held.recv();
        Ok(Err(crate::identity::macos::ERR_SEC_ITEM_NOT_FOUND))
    })
    .unwrap_err();
    drop(release);

    assert!(incompatible_store(&error, data).is_none());
    assert_eq!(
        store_key_unavailable(&error),
        Some(&StoreKeyUnavailable::Unanswered {
            data_path: data.to_path_buf(),
            service: MACOS_KEYCHAIN_SERVICE,
            keychain_label: "store-unanswered".to_owned(),
            waited,
        })
    );
    let message = error.to_string();
    for named in [
        "/tmp/gents-home/data",
        MACOS_KEYCHAIN_SERVICE,
        "store-unanswered",
        #[cfg(not(target_os = "ios"))]
        "Always Allow",
        "the store is unchanged",
    ] {
        assert!(message.contains(named), "{message} does not name {named}");
    }
}

#[cfg(not(target_os = "ios"))]
#[nuclei::test]
async fn a_plaintext_home_upgrades_without_changing_identity_or_documents() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let identity =
        crate::identity::KeyIdentity::load_or_create(home.join("identity.key"), None).unwrap();
    let node_did = crate::identity::NodeIdentity::did(&identity);
    std::fs::write(
        crate::local::home::init_config_path(&home),
        serde_json::to_vec(&serde_json::json!({
            "home": home, "node_name": "a", "node_did": node_did,
            "key_path": "identity.key", "tool_ceiling": "readonly", "tool_root": null
        }))
        .unwrap(),
    )
    .unwrap();
    let data = crate::local::home::default_data_dir(&home);
    let plain = defra_node::Node::builder()
        .with_node_identity_did(node_did)
        .data_path(&data)
        .with_storage_backend(defra_node::StorageBackend::Regolith)
        .build()
        .await
        .unwrap();
    write_credential(&plain).await;
    plain.shutdown().await.expect("node shutdown");
    drop(plain);

    let log = arrival_log();
    let plaintext_store = storage::RegolithStore::open_with_options(
        &data,
        crate::local::storage_backend::regolith_options(
            crate::local::storage_backend::StoreMemory::SERVER,
        ),
    )
    .unwrap();
    append_log_entry(
        &plaintext_store,
        &log,
        b"first-arrival",
        b"s/arrival/c1/doc/first-arrival",
    )
    .await;
    append_log_entry(
        &plaintext_store,
        &log,
        b"second-arrival",
        b"s/arrival/c1/doc/second-arrival",
    )
    .await;
    let plaintext_head = read_log_head(&plaintext_store, &log).await.unwrap();
    plaintext_store.close().await.unwrap();
    drop(plaintext_store);

    let key = open_home_store_key_with_custody(&home, &data, StoreKeyCustodyChoice::File)
        .await
        .unwrap();
    let config = crate::local::home::read_init_config::<String, String>(&home)
        .unwrap()
        .unwrap();
    assert_eq!(config.node_did, node_did);
    assert_eq!(config.key_path.as_deref(), Some("identity.key"));
    assert!(config.store_encryption.is_some());
    assert!(files_containing(&data, REFRESH_TOKEN.as_bytes()).is_empty());
    let encrypted = persistent_builder(
        &data,
        &key,
        crate::local::storage_backend::StoreMemory::SERVER,
    )
    .unwrap()
    .with_node_identity_did(node_did)
    .build()
    .await
    .unwrap();
    assert_eq!(
        read_refresh_token(&encrypted).await.as_deref(),
        Some(REFRESH_TOKEN)
    );
    assert!(upgrade::pending_record(&data).unwrap().is_some());
    upgrade::finish(&data).unwrap();
    assert!(upgrade::pending_record(&data).unwrap().is_none());
    encrypted.shutdown().await.expect("node shutdown");
    drop(encrypted);

    let encrypted_store = storage::RegolithStore::open_with_options(
        &data,
        crate::local::storage_backend::regolith_options(
            crate::local::storage_backend::StoreMemory::SERVER,
        )
        .with_encryption_key(*key.0),
    )
    .unwrap();
    assert_eq!(
        read_log_head(&encrypted_store, &log).await,
        Some(plaintext_head.clone())
    );
    append_log_entry(
        &encrypted_store,
        &log,
        b"duplicate-arrival",
        b"s/arrival/c1/doc/second-arrival",
    )
    .await;
    assert_eq!(
        read_log_head(&encrypted_store, &log).await,
        Some(plaintext_head.clone())
    );
    append_log_entry(
        &encrypted_store,
        &log,
        b"third-arrival",
        b"s/arrival/c1/doc/third-arrival",
    )
    .await;
    assert_ne!(
        read_log_head(&encrypted_store, &log).await,
        Some(plaintext_head.clone())
    );
    encrypted_store.close().await.unwrap();
    drop(encrypted_store);

    open_home_store_key(&home, &data)
        .await
        .expect("recorded custody survives reopening");
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Prepared,
    Created,
    Loaded,
    UnencryptedStore,
    UnrecordedKeyFile,
    MissingStoreKey,
    ForeignVersion,
    FileCustodyUnsupported,
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum KeyFile {
    Absent,
    Unchanged,
    Created,
}

type CustodyStep = gents_lean_vocab::families::store_key_custody_load::Step<KeyFile, Outcome>;

fn custody_step<T>(
    store_data: bool,
    key_present: bool,
    done: Outcome,
    act: impl FnOnce(&Path, &Path) -> Result<T>,
) -> CustodyStep {
    let temp = tempfile::tempdir().unwrap();
    let key_file = home_key_file(temp.path());
    let data = temp.path().join("data");
    if key_present {
        assert!(crate::identity::publish_private_key_file(&key_file, &[7; STORE_KEY_LEN]).unwrap());
    }
    if store_data {
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("MANIFEST"), b"store exists").unwrap();
    }
    let before = std::fs::read(&key_file).ok();
    let result = act(&key_file, &data);
    let after = std::fs::read(&key_file).ok();
    let key_file = match (&before, &after) {
        (None, None) => KeyFile::Absent,
        (None, Some(_)) => KeyFile::Created,
        (Some(before), Some(after)) if before == after => KeyFile::Unchanged,
        _ => panic!("an existing key file was replaced or removed"),
    };
    let outcome = match &result {
        Ok(_) if matches!(key_file, KeyFile::Created) => Outcome::Created,
        Ok(_) => done,
        Err(StoreKeyError::UnrecordedKeyFile { .. }) => Outcome::UnrecordedKeyFile,
        Err(error) => match error.incompatible().map(|store| store.kind) {
            Some(IncompatibleStoreKind::UnencryptedStore) => Outcome::UnencryptedStore,
            Some(IncompatibleStoreKind::MissingStoreKey) => Outcome::MissingStoreKey,
            Some(IncompatibleStoreKind::ForeignVersion) => Outcome::ForeignVersion,
            Some(IncompatibleStoreKind::FileCustodyUnsupported) => Outcome::FileCustodyUnsupported,
            _ => panic!("{error}"),
        },
    };
    CustodyStep {
        outcome,
        key_file,
        older: result
            .err()
            .and_then(|error| Some(error.incompatible()?.kind.is_older())),
    }
}

fn file_record(current_version: bool) -> StoreEncryption {
    StoreEncryption {
        version: STORE_ENCRYPTION_VERSION + u32::from(!current_version),
        custody: StoreKeyCustody::File,
    }
}

#[test]
fn custody_steps_match_the_lean_model() {
    use gents_lean_vocab::families;
    families::store_key_custody_prepare::replay::<KeyFile, Outcome>(|i| {
        let choice = if i.keychain {
            StoreKeyCustodyChoice::Keychain
        } else {
            StoreKeyCustodyChoice::File
        };
        let step = custody_step(
            i.store_data,
            i.key_present,
            Outcome::Prepared,
            |key, data| StoreEncryption::prepare_for(choice, key, data, i.file_allowed),
        );
        gents_lean_vocab::family::recode(&step)
    });
    families::store_key_custody_load::replay::<KeyFile, Outcome>(|i| {
        custody_step(false, i.key_present, Outcome::Loaded, |key, data| {
            file_record(i.current_version).load_for(key, data, i.file_allowed)
        })
    });
    families::store_key_custody_resume::replay::<KeyFile, Outcome>(|i| {
        let step = custody_step(i.store_data, i.key_present, Outcome::Loaded, |key, data| {
            file_record(i.current_version).initialize_for(key, data, i.file_allowed)
        });
        gents_lean_vocab::family::recode(&step)
    });
}

#[test]
fn records_round_trip_through_their_persisted_shape() {
    let keychain = StoreEncryption {
        version: STORE_ENCRYPTION_VERSION,
        custody: StoreKeyCustody::MacosKeychain {
            keychain_label: "store-abc".into(),
        },
    };
    let value = serde_json::to_value(&keychain).unwrap();
    assert_eq!(
        value,
        serde_json::json!({"version": 1, "custody": "macos-keychain", "keychain_label": "store-abc"})
    );
    assert_eq!(
        serde_json::from_value::<StoreEncryption>(value).unwrap(),
        keychain
    );
    let file = serde_json::json!({"version": 1, "custody": "file"});
    assert_eq!(
        serde_json::from_value::<StoreEncryption>(file)
            .unwrap()
            .custody,
        StoreKeyCustody::File
    );
}

#[cfg(not(target_os = "ios"))]
#[test]
fn a_store_key_is_never_printed() {
    let temp = tempfile::tempdir().unwrap();
    let (_record, key, key_file) = file_key(&temp);
    let bytes = std::fs::read(key_file).unwrap();
    let debug = format!("{key:?}");
    assert_eq!(debug, "StoreKey([redacted])");
    assert!(!debug.contains(&format!("{:?}", bytes)));
}

#[test]
fn an_unrecorded_identity_file_is_preserved_for_every_custody_choice() {
    let temp = tempfile::tempdir().unwrap();
    let key_file = home_key_file(temp.path());
    crate::identity::load_or_create_file_identity(&key_file).unwrap();
    let original = std::fs::read(&key_file).unwrap();
    for choice in [StoreKeyCustodyChoice::File, StoreKeyCustodyChoice::Keychain] {
        let error =
            StoreEncryption::prepare(choice, &key_file, &temp.path().join("data")).unwrap_err();
        if cfg!(target_os = "ios") && choice == StoreKeyCustodyChoice::File {
            assert_eq!(
                error.incompatible().unwrap().kind,
                IncompatibleStoreKind::FileCustodyUnsupported
            );
        } else {
            assert!(error.to_string().contains("refusing to replace"), "{error}");
        }
        assert_eq!(std::fs::read(&key_file).unwrap(), original);
        crate::identity::load_file_identity(&key_file).unwrap();
    }
}
