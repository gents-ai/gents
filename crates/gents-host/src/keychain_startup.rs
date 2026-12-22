//! Staying up until the macOS Keychain answers, before the server takes any
//! lock, port or home hold. A service manager restarts every exit, so a
//! Keychain refusal must be waited out rather than reported by exiting.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gents_service::home_state::{default_data_dir, read_init_config, resolve_home_dir};
use gents_service::keychain_wait::{self, Pause, WaitEnd};
use gents_store::local::home::{
    StoredInitConfig, KEYCHAIN_IDENTITY_BACKEND, SYSTEM_KEYCHAIN_IDENTITY_BACKEND,
};
use gents_store::local::store_key::{home_key_file, StoreKeyCustody};
use nuclei::sync::watch;

use crate::args::ServeArgs;
use crate::serve::wait_for_shutdown_signal;

/// Only a start the service manager supervises *and* that refuses to show
/// Keychain dialogs waits: an unanswered dialog is what keeps the Keychain
/// from answering, and a foreground `gents server` should report the refusal
/// while the operator is watching it.
pub(crate) fn should_wait(native_supervised_start: bool, no_keychain_prompts: bool) -> bool {
    native_supervised_start && no_keychain_prompts
}

/// A home's store key lives in the login Keychain only when its recorded
/// custody says so; file custody, no record, or no home never waits.
fn needs_wait<A, B>(config: &Option<StoredInitConfig<A, B>>) -> bool {
    config.as_ref().is_some_and(|config| {
        config.store_encryption.as_ref().is_some_and(|encryption| {
            matches!(encryption.custody, StoreKeyCustody::MacosKeychain { .. })
        })
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum KeychainIdentity {
    Login(String),
    System(String),
}

/// The macOS Keychain identity a `gents server` start of this home would load,
/// which is the only case that reads one there.
fn keychain_identity<A, B>(
    config: &StoredInitConfig<A, B>,
    explicit_key_path: bool,
) -> Option<KeychainIdentity> {
    if explicit_key_path
        || config
            .key_path
            .as_deref()
            .map(str::trim)
            .is_some_and(|path| !path.is_empty())
        || config.node_did.trim().is_empty()
    {
        return None;
    }
    let backend = config.identity_backend.as_deref().map(str::trim)?;
    let label = config
        .keychain_label
        .as_deref()
        .map(str::trim)
        .filter(|label| !label.is_empty())
        .map(str::to_owned)?;
    match backend {
        KEYCHAIN_IDENTITY_BACKEND => Some(KeychainIdentity::Login(label)),
        SYSTEM_KEYCHAIN_IDENTITY_BACKEND => Some(KeychainIdentity::System(label)),
        _ => None,
    }
}

/// Waits until the store key, the Keychain identity and the signing keys can be
/// read, a shutdown signal arrives, or the error will not pass on its own.
/// Returns `Readable` for every home the wait does not apply to, so the normal
/// path still reports its own errors.
pub(crate) async fn wait(args: &ServeArgs) -> anyhow::Result<WaitEnd> {
    let home_dir = resolve_home_dir(args.home.as_deref());
    let Ok(config) = read_init_config(&home_dir) else {
        return Ok(WaitEnd::Readable);
    };
    let store_key = if needs_wait(&config) {
        config
            .as_ref()
            .and_then(|config| config.store_encryption.clone())
    } else {
        None
    };
    let identity = config
        .as_ref()
        .and_then(|config| keychain_identity(config, args.key_path.is_some()));
    if store_key.is_none() && identity.is_none() {
        return Ok(WaitEnd::Readable);
    }
    let Ok(user_home) = gents_service::native_service::user_home() else {
        tracing::warn!(
            "the user home is unknown, so the Keychain wait record has nowhere to live; starting without a wait"
        );
        return Ok(WaitEnd::Readable);
    };
    let data_dir = args
        .data_dir
        .clone()
        .unwrap_or_else(|| default_data_dir(&home_dir));

    // One listener for the whole wait, so a signal that arrives during a
    // blocking lookup is still seen by the pause that follows it.
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let _shutdown = nuclei::spawn(async move {
        wait_for_shutdown_signal().await;
        let _ = shutdown_tx.send(true);
    });

    let key_file = home_key_file(&home_dir);
    let read = move || {
        let store_key = store_key.clone();
        let identity = identity.clone();
        let key_file = key_file.clone();
        let data_dir = data_dir.clone();
        async move {
            // Loading and probing only read: they never create a key, write the
            // init config or encrypt a plaintext store, so they need no store
            // lock. A failure the wait cannot outlast is left to the start,
            // which reports it with the context only that path has.
            nuclei::task::spawn_blocking(move || -> anyhow::Result<()> {
                let key = match &store_key {
                    Some(encryption) => Some(encryption.load(&key_file, &data_dir)?),
                    None => None,
                };
                if let Some(identity) = &identity {
                    let probe = match identity {
                        KeychainIdentity::Login(label) => {
                            gents_store::identity::probe_macos_keychain_identity(label)
                        }
                        KeychainIdentity::System(label) => {
                            gents_store::identity::probe_macos_system_keychain_identity(label)
                        }
                    };
                    keychain_wait::waitable_only(probe)?;
                }
                if let Some(key) = key {
                    keychain_wait::waitable_only(
                        gents_store::local::document_acp::probe_held_keys(&data_dir, &key),
                    )?;
                }
                Ok(())
            })
            .await?;
            Ok(())
        }
    };
    let pause = move |delay: Duration| {
        let mut shutdown_rx = shutdown_rx.clone();
        async move {
            nuclei::select! {
                _ = nuclei::time::sleep(delay) => Pause::Elapsed,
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
    use gents_store::local::home::SECURE_ENCLAVE_IDENTITY_BACKEND;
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

    #[test]
    fn a_keychain_identity_is_probed_only_when_serve_would_load_it_from_the_keychain() {
        let keychain = StoredInitConfig {
            identity_backend: Some("macos-keychain".into()),
            keychain_label: Some("fixture-identity".into()),
            ..config(None)
        };
        assert_eq!(
            keychain_identity(&keychain, false),
            Some(KeychainIdentity::Login("fixture-identity".to_owned()))
        );
        let labelled_with_space = StoredInitConfig {
            identity_backend: Some(" macos-keychain ".into()),
            keychain_label: Some(" fixture-identity ".into()),
            ..keychain.clone()
        };
        assert_eq!(
            keychain_identity(&labelled_with_space, false),
            Some(KeychainIdentity::Login("fixture-identity".to_owned()))
        );
        let system = StoredInitConfig {
            identity_backend: Some(SYSTEM_KEYCHAIN_IDENTITY_BACKEND.into()),
            keychain_label: Some("fixture-identity".into()),
            ..config(None)
        };
        assert_eq!(
            keychain_identity(&system, false),
            Some(KeychainIdentity::System("fixture-identity".to_owned()))
        );
    }

    #[test]
    fn no_identity_is_probed_for_a_key_file_an_explicit_key_path_or_another_backend() {
        let keychain = StoredInitConfig {
            identity_backend: Some("macos-keychain".into()),
            keychain_label: Some("fixture-identity".into()),
            ..config(None)
        };
        assert_eq!(keychain_identity(&keychain, true), None);

        let key_file = StoredInitConfig {
            key_path: Some(" /fixture/home/keys/fixture.pem ".into()),
            ..keychain.clone()
        };
        assert_eq!(keychain_identity(&key_file, false), None);

        let file_backend = StoredInitConfig {
            identity_backend: Some("file".into()),
            ..keychain.clone()
        };
        assert_eq!(keychain_identity(&file_backend, false), None);

        let secure_enclave = StoredInitConfig {
            identity_backend: Some(SECURE_ENCLAVE_IDENTITY_BACKEND.into()),
            ..keychain.clone()
        };
        assert_eq!(keychain_identity(&secure_enclave, false), None);

        let blank_label = StoredInitConfig {
            keychain_label: Some("  ".into()),
            ..keychain.clone()
        };
        assert_eq!(keychain_identity(&blank_label, false), None);

        let no_label = StoredInitConfig {
            keychain_label: None,
            ..keychain.clone()
        };
        assert_eq!(keychain_identity(&no_label, false), None);

        let blank_did = StoredInitConfig {
            node_did: "  ".into(),
            ..keychain.clone()
        };
        assert_eq!(keychain_identity(&blank_did, false), None);
    }
}
