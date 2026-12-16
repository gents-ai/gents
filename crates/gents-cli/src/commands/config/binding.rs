use std::path::Path;

use anyhow::Result;

use crate::cli::ManifestNodeDidBindingArg;
use crate::config_writes::ConfigAccess;
use crate::desired_state::{self, DesiredStateManifest, DesiredStateValidationReport};
use crate::print_json;
pub(crate) use gents_client_ops::access::resolve_target_node_did;

pub(crate) struct ManifestBindingOptions<'a> {
    pub(crate) root: &'a Path,
    pub(crate) home: Option<&'a Path>,
    pub(crate) graphql: Option<&'a str>,
    pub(crate) bind_node_did: Option<ManifestNodeDidBindingArg>,
    pub(crate) force_rebind_concrete_did: bool,
    pub(crate) access: Option<&'a ConfigAccess>,
}

pub(crate) struct BoundManifestLoad {
    pub(crate) bound: Option<BoundDesiredManifest>,
    pub(crate) report: DesiredStateValidationReport,
}

pub(crate) struct BoundDesiredManifest {
    pub(crate) context: ManifestBindingContext,
    pub(crate) manifest: DesiredStateManifest,
}

#[derive(Debug, Clone)]
pub(crate) struct ManifestBindingContext {
    pub(crate) target_node_did: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ManifestBindMode {
    Manifest,
    Home,
    Live,
}

impl ManifestBindMode {
    fn from_cli(value: Option<ManifestNodeDidBindingArg>) -> Self {
        match value {
            None => Self::Manifest,
            Some(ManifestNodeDidBindingArg::Home) => Self::Home,
            Some(ManifestNodeDidBindingArg::Live) => Self::Live,
        }
    }
}

impl BoundManifestLoad {
    pub(crate) fn require_valid(self) -> Result<BoundDesiredManifest> {
        if !self.report.is_ok() {
            print_json(&serde_json::to_value(&self.report)?)?;
            anyhow::bail!("desired-state manifest validation failed");
        }
        self.bound
            .ok_or_else(|| anyhow::anyhow!("validated manifest root produced no manifest"))
    }
}

pub(crate) async fn load_bound_manifest(
    options: ManifestBindingOptions<'_>,
) -> Result<BoundManifestLoad> {
    let root_display = options.root.display().to_string();
    let bind_mode = ManifestBindMode::from_cli(options.bind_node_did);
    let (mut manifest, mut initial_report) = desired_state::load_manifest_root(options.root);
    let mut decoded_for_target = None;
    if manifest.is_none() && bind_mode != ManifestBindMode::Manifest {
        let target =
            resolve_bound_node_did(bind_mode, options.home, options.graphql, options.access)
                .await?;
        (manifest, initial_report) =
            desired_state::load_manifest_root_for_owner(options.root, Some(&target));
        decoded_for_target = Some(target);
    }
    let Some(mut manifest) = manifest else {
        return Ok(BoundManifestLoad {
            bound: None,
            report: initial_report,
        });
    };

    let source_owners = manifest_node_dids(&manifest)?;

    if bind_mode == ManifestBindMode::Manifest {
        let target_node_did = manifest.node.node_did.clone();
        return Ok(BoundManifestLoad {
            bound: Some(BoundDesiredManifest {
                context: ManifestBindingContext { target_node_did },
                manifest,
            }),
            report: initial_report,
        });
    }

    let target_did = if let Some(target) = decoded_for_target {
        target
    } else {
        resolve_bound_node_did(bind_mode, options.home, options.graphql, options.access).await?
    };
    enforce_manifest_rebind_safety(&manifest, &target_did, options.force_rebind_concrete_did)?;
    let node_did_changed = source_owners.iter().any(|owner| owner != &target_did);
    rebind_manifest_node_did(&mut manifest, &target_did)?;
    if node_did_changed
        && has_derivable_agents(&manifest)
        && (bind_mode == ManifestBindMode::Home || options.graphql.is_none())
    {
        let runtime = require_local_runtime_identity(options.home, &target_did)?;
        rebind_manifest_agent_dids(&mut manifest, runtime.as_ref())?;
    }

    let report = validation_report_for_manifest(root_display, &manifest);
    Ok(BoundManifestLoad {
        bound: Some(BoundDesiredManifest {
            context: ManifestBindingContext {
                target_node_did: target_did,
            },
            manifest,
        }),
        report,
    })
}

fn validation_report_for_manifest(
    root_display: String,
    manifest: &DesiredStateManifest,
) -> DesiredStateValidationReport {
    let mut errors = Vec::new();
    desired_state::validate::validate_manifest(manifest, &mut errors);
    let counts = crate::shared::ConfigApplyCounts::from_config(manifest).unwrap_or_else(|error| {
        errors.push(format!("counting canonical config: {error}"));
        Default::default()
    });
    DesiredStateValidationReport {
        validation_scope: "offline_shape",
        status: if errors.is_empty() {
            "validated"
        } else {
            "invalid"
        },
        ok: errors.is_empty(),
        root: root_display,
        node_did: Some(manifest.node.node_did.clone()),
        counts,
        errors,
    }
}

async fn resolve_bound_node_did(
    bind_mode: ManifestBindMode,
    home: Option<&Path>,
    graphql: Option<&str>,
    access: Option<&ConfigAccess>,
) -> Result<String> {
    let bind_arg = match bind_mode {
        ManifestBindMode::Manifest => {
            anyhow::bail!("manifest binding mode does not resolve a runtime DID")
        }
        ManifestBindMode::Home => ManifestNodeDidBindingArg::Home,
        ManifestBindMode::Live => ManifestNodeDidBindingArg::Live,
    };
    gents_client_ops::access::resolve_bound_node_did(bind_arg, home, graphql, access).await
}

fn has_derivable_agents(manifest: &DesiredStateManifest) -> bool {
    manifest.agents.iter().any(|agent| {
        agent.creation_nonce.len() == 64
            && agent
                .creation_nonce
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    })
}

fn require_local_runtime_identity(
    home: Option<&Path>,
    target_did: &str,
) -> Result<std::sync::Arc<dyn gents_store::identity::NodeIdentity>> {
    let home_dir = gents_service::home_state::resolve_home_dir(home);
    let stored = gents_service::home_state::read_init_config(&home_dir)?.ok_or_else(|| {
        anyhow::anyhow!(
            "cannot re-derive imported agent identities: {} has no init.json",
            home_dir.display()
        )
    })?;
    anyhow::ensure!(
        stored.node_did.trim() == target_did,
        "cannot re-derive imported agent identities: {} belongs to node {}, not {target_did}",
        home_dir.display(),
        stored.node_did
    );
    let identity = gents_service::home_state::load_initialized_home_identity(&home_dir, &stored)?;
    anyhow::ensure!(
        identity.did() == target_did,
        "cannot re-derive imported agent identities: loaded runtime key resolves to {}, not {target_did}",
        identity.did()
    );
    Ok(identity)
}

mod owner;
use owner::{
    enforce_manifest_rebind_safety, manifest_node_dids, rebind_manifest_agent_dids,
    rebind_manifest_node_did,
};
