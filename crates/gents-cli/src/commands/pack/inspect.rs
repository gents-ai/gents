use anyhow::Result;
use gents_pack::pack::resolved_pack::{resolve_pack_source, ResolvedPack};
use serde_json::json;

use crate::cli::{PackDiffArgs, PackShowArgs, PackVerifyArgs};

pub(super) async fn show(args: PackShowArgs) -> Result<()> {
    let home = gents_service::home_state::resolve_home_dir(args.home.as_deref());
    let pack = resolve_pack_source(&args.package, args.registry.as_deref(), &home).await?;
    if args.config {
        return show_config(&pack);
    }
    let manifest = pack.manifest();
    let dependency_origins = manifest
        .metadata
        .dependencies
        .iter()
        .map(|dependency| {
            let (namespace, name) = gents_pack::pack::registry::split_pack_coordinate(dependency);
            Ok(json!({
                "pack": dependency,
                "origin_tag": gents_documents::pack_origin::pack_origin_tag(&format!("{namespace}/{name}"))?,
            }))
        })
        .collect::<Result<Vec<_>>>()?;
    let files = gents_pack::pack::declared_paths(manifest)
        .into_iter()
        .map(|path| {
            use sha2::Digest;
            let bytes = pack.asset(&path)?;
            Ok(json!({
                "path": path,
                "size_bytes": bytes.len(),
                "sha256": format!("{:x}", sha2::Sha256::digest(bytes)),
            }))
        })
        .collect::<Result<Vec<_>>>()?;
    crate::print_json(&json!({
        "origin_tag": gents_documents::pack_origin::pack_origin_tag(&format!("{}/{}", manifest.metadata.namespace, manifest.name))?,
        "source": pack.describe(),
        "dependency_origins": dependency_origins,
        "manifest": manifest,
        "digest": pack.digest(),
        "files": files,
    }))
}

fn show_config(pack: &ResolvedPack) -> Result<()> {
    let preview = gents_pack::pack::authoring::preview_config(pack.manifest(), &|path| {
        pack.asset(path).map(Vec::from)
    })?;
    crate::print_json(&preview)
}

pub(super) fn verify(args: PackVerifyArgs) -> Result<()> {
    let header = if args.target.starts_with("sha256:") {
        let home = gents_service::home_state::resolve_home_dir(args.home.as_deref());
        gents_pack::pack::store::PackStore::new(&home).verify(&args.target)?
    } else {
        let path = std::path::Path::new(&args.target);
        gents_pack::pack::authoring::verify_pack_file(path)?
    };
    crate::print_json(&json!({ "verified": true, "pack": header }))
}

const COMPARED_OWNER: &str = "did:key:zPackDiffPlaceholderOwner";

pub(super) async fn diff(args: PackDiffArgs) -> Result<()> {
    let home = gents_service::home_state::resolve_home_dir(args.home.as_deref());
    let a = resolve_pack_source(&args.a, args.registry.as_deref(), &home).await?;
    let b = resolve_pack_source(&args.b, args.registry.as_deref(), &home).await?;
    crate::print_json(&pack_diff(&a, &b)?)
}

pub(super) fn pack_diff(a: &ResolvedPack, b: &ResolvedPack) -> Result<serde_json::Value> {
    let (files_a, files_b) = (file_digests(a)?, file_digests(b)?);
    let (docs_a, docs_b) = (document_digests(a)?, document_digests(b)?);
    Ok(json!({
        "a": {"pack": a.manifest().name, "version": a.manifest().version, "digest": a.digest()},
        "b": {"pack": b.manifest().name, "version": b.manifest().version, "digest": b.digest()},
        "files": changes(&files_a, &files_b),
        "documents": changes(&docs_a, &docs_b),
    }))
}

fn file_digests(pack: &ResolvedPack) -> Result<std::collections::BTreeMap<String, String>> {
    use sha2::Digest;
    gents_pack::pack::declared_paths(pack.manifest())
        .into_iter()
        .map(|path| {
            let digest = format!("{:x}", sha2::Sha256::digest(pack.asset(&path)?));
            Ok((path, digest))
        })
        .collect()
}

fn document_digests(pack: &ResolvedPack) -> Result<std::collections::BTreeMap<String, String>> {
    if pack.manifest().config.is_none() {
        return Ok(Default::default());
    }
    let config = gents_pack::pack::load_pack_authoring_config(
        pack.manifest(),
        &gents_pack::pack::PackInstallOptions {
            node_did: COMPARED_OWNER.into(),
        },
        &|path| pack.asset(path).map(Vec::from),
        &|_| None,
    )?;
    config.document_digests()
}

fn changes(
    a: &std::collections::BTreeMap<String, String>,
    b: &std::collections::BTreeMap<String, String>,
) -> serde_json::Value {
    let added: Vec<&String> = b.keys().filter(|key| !a.contains_key(*key)).collect();
    let removed: Vec<&String> = a.keys().filter(|key| !b.contains_key(*key)).collect();
    let changed: Vec<&String> = a
        .iter()
        .filter(|(key, digest)| b.get(*key).is_some_and(|other| other != *digest))
        .map(|(key, _)| key)
        .collect();
    json!({"added": added, "removed": removed, "changed": changed})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[nuclei::test]
    async fn a_pack_and_its_edited_copy_differ_by_exactly_the_edit() {
        let home = tempfile::tempdir().unwrap();
        let original =
            super::super::test_support::fixture_pack_source("documents_fixture", home.path());
        let dir = tempfile::tempdir().unwrap();
        for path in gents_pack::pack::declared_paths(original.manifest()) {
            let target = dir.path().join(&path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(&target, original.asset(&path).unwrap()).unwrap();
        }
        let prompt = dir.path().join("tasks/fixture_worker_task/prompt.md");
        std::fs::write(&prompt, "a different prompt").unwrap();
        let edited = super::super::test_support::local_pack_source(dir.path(), home.path());

        let report = pack_diff(&original, &edited).unwrap();
        assert_eq!(
            report["files"]["changed"],
            json!(["tasks/fixture_worker_task/prompt.md"])
        );
        assert_eq!(report["files"]["added"], json!([]));
        assert_eq!(
            report["documents"]["changed"],
            json!(["Task/fixture-worker-task"])
        );
        assert_eq!(report["documents"]["removed"], json!([]));
    }

    #[nuclei::test]
    async fn show_config_prints_the_loaded_configuration_and_scenario() {
        let home = tempfile::tempdir().unwrap();
        let fixture_dir = super::super::test_support::fixture_dir("documents_fixture");
        let report = crate::request_helpers::capture_report(show(PackShowArgs {
            package: fixture_dir.to_str().unwrap().to_owned(),
            home: Some(home.path().to_path_buf()),
            registry: Some("http://127.0.0.1:1".to_owned()),
            config: true,
        }))
        .await
        .unwrap();
        assert_eq!(
            report["config"]["agents"][0]["agent_slot"],
            "fixture-worker"
        );
        assert_eq!(report["scenario"]["seed"]["collection"], "FixtureJob");
    }
}
