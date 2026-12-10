use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use bytes::Bytes;
use gents_desktop_bridge::host::framing::FrameStream;
use gents_desktop_bridge::host::local;
use gents_store::client_error::BridgeError;
use gents_store::client_error::BridgeErrorCode;
use gents_store::client_journal::paths::DesktopPaths;
use nuclei::process::Command;
use serde_json::{json, Value};

use crate::support::homes;

#[nuclei::test]
async fn a_retained_editor_cache_miss_stops_before_identity_or_store_startup() {
    let directory = tempfile::tempdir().unwrap();
    let paths = retained_history(directory.path().join("editor client")).await;
    let mut child = Command::new(env!("CARGO_BIN_EXE_gents-client-host"))
        .envs(homes::ProcessHomes::under(paths.root().parent().unwrap()).env())
        .args(["--stdio", "--editor-store", "--home"])
        .arg(paths.root())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut input = FrameStream::with_default_max(child.stdin.take().unwrap());
    let mut output = FrameStream::with_default_max(child.stdout.take().unwrap());
    let store = nuclei::time::timeout(Duration::from_secs(30), output.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let store: Value = serde_json::from_slice(&store).unwrap();
    assert_eq!(store["kind"], "store");
    assert_eq!(
        store["version"],
        gents_desktop_bridge::host::protocol::EDITOR_STORE_BOOTSTRAP_VERSION
    );
    assert_eq!(store["record"]["custody"], "macos-keychain");
    assert!(local::connect(&paths).await.is_err());
    let original_record = std::fs::read(paths.store_encryption_path()).unwrap();
    let mut second = Command::new(env!("CARGO_BIN_EXE_gents-client-host"))
        .envs(homes::ProcessHomes::under(paths.root().parent().unwrap()).env())
        .args(["--stdio", "--editor-store", "--home"])
        .arg(paths.root())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut second_input = FrameStream::with_default_max(second.stdin.take().unwrap());
    let mut second_output = FrameStream::with_default_max(second.stdout.take().unwrap());
    input
        .send(Bytes::from(
            serde_json::to_vec(&json!({"kind": "use", "bytes": null})).unwrap(),
        ))
        .await
        .unwrap();
    let error = nuclei::time::timeout(Duration::from_secs(30), output.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let error: Value = serde_json::from_slice(&error).unwrap();
    assert_eq!(error["kind"], "error");
    let failure: BridgeError = serde_json::from_value(error["error"].clone()).unwrap();
    assert_eq!(failure.code, BridgeErrorCode::LocalHistoryLocked);
    assert!(!failure.retryable);
    assert!(!paths.identity_key_path().exists());
    assert!(!paths.store_key_path().exists());
    assert!(!paths.node_data_dir().join("MANIFEST").exists());
    assert_eq!(
        std::fs::read(paths.store_encryption_path()).unwrap(),
        original_record
    );
    let status = nuclei::time::timeout(Duration::from_secs(10), child.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(!status.success());
    let next_store = nuclei::time::timeout(Duration::from_secs(30), second_output.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let next_store: Value = serde_json::from_slice(&next_store).unwrap();
    assert_eq!(next_store, store);
    second_input
        .send(Bytes::from(
            serde_json::to_vec(&json!({"kind":"use", "bytes":null})).unwrap(),
        ))
        .await
        .unwrap();
    let next_error = nuclei::time::timeout(Duration::from_secs(30), second_output.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let next_error: Value = serde_json::from_slice(&next_error).unwrap();
    assert_eq!(next_error, error);
    assert!(
        !nuclei::time::timeout(Duration::from_secs(10), second.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    assert_eq!(
        std::fs::read(paths.store_encryption_path()).unwrap(),
        original_record
    );
}

/// The custody record names a disposable Keychain item that was never created.
/// A successful cold open therefore requires the private cache exchange; any
/// native Keychain lookup would fail instead of silently authorizing startup.
#[nuclei::test]
async fn cached_editor_key_reopens_keychain_custody_without_a_native_item() {
    let directory = tempfile::tempdir().unwrap();
    let paths = retained_history(directory.path().join("cached editor")).await;
    let record = std::fs::read(paths.store_encryption_path()).unwrap();
    let cached_key = vec![29_u8; 32];
    let mut identity = None;
    for _ in 0..2 {
        let mut child = Command::new(env!("CARGO_BIN_EXE_gents-client-host"))
            .envs(homes::ProcessHomes::under(paths.root().parent().unwrap()).env())
            .args(["--serve", "--editor-store", "--home"])
            .arg(paths.root())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut input = FrameStream::with_default_max(child.stdin.take().unwrap());
        let mut output = FrameStream::with_default_max(child.stdout.take().unwrap());
        let bootstrap: Value = serde_json::from_slice(
            &nuclei::time::timeout(Duration::from_secs(30), output.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(bootstrap["kind"], "store");
        assert_eq!(
            bootstrap["record"],
            serde_json::from_slice::<Value>(&record).unwrap()
        );
        input
            .send(Bytes::from(
                serde_json::to_vec(&json!({"kind":"use", "bytes":cached_key})).unwrap(),
            ))
            .await
            .unwrap();
        let ready: Value = serde_json::from_slice(
            &nuclei::time::timeout(Duration::from_secs(30), output.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            ready["kind"], "ready",
            "cached startup did not complete: {ready}"
        );
        let mut connection = FrameStream::with_default_max(local::connect(&paths).await.unwrap());
        connection.send(Bytes::from(serde_json::to_vec(&json!({"kind":"hello", "version":gents_desktop_bridge::host::protocol::PROTOCOL_VERSION})).unwrap())).await.unwrap();
        let hello: Value = serde_json::from_slice(
            &nuclei::time::timeout(Duration::from_secs(10), connection.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(hello["kind"], "hello");
        let current = std::fs::read(paths.identity_key_path()).unwrap();
        if let Some(previous) = &identity {
            assert!(
                &current == previous,
                "cached reopen changed the client identity"
            );
        }
        identity = Some(current);
        assert!(
            !paths.store_key_path().exists(),
            "cached startup created plaintext key custody"
        );
        assert_eq!(
            std::fs::read(paths.store_encryption_path()).unwrap(),
            record
        );
        drop(connection);
        // SAFETY: this is the live disposable server above; its successful
        // handshake proves the listener and interrupt handler are installed.
        assert_eq!(
            unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGINT) },
            0
        );
        drop(input);
        assert!(nuclei::time::timeout(Duration::from_secs(30), child.wait())
            .await
            .unwrap()
            .unwrap()
            .success());
    }
}

/// Child::wait closes stdin. Keep it open until the store lock is released so
/// EOF cannot win the SIGTERM race; then close it to release Tokio's blocking
/// stdin read before waiting for the attachment's runtime to exit.
#[nuclei::test]
async fn terminating_an_editor_attachment_releases_its_unready_installation() {
    let directory = tempfile::tempdir().unwrap();
    let paths = retained_history(directory.path().join("cancelled editor")).await;
    let mut child = Command::new(env!("CARGO_BIN_EXE_gents-client-host"))
        .envs(homes::ProcessHomes::under(paths.root().parent().unwrap()).env())
        .args(["--stdio", "--editor-store", "--home"])
        .arg(paths.root())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let input = child.stdin.take().unwrap();
    let mut output = FrameStream::with_default_max(child.stdout.take().unwrap());
    let first = nuclei::time::timeout(Duration::from_secs(30), output.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let first: Value = serde_json::from_slice(&first).unwrap();
    assert_eq!(first["kind"], "store");
    // SAFETY: this is the live attachment created above; it installed its
    // termination handler before requesting the private store exchange.
    assert_eq!(
        unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) },
        0
    );
    nuclei::time::timeout(
        Duration::from_secs(10),
        gents_store::local::home::wait_for_store_release(paths.root(), paths.node_data_dir()),
    )
    .await
    .expect("the cancelled startup retained its store lock")
    .unwrap();
    drop(input);
    let status = nuclei::time::timeout(Duration::from_secs(10), child.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success(), "unexpected attachment exit: {status}");
    assert!(!paths.identity_key_path().exists());
    assert!(!paths.node_data_dir().join("MANIFEST").exists());
}

#[nuclei::test]
async fn closing_editor_input_releases_an_unready_installation() {
    use nuclei::io::AsyncReadExt;

    let directory = tempfile::tempdir().unwrap();
    let paths = retained_history(directory.path().join("closed editor")).await;
    let mut child = Command::new(env!("CARGO_BIN_EXE_gents-client-host"))
        .envs(homes::ProcessHomes::under(paths.root().parent().unwrap()).env())
        .args(["--stdio", "--editor-store", "--home"])
        .arg(paths.root())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut output = FrameStream::with_default_max(child.stdout.take().unwrap());
    let first = nuclei::time::timeout(Duration::from_secs(30), output.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let first: Value = serde_json::from_slice(&first).unwrap();
    assert_eq!(first["kind"], "store");
    drop(child.stdin.take());
    let status = nuclei::time::timeout(Duration::from_secs(10), child.wait())
        .await
        .unwrap()
        .unwrap();
    let mut error = String::new();
    nuclei::time::timeout(
        Duration::from_secs(10),
        child.stderr.take().unwrap().read_to_string(&mut error),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(status.code(), Some(1), "{status}: {error}");
    assert!(
        error.contains("editor secret storage disconnected"),
        "{error}"
    );
    nuclei::time::timeout(
        Duration::from_secs(10),
        gents_store::local::home::wait_for_store_release(paths.root(), paths.node_data_dir()),
    )
    .await
    .expect("input EOF retained the client store lock")
    .unwrap();
    assert!(!paths.identity_key_path().exists());
    assert!(!paths.node_data_dir().join("MANIFEST").exists());
}

async fn retained_history(root: PathBuf) -> DesktopPaths {
    let paths = DesktopPaths::from_root(root);
    paths.ensure_root_dirs().await.unwrap();
    {
        let _store =
            gents_store::local::home::lock_store(paths.root(), paths.node_data_dir()).unwrap();
        let record = gents_store::local::store_key::StoreEncryption::prepare(
            gents_store::local::store_key::StoreKeyCustodyChoice::Keychain,
            paths.store_key_path(),
            paths.node_data_dir(),
        )
        .unwrap();
        std::fs::write(
            paths.store_encryption_path(),
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();
    }
    paths
}
