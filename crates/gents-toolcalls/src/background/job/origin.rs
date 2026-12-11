//! The origin of a job and the engine guard.
use std::path::Path;

use gents_protocol::job::JobOrigin;

use crate::background::job::admit::Refusal;
use gents_pack::pack::home_install::recorded_provenance;
use gents_pack::pack::{read_home_install_record, InstalledVia};
use gents_pack::plugin::store::InstalledPlugin;

/// Lean `callOrigin`: a call with a non-empty `script` is `dynamic`; any other
/// call is `installed`.
pub fn call_origin(script: Option<&str>) -> JobOrigin {
    if script.is_some_and(|script| !script.is_empty()) {
        JobOrigin::Dynamic
    } else {
        JobOrigin::Installed
    }
}

/// The engine guard: `plugin`'s owning pack must read `Operator` under
/// [`recorded_provenance`]. An unreadable record fails closed.
pub fn engine_guard(home: &Path, plugin: &InstalledPlugin) -> Result<(), Refusal> {
    let record = plugin
        .owner_pack_coordinate
        .as_deref()
        .and_then(|pack| read_home_install_record(home, pack).ok().flatten());
    let via = recorded_provenance(record.and_then(|record| record.installed_via));
    if via == InstalledVia::Operator {
        Ok(())
    } else {
        Err(Refusal::NotAvailable)
    }
}

/// The call that follows an [`engine_guard`] refusal.
pub fn engine_guard_next(plugin: &InstalledPlugin) -> String {
    let pack = plugin
        .owner_pack_coordinate
        .clone()
        .unwrap_or_else(|| format!("{}/{}", plugin.namespace, plugin.name));
    format!(
        "Next: reinstall {pack} with `gents config pack install`, or through config as an agent that holds pack authority (self_config.enable_pack_authority)"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installed(owner_pack_coordinate: Option<&str>) -> InstalledPlugin {
        InstalledPlugin {
            namespace: "fixture".into(),
            name: "widget".into(),
            version: "1.0.0".into(),
            digest: format!("sha256:{}", "e".repeat(64)),
            language: "rust".into(),
            declaration: gents_pack::pack::PackPlugin {
                name: "widget".into(),
                description: "fixture".into(),
                artifact: "plugins/widget.afb".into(),
                source: None,
                language: "rust".into(),
                input_schema: serde_json::json!({"type": "object"}),
                manifold: None,
                instructions: None,
                bind_dir: None,
                limits: None,
                model_slot: None,
                service: None,
                job: gents_protocol::job::PluginJobDeclaration(false),
                data: None,
                host_imports: Vec::new(),
                actor: None,
                actor_calls: Vec::new(),
            },
            granted: None,
            instructions: None,
            owner_pack_coordinate: owner_pack_coordinate.map(str::to_owned),
            owner_pack_digest: None,
            model_binding: None,
            data_unique_keys: Default::default(),
            data_collection_fields: Default::default(),
            data_collection_schemas: Default::default(),
            gents_version: None,
            install_variables: Default::default(),
        }
    }

    /// The guard asks only who installed the pack: a record it cannot verify
    /// still vouches, and an unreadable home still fails closed.
    #[test]
    fn the_engine_guard_reads_provenance_without_the_home_custody() {
        let home = tempfile::tempdir().unwrap();
        gents_pack::pack::write_home_install(
            home.path(),
            &gents_pack::pack::HomePackInstall {
                coordinate: "fixture/widget_pack".into(),
                version: "1.0.0".into(),
                digest: format!("sha256:{}", "a".repeat(64)),
                has_documents: false,
                assets: String::new(),
                dependency_assets: Vec::new(),
                plugins: Vec::new(),
                installed_at: "2026-01-01T00:00:00Z".into(),
                installed_via: Some(InstalledVia::Operator),
                source: None,
                source_history: Vec::new(),
                created_collections: Vec::new(),
                pack_identity: gents_pack::pack::InstallationIdentity::Bound {
                    coordinate: "fixture/widget_pack".into(),
                    install_nonce: "a".repeat(64),
                    pack_did: "did:key:zFixture".into(),
                },
            },
        )
        .unwrap();
        std::fs::write(
            gents_store::local::home::init_config_path(home.path()),
            b"{ not json",
        )
        .unwrap();
        assert!(engine_guard(home.path(), &installed(Some("fixture/widget_pack"))).is_ok());
        assert!(matches!(
            engine_guard(home.path(), &installed(None)),
            Err(Refusal::NotAvailable)
        ));
    }
}

#[cfg(test)]
mod conformance {
    use super::*;

    #[test]
    fn call_origin_matches_lean() {
        gents_lean_vocab::families::plugin_job_script_origin::replay::<JobOrigin>(|i| {
            gents_lean_vocab::families::plugin_job_script_origin::OriginOutput {
                origin: call_origin(i.call.script.as_deref()),
            }
        });
    }
}
