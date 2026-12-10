use anyhow::{Context, Result};
use gents_pack::pack::resolved_pack::{materialize_cached_pack, resolve_pack_source, ResolvedPack};
use gents_pack::pack::PackManifest;

pub(crate) struct SubjectPack {
    pub(crate) source: gents_eval::runner::CellSource,
    pub(crate) manifest: PackManifest,
    _lease: Option<gents_store::local::file_lock::FileLock>,
}

impl SubjectPack {
    pub(crate) fn directory(&self) -> &std::path::Path {
        let gents_eval::runner::CellSource::Directory(dir) = &self.source;
        dir
    }

    pub(crate) fn default_agent(&self) -> Result<String> {
        let mut agents: Vec<&String> = self
            .manifest
            .metadata
            .inference_slots
            .iter()
            .flat_map(|slot| slot.agents.iter())
            .collect();
        agents.sort();
        agents.dedup();
        match agents.as_slice() {
            [only] => Ok((*only).clone()),
            _ => anyhow::bail!(
                "pack {} declares {} agents in its inference slots; name one as <pack>:<agent>",
                self.manifest.name,
                agents.len()
            ),
        }
    }
}

pub(crate) async fn resolve_subject_pack(
    home: &std::path::Path,
    spec: &str,
    registry: Option<&str>,
) -> Result<SubjectPack> {
    let path = std::path::Path::new(spec);
    if names_a_directory(spec) {
        let manifest_path = path.join("manifest.json");
        let manifest: PackManifest = serde_json::from_slice(
            &std::fs::read(&manifest_path)
                .with_context(|| format!("reading {}", manifest_path.display()))?,
        )
        .with_context(|| format!("parsing {}", manifest_path.display()))?;
        return Ok(SubjectPack {
            source: gents_eval::runner::CellSource::Directory(path.to_path_buf()),
            manifest,
            _lease: None,
        });
    }
    let pack = resolve_pack_source(spec, registry, home).await?;
    let manifest = pack.manifest().clone();
    let (root, lease) = materialize_cached_pack(home, &pack)?;
    Ok(SubjectPack {
        source: gents_eval::runner::CellSource::Directory(root),
        manifest,
        _lease: Some(lease),
    })
}

pub(crate) fn single_slot(manifest: &PackManifest) -> Result<&gents_pack::pack::PackInferenceSlot> {
    match manifest.metadata.inference_slots.as_slice() {
        [only] => Ok(only),
        slots => anyhow::bail!(
            "pack {} declares {} inference slots; expected exactly one",
            manifest.name,
            slots.len()
        ),
    }
}

pub(crate) fn single_slot_agent(manifest: &PackManifest) -> Result<(String, String)> {
    let slot = single_slot(manifest)?;
    match slot.agents.as_slice() {
        [only] => Ok((slot.name.clone(), only.clone())),
        agents => anyhow::bail!(
            "pack {} slot {} declares {} agents; expected exactly one",
            manifest.name,
            slot.name,
            agents.len()
        ),
    }
}

pub(super) fn names_a_directory(spec: &str) -> bool {
    let path = std::path::Path::new(spec);
    let archive = path.is_file()
        && path
            .extension()
            .is_some_and(|extension| extension == gents_pack::pack::archive::EXTENSION);
    !archive
        && (spec.starts_with(['.', '/', '~'])
            || (spec.contains(std::path::is_separator) && path.is_dir()))
}

pub(super) fn asset_cache_root(
    home: &std::path::Path,
    pack: &ResolvedPack,
) -> Result<std::path::PathBuf> {
    gents_pack::pack::materialize::cache_root(
        home,
        &pack.manifest().metadata.namespace,
        &pack.manifest().name,
        pack.digest(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[nuclei::test]
    async fn a_built_pack_archive_named_by_path_resolves_as_the_subject() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("subject");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("README.md"), "# subject\n").unwrap();
        std::fs::write(dir.join("pack_config.json"), "{}").unwrap();
        std::fs::write(
            dir.join("manifest.json"),
            serde_json::to_vec(&serde_json::json!({
                "manifest_version": 1,
                "name": "subject",
                "namespace": "acme",
                "version": "1.0.0",
                "description": "A subject pack.",
                "authors": ["tests"],
                "assets": ["README.md", "pack_config.json"],
                "config": "pack_config.json",
            }))
            .unwrap(),
        )
        .unwrap();
        let archive = root.path().join("subject.pack");
        super::super::build::build_pack(&dir, Some(&archive)).unwrap();
        let spec = archive.to_str().unwrap();

        assert!(!names_a_directory(spec));
        assert!(names_a_directory(dir.to_str().unwrap()));
        let home = root.path().join("home");
        let subject = resolve_subject_pack(&home, spec, None).await.unwrap();
        assert_eq!(subject.manifest.name, "subject");
        assert_ne!(subject.directory(), dir);
        assert!(subject.directory().join("manifest.json").is_file());
    }
}
