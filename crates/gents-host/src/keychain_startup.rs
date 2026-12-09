//! Staying up until the macOS Keychain answers, before the server takes any
//! lock, port or home hold. A service manager restarts every exit, so a
//! Keychain refusal must be waited out rather than reported by exiting.

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gents_service::home_state::{default_data_dir, read_init_config, resolve_home_dir};
use gents_service::keychain_wait::{self, Pause, WaitEnd};
use gents_store::local::home::StoredInitConfig;
use gents_store::local::store_key::{home_key_file, StoreKeyCustody, StoreKeyError};
use tokio::sync::watch;

use crate::args::ServeArgs;
use crate::serve::wait_for_shutdown_signal;

/// Only a start the service manager supervises *and* that refuses to show
/// Keychain dialogs waits: an unanswered dialog is what keeps the Keychain
/// from answering, and a foreground `gents server` should report the refusal
/// while the operator is watching it.
#[allow(dead_code)] // the server start-up calls it
fn should_wait(native_supervised_start: bool, no_keychain_prompts: bool) -> bool {
    native_supervised_start && no_keychain_prompts
}

/// A home's store key lives in the login Keychain only when its recorded
/// custody says so; file custody, no record, or no home never waits.
#[allow(dead_code)] // the server start-up calls it
fn needs_wait<A, B>(config: &Option<StoredInitConfig<A, B>>) -> bool {
    config.as_ref().is_some_and(|config| {
        config.store_encryption.as_ref().is_some_and(|encryption| {
            matches!(encryption.custody, StoreKeyCustody::MacosKeychain { .. })
        })
    })
}

/// Waits until the store key can be read, a shutdown signal arrives, or the
/// error will not pass on its own. Returns `Readable` for every home the wait
/// does not apply to, so the normal path still reports its own errors.
#[allow(dead_code)] // the server start-up calls it
pub(crate) async fn wait(args: &ServeArgs) -> anyhow::Result<WaitEnd> {
    let home_dir = resolve_home_dir(args.home.as_deref());
    let Ok(config) = read_init_config(&home_dir) else {
        return Ok(WaitEnd::Readable);
    };
    if !needs_wait(&config) {
        return Ok(WaitEnd::Readable);
    }
    let Some(encryption) = config
        .as_ref()
        .and_then(|config| config.store_encryption.clone())
    else {
        return Ok(WaitEnd::Readable);
    };
    let Some(user_home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) else {
        tracing::warn!(
            "HOME is unset, so the Keychain wait record has nowhere to live; starting without a wait"
        );
        return Ok(WaitEnd::Readable);
    };
    let user_home = PathBuf::from(user_home);
    let data_dir = args
        .data_dir
        .clone()
        .unwrap_or_else(|| default_data_dir(&home_dir));

    // One listener for the whole wait, so a signal that arrives during a
    // blocking lookup is still seen by the pause that follows it.
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    tokio::spawn(async move {
        wait_for_shutdown_signal().await;
        let _ = shutdown_tx.send(true);
    });

    let key_file = home_key_file(&home_dir);
    let read = move || {
        let encryption = encryption.clone();
        let key_file = key_file.clone();
        let data_dir = data_dir.clone();
        async move {
            // Loading only reads: it never creates the key, writes the init
            // config or encrypts a plaintext store, so it needs no store lock.
            tokio::task::spawn_blocking(move || {
                let key = encryption.load(&key_file, &data_dir)?;
                drop(key);
                Ok::<(), StoreKeyError>(())
            })
            .await??;
            Ok(())
        }
    };
    let pause = move |delay: Duration| {
        let mut shutdown_rx = shutdown_rx.clone();
        async move {
            tokio::select! {
                _ = tokio::time::sleep(delay) => Pause::Elapsed,
                _ = shutdown_rx.changed() => Pause::Shutdown,
            }
        }
    };
    let now = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs())
    };

    keychain_wait::wait_until_readable(&keychain_wait::wait_file(&user_home), read, pause, now)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_store::local::store_key::{StoreEncryption, STORE_ENCRYPTION_VERSION};

    fn config(store_encryption: Option<StoreEncryption>) -> StoredInitConfig {
        StoredInitConfig {
            home: "/fixture/home".into(),
            node_name: "fixture".into(),
            node_did: "fixture-node".into(),
            key_path: None,
            identity_backend: None,
            keychain_label: None,
            secure_enclave_label: None,
            tool_package: None,
            tool_ceiling: "meta-only".into(),
            tool_root: None,
            store_encryption,
            document_acp: Default::default(),
            client_identity: None,
            registry: None,
        }
    }

    fn encryption(custody: StoreKeyCustody) -> StoreEncryption {
        StoreEncryption {
            version: STORE_ENCRYPTION_VERSION,
            custody,
        }
    }

    #[test]
    fn only_a_native_start_that_refuses_prompts_waits() {
        assert!(should_wait(true, true));
        assert!(!should_wait(true, false));
        assert!(!should_wait(false, true));
        assert!(!should_wait(false, false));
    }

    #[test]
    fn only_keychain_custody_needs_a_wait() {
        let no_config: Option<StoredInitConfig> = None;
        let in_keychain = encryption(StoreKeyCustody::MacosKeychain {
            keychain_label: "fixture".into(),
        });
        assert!(!needs_wait(&no_config));
        assert!(!needs_wait(&Some(config(None))));
        assert!(!needs_wait(&Some(config(Some(encryption(
            StoreKeyCustody::File,
        ))))));
        assert!(needs_wait(&Some(config(Some(in_keychain)))));
    }
}
