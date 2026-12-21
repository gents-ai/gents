use gents_service::args::ToolPackageArg;
use gents_service::state::StoredInitConfig;
use std::path::Path;

use anyhow::{Context, Result};
use serde::Serialize;

use crate::cli::*;
use crate::commands::config::{apply, binding, diff};
use crate::commands::init::{
    write_identity_only_home_metadata, IdentityOnlyHomeOptions, IdentityOnlyHomeSummary,
};
use crate::desired_state;
use crate::shared::*;
use crate::{print_json, resolve_config_access};
use gents_host::defaults::DEFAULT_NODE_NAME;
use gents_service::home_state::default_key_path;
use gents_service::home_state::read_init_config;
use gents_service::home_state::resolve_home_dir;

pub(crate) async fn provision(args: ProvisionArgs) -> Result<()> {
    let home_dir = resolve_home_dir(args.home.as_deref());
    let node_name = resolve_provision_node_name(&args);
    let owner = gents_service::home_state::client_identity_for(&home_dir).await?;
    let identity = ensure_home_identity(
        &home_dir,
        owner.did(),
        &node_name,
        IdentityBootstrap::from_args(&args)?,
        gents_host::args::store_key_custody(args.store_key_custody),
    )
    .await?;

    let (access, _) = resolve_config_access(Some(&home_dir), None).await?;
    let bound = binding::load_bound_manifest(binding::ManifestBindingOptions {
        root: &args.root,
        home: Some(&home_dir),
        graphql: None,
        bind_node_did: Some(ManifestNodeDidBindingArg::Home),
        force_rebind_concrete_did: true,
        access: Some(&access),
    })
    .await?
    .require_valid()?;

    let apply_report =
        apply::apply_bound_desired_manifest(&args.root, &access, &bound, false).await?;
    let diff_report = diff::diff_bound_desired_manifest(&args.root, &access, &bound).await?;
    let ok = apply_report.ok && diff_report.ok;
    let report = ProvisionReport {
        status: if ok { "provisioned" } else { "failed" },
        ok,
        home: home_dir.display().to_string(),
        root: args.root.display().to_string(),
        node_did: bound.context.target_node_did.clone(),
        identity,
        apply: apply_report,
        diff: diff_report,
        next_steps: next_steps(&home_dir, &args.root),
    };
    print_json(&serde_json::to_value(&report)?)?;

    if report.ok {
        Ok(())
    } else {
        anyhow::bail!("provision did not converge")
    }
}

#[derive(Debug, Serialize)]
struct ProvisionReport {
    status: &'static str,
    ok: bool,
    home: String,
    root: String,
    node_did: String,
    identity: ProvisionIdentityReport,
    apply: ConfigApplyReport,
    diff: desired_state::DesiredStateDiffReport,
    next_steps: Vec<String>,
}

#[derive(Debug, Serialize)]
struct ProvisionIdentityReport {
    status: &'static str,
    node_name: String,
    node_did: String,
    key_path: Option<String>,
    identity_backend: Option<String>,
    keychain_label: Option<String>,
    secure_enclave_label: Option<String>,
}

fn resolve_provision_node_name(args: &ProvisionArgs) -> String {
    if let Some(node_name) = args
        .node_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return node_name.to_string();
    }
    args.root
        .file_name()
        .and_then(|value| value.to_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(DEFAULT_NODE_NAME)
        .to_string()
}

struct IdentityBootstrap<'a> {
    backend: Option<IdentityBackendArg>,
    keychain_label: Option<&'a str>,
    secure_enclave_label: Option<&'a str>,
}

impl<'a> IdentityBootstrap<'a> {
    fn from_args(args: &'a ProvisionArgs) -> Result<Self> {
        let requested = [
            (args.bootstrap_file_identity, IdentityBackendArg::File),
            (
                args.bootstrap_macos_keychain,
                IdentityBackendArg::MacosKeychain,
            ),
            (
                args.bootstrap_macos_system_keychain,
                IdentityBackendArg::MacosSystemKeychain,
            ),
            (
                args.bootstrap_macos_secure_enclave,
                IdentityBackendArg::MacosSecureEnclave,
            ),
        ]
        .into_iter()
        .filter_map(|(set, backend)| set.then_some(backend))
        .collect::<Vec<_>>();
        if requested.len() > 1 {
            anyhow::bail!("bootstrap identity flags are mutually exclusive");
        }
        Ok(Self {
            backend: requested.first().copied(),
            keychain_label: args.keychain_label.as_deref(),
            secure_enclave_label: args.secure_enclave_label.as_deref(),
        })
    }
}

async fn ensure_home_identity(
    home_dir: &Path,
    owner: &str,
    node_name: &str,
    bootstrap: IdentityBootstrap<'_>,
    store_key_custody: gents_store::local::store_key::StoreKeyCustodyChoice,
) -> Result<ProvisionIdentityReport> {
    if let Some(config) = read_init_config(home_dir)? {
        if let Some(report) = existing_identity_report(home_dir, config)? {
            return Ok(report);
        }
    }

    let Some(identity_backend) = bootstrap.backend else {
        anyhow::bail!(
            "initialized home identity is required before provisioning {}; run `gents init --identity-only --home {}` for file-key development, or bootstrap the host identity backend first",
            home_dir.display(),
            home_dir.display()
        );
    };

    let data_dir = gents_service::home_state::default_data_dir(home_dir);
    let store_lock = crate::commands::init::lock_init_store(home_dir, &data_dir, false).await?;
    if let Some(report) = read_init_config(home_dir)?.and_then(report_from_stored_identity) {
        return Ok(report);
    }

    let key_path = match identity_backend {
        IdentityBackendArg::File => Some(default_key_path(home_dir, node_name)),
        IdentityBackendArg::MacosKeychain
        | IdentityBackendArg::MacosSystemKeychain
        | IdentityBackendArg::MacosSecureEnclave => None,
    };
    let initialized = write_identity_only_home_metadata(IdentityOnlyHomeOptions {
        home: home_dir,
        node_name,
        key_path: key_path.as_deref(),
        identity_backend,
        keychain_label: bootstrap.keychain_label,
        secure_enclave_label: bootstrap.secure_enclave_label,
        tool_package: ToolPackageArg::Readonly,
        tool_root: None,
        reset: false,
        store_key_custody,
        store_lock: &store_lock,
        owner,
        client_identity: None,
        registry: None,
    })
    .await
    .with_context(|| format!("initializing identity metadata in {}", home_dir.display()))?;
    Ok(report_from_initialized_identity(initialized))
}

/// An initialized home is reported as existing only when its signer loads, so
/// provisioning fails closed before opening the store or minting a key.
fn existing_identity_report(
    home_dir: &Path,
    config: StoredInitConfig,
) -> Result<Option<ProvisionIdentityReport>> {
    if config.node_did.trim().is_empty() {
        return Ok(None);
    }
    gents_service::home_state::load_initialized_home_identity(home_dir, &config)?;
    Ok(report_from_stored_identity(config))
}

fn report_from_stored_identity(config: StoredInitConfig) -> Option<ProvisionIdentityReport> {
    let node_did = config.node_did.trim().to_string();
    (!node_did.is_empty()).then_some(ProvisionIdentityReport {
        status: "existing",
        node_name: config.node_name,
        node_did,
        key_path: config.key_path,
        identity_backend: config.identity_backend,
        keychain_label: config.keychain_label,
        secure_enclave_label: config.secure_enclave_label,
    })
}

fn report_from_initialized_identity(summary: IdentityOnlyHomeSummary) -> ProvisionIdentityReport {
    ProvisionIdentityReport {
        status: "initialized",
        node_name: summary.node_name,
        node_did: summary.node_did,
        key_path: summary.key_path,
        identity_backend: summary.identity_backend,
        keychain_label: summary.keychain_label,
        secure_enclave_label: summary.secure_enclave_label,
    }
}

fn next_steps(home_dir: &Path, root: &Path) -> Vec<String> {
    vec![
        format!("gents runtime server --home {}", home_dir.display()),
        format!(
            "gents config diff --root {} --home {} --bind-node-did home",
            root.display(),
            home_dir.display()
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[nuclei::test]
    async fn existing_provision_identity_remains_readable_while_runtime_holds_the_store() {
        use gents_store::identity::NodeIdentity as _;
        let temp = tempfile::tempdir().unwrap();
        let owner =
            gents_store::identity::KeyIdentity::load_or_create(temp.path().join("owner.key"), None)
                .unwrap();
        let owner = owner.did();
        let home = temp.path().join("home");
        let original = ensure_home_identity(
            &home,
            owner,
            "owner",
            IdentityBootstrap {
                backend: Some(IdentityBackendArg::File),
                keychain_label: None,
                secure_enclave_label: None,
            },
            gents_store::local::store_key::StoreKeyCustodyChoice::File,
        )
        .await
        .unwrap();
        let before = std::fs::read(gents_store::local::home::init_config_path(&home)).unwrap();
        let runtime_lock = gents_store::local::home::lock_home_store(&home).unwrap();
        let observed = ensure_home_identity(
            &home,
            owner,
            "different-requested-name",
            IdentityBootstrap {
                backend: None,
                keychain_label: None,
                secure_enclave_label: None,
            },
            gents_store::local::store_key::StoreKeyCustodyChoice::File,
        )
        .await
        .unwrap();
        assert_eq!(observed.status, "existing");
        assert_eq!(observed.node_did, original.node_did);
        assert_eq!(observed.node_name, "owner");
        assert_eq!(
            std::fs::read(gents_store::local::home::init_config_path(&home)).unwrap(),
            before
        );
        drop(runtime_lock);

        let new_home = temp.path().join("new-home");
        let data = gents_service::home_state::default_data_dir(&new_home);
        std::fs::create_dir_all(&data).unwrap();
        let _held = gents_store::local::home::lock_store(&new_home, &data).unwrap();
        let error = match ensure_home_identity(
            &new_home,
            owner,
            "owner",
            IdentityBootstrap {
                backend: Some(IdentityBackendArg::File),
                keychain_label: None,
                secure_enclave_label: None,
            },
            gents_store::local::store_key::StoreKeyCustodyChoice::File,
        )
        .await
        {
            Ok(_) => panic!("bootstrap must hold the exclusive store lock"),
            Err(error) => error,
        };
        assert!(gents_store::local::home::store_lock_held(error.as_ref()).is_some());
        assert!(!gents_store::local::home::init_config_path(&new_home).exists());
    }
}
