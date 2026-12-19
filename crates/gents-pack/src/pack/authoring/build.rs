use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use gents_fs_runner::beneath::{Access, ChildKind, Intent, Located, OpenRoot, RootDir, Walk};
use serde::Serialize;
use serde_json::json;

use crate::pack::{PackManifest, PackPlugin};

pub trait PluginCompiler {
    fn builder_id(&self) -> &str {
        BUILDER_ID
    }

    fn load_and_validate(&self, owner: &str, dir: &Path) -> Result<()>;
    /// Compiles the staged package `dir` into `out_path`, a file inside it.
    fn compile(&self, owner: &str, dir: &Path, out_path: &Path) -> Result<()>;
}

#[derive(Debug, Serialize)]
pub struct BuildReport {
    pub pack: String,
    pub namespace: String,
    pub version: String,
    pub digest: String,
    pub size_bytes: u64,
    pub out: PathBuf,
    pub plugins: Vec<PluginReport>,
    /// The pack's Page documents, by id.
    pub pages: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct PluginReport {
    pub name: String,
    pub artifact: String,
}

pub fn build_all(
    root: &Path,
    compiler: &dyn PluginCompiler,
    out: impl Fn(&Path) -> Result<Option<PathBuf>>,
) -> Result<Vec<BuildReport>> {
    let held = RootDir::open(root)?;
    let dirs: Vec<_> = held
        .entries()?
        .into_iter()
        .filter(|entry| {
            entry.kind == ChildKind::Directory
                && held.is_file(Path::new(&entry.name).join("manifest.json"))
        })
        .collect();
    anyhow::ensure!(
        !dirs.is_empty(),
        "no pack directories with a manifest.json were found under {}",
        root.display()
    );
    dirs.iter()
        .map(|entry| {
            let dir = root.join(&entry.name);
            build_pack(&held.subdir(&entry.name)?, compiler, out(&dir)?.as_deref())
                .with_context(|| format!("building {}", dir.display()))
        })
        .collect()
}

pub fn build_pack(
    dir: impl OpenRoot,
    compiler: &dyn PluginCompiler,
    out: Option<&Path>,
) -> Result<BuildReport> {
    let dir = dir
        .open_root()
        .context("opening the pack directory that holds manifest.json")?;
    let manifest_path = dir.path().join("manifest.json");
    let manifest_bytes = dir
        .read("manifest.json")
        .with_context(|| format!("reading the pack manifest at {}", manifest_path.display()))?;
    let manifest: PackManifest = serde_json::from_slice(&manifest_bytes)
        .with_context(|| format!("parsing the pack manifest at {}", manifest_path.display()))?;
    super::check::ensure_declared_schema_assets(&manifest)?;

    for plugin in &manifest.metadata.plugins {
        build_plugin(&dir, &manifest, plugin, compiler)?;
    }
    let out = out_path(&dir, &manifest, out)?;
    pack_directory(&dir, &manifest, &Located::at(&out, Intent::Create)?, out)
}

/// Packs a directory whose plugins are already artifacts: prebuilt ones, or
/// ones a compiler just produced. Without `out` the pack lands beside the
/// directory.
pub fn pack_built(dir: impl OpenRoot, out: Option<&Located>) -> Result<BuildReport> {
    let dir = dir.open_root()?;
    let manifest = super::check::read_manifest(&dir)?;
    super::check::ensure_declared_schema_assets(&manifest)?;
    match out {
        Some(out) => pack_directory(&dir, &manifest, out, out.path()),
        None => {
            let out = out_path(&dir, &manifest, None)?;
            pack_directory(&dir, &manifest, &Located::at(&out, Intent::Create)?, out)
        }
    }
}

/// A pack's plugins with `source`, which only a compiler turns into artifacts.
pub fn plugins_with_source(manifest: &PackManifest) -> Vec<&str> {
    manifest
        .metadata
        .plugins
        .iter()
        .filter(|plugin| plugin.source.is_some())
        .map(|plugin| plugin.name.as_str())
        .collect()
}

/// Where `pack_built` writes the pack of `dir` when given no output path.
pub fn built_pack_path(dir: &Path, manifest: &PackManifest) -> PathBuf {
    dir.parent()
        .unwrap_or_else(|| Path::new("."))
        .join(built_pack_name(manifest))
}

/// The file name a build gives the pack of `manifest`.
pub fn built_pack_name(manifest: &PackManifest) -> String {
    crate::pack::archive::format::pack_file_name(
        &format!("{}/{}", manifest.metadata.namespace, manifest.name),
        &manifest.version,
    )
}

fn out_path(dir: &RootDir, manifest: &PackManifest, out: Option<&Path>) -> Result<PathBuf> {
    Ok(match out {
        Some(out) => out.to_path_buf(),
        None => built_pack_path(dir.path(), manifest),
    })
}

/// Packs `dir` into `out` through a staged sibling renamed over it in the
/// directory `out` was resolved in; `shown` is the path the report names.
fn pack_directory(
    dir: &RootDir,
    manifest: &PackManifest,
    out: &Located,
    shown: PathBuf,
) -> Result<BuildReport> {
    // A Page document the webview would refuse never gets packed.
    let checked = super::check::lint_pack_pages(dir, manifest)?;
    let linted = checked.linted;
    let refused: Vec<String> = linted
        .iter()
        .filter(|(_, findings)| !findings.is_empty())
        .map(|(name, findings)| {
            format!(
                "page {name:?}: {}",
                crate::plugin::ux::lint::describe(findings)
            )
        })
        .collect();
    anyhow::ensure!(
        refused.is_empty(),
        "the static lint refuses the pack's pages:\n{}",
        refused.join("\n")
    );
    let pages: Vec<String> = linted.into_iter().map(|(name, _)| name).collect();
    for page in &checked.built {
        let current = dir
            .read(&page.output)
            .is_ok_and(|held| held == page.module.as_bytes());
        if !current {
            publish(dir, &page.output, page.module.as_bytes())?;
        }
    }

    let mut packed = None;
    out.replace_with(|file| -> Result<()> {
        let mut writer = std::io::BufWriter::new(&mut *file);
        let header = crate::pack::archive::write_built_pack(
            dir,
            &mut writer,
            &crate::pack::core_packs::runtime_release(),
        )
        .with_context(|| format!("packing {}", dir.path().display()))?;
        std::io::Write::flush(&mut writer).context("writing the pack")?;
        drop(writer);
        let size_bytes = file.metadata().context("sizing the pack")?.len();
        packed = Some((header, size_bytes));
        Ok(())
    })
    .with_context(|| format!("writing {}", shown.display()))?;
    let (header, size_bytes) = packed.context("the pack was not written")?;

    Ok(BuildReport {
        pack: manifest.name.clone(),
        namespace: manifest.metadata.namespace.clone(),
        version: manifest.version.clone(),
        digest: header.digest,
        size_bytes,
        out: shown,
        plugins: manifest
            .metadata
            .plugins
            .iter()
            .map(|plugin| PluginReport {
                name: plugin.name.clone(),
                artifact: plugin.artifact.clone(),
            })
            .collect(),
        pages,
    })
}

/// Why a pack does not hold what a plugin of it is built or packed from.
#[derive(Debug, thiserror::Error)]
pub enum PluginPreflightError {
    #[error("plugin {plugin:?} has no source and its artifact is missing: {artifact}")]
    MissingArtifact { plugin: String, artifact: String },
    #[error("plugin {plugin:?} declares language {language:?}, which gents cannot build")]
    UnbuildableLanguage { plugin: String, language: String },
    #[error("plugin {plugin:?} declares source {source_dir:?}, which is not a directory")]
    SourceNotDirectory {
        plugin: String,
        source_dir: String,
        entry: &'static str,
    },
    #[error("plugin {plugin:?} has no {entry} in {source_dir}")]
    MissingEntry {
        plugin: String,
        source_dir: String,
        entry: &'static str,
    },
}

impl PluginPreflightError {
    /// The file, relative to the pack, whose absence is the refusal: the
    /// artifact of a plugin with no `source`, else its entry file.
    pub fn missing_file(&self) -> Option<PathBuf> {
        match self {
            Self::MissingArtifact { artifact, .. } => Some(PathBuf::from(artifact)),
            Self::UnbuildableLanguage { .. } => None,
            Self::SourceNotDirectory {
                source_dir, entry, ..
            }
            | Self::MissingEntry {
                source_dir, entry, ..
            } => Some(Path::new(source_dir).join(entry)),
        }
    }
}

/// What a pack holds before a plugin of it is built or packed: the artifact
/// of a plugin with no `source`, else the entry file its language's build
/// reads. Returns that `source` and its entry file.
pub fn plugin_preflight<F, D>(
    plugin: &PackPlugin,
    is_file: F,
    is_dir: D,
) -> std::result::Result<Option<(&str, &'static str)>, PluginPreflightError>
where
    F: Fn(&Path) -> bool,
    D: Fn(&Path) -> bool,
{
    let name = || plugin.name.clone();
    let Some(source) = &plugin.source else {
        if !is_file(Path::new(&plugin.artifact)) {
            return Err(PluginPreflightError::MissingArtifact {
                plugin: name(),
                artifact: plugin.artifact.clone(),
            });
        }
        return Ok(None);
    };
    let entry = plugin_entry(&plugin.language).ok_or_else(|| {
        PluginPreflightError::UnbuildableLanguage {
            plugin: name(),
            language: plugin.language.clone(),
        }
    })?;
    if !is_dir(Path::new(source)) {
        return Err(PluginPreflightError::SourceNotDirectory {
            plugin: name(),
            source_dir: source.clone(),
            entry,
        });
    }
    if !is_file(&Path::new(source).join(entry)) {
        return Err(PluginPreflightError::MissingEntry {
            plugin: name(),
            source_dir: source.clone(),
            entry,
        });
    }
    Ok(Some((source, entry)))
}

/// Compiles one plugin's source into its artifact. The declaration is
/// validated before anything is staged, so its artifact names a path beneath
/// the pack. The source is mirrored through held handles into
/// `target/plugins/<name>`, the compiler runs on that staged directory by its
/// path and writes into it, and what it wrote is read back through the staged
/// handle and published into the pack through the pack's own.
pub fn build_plugin(
    dir: impl OpenRoot,
    manifest: &PackManifest,
    plugin: &PackPlugin,
    compiler: &dyn PluginCompiler,
) -> Result<()> {
    let dir = &dir.open_root()?;
    plugin
        .validate()
        .with_context(|| format!("in the pack directory {}", dir.path().display()))?;
    let preflight = plugin_preflight(plugin, |path| dir.is_file(path), |path| dir.is_dir(path))
        .with_context(|| format!("in the pack directory {}", dir.path().display()))?;
    let Some((source, entry)) = preflight else {
        return Ok(());
    };
    let owner = format!("plugin {:?}", plugin.name);
    let source = Path::new(source);
    let staged = dir.create_dir_all(Path::new("target").join("plugins").join(&plugin.name))?;
    mirror(dir, source, &staged)?;
    let is_js_or_ts = matches!(
        plugin.language.trim().to_ascii_lowercase().as_str(),
        "js" | "javascript" | "ts" | "typescript"
    );
    let runtime_target_line = if is_js_or_ts
        && (plugin.bind_dir.is_some() || !plugin.host_imports.is_empty() || plugin.actor.is_some())
    {
        "target = \"wasm32-wasip1\"\n"
    } else {
        ""
    };
    write_if_changed(
        &staged,
        "afb.toml",
        format!(
            "[format]\nversion = \"1.0\"\n\n[package]\nname = {}\nnamespace = {}\nversion = {}\n\
             language = {}\nentry = {}\n\n[runtime]\nmin = \"0.1.0\"\n{runtime_target_line}",
            toml_string(&plugin.name),
            toml_string(&manifest.metadata.namespace),
            toml_string(&manifest.version),
            toml_string(&plugin.language),
            toml_string(entry),
        )
        .as_bytes(),
    )?;
    let manifold = plugin.manifold.clone().unwrap_or_else(|| {
        json!({"fs": "None", "net": "None", "env": "None", "crypto": false, "child_process": false})
    });
    write_if_changed(&staged, "manifold.json", &serde_json::to_vec(&manifold)?)?;

    let stamp = Path::new("target").join("gents-build.stamp");
    let source_digest = format!("{} {}", compiler.builder_id(), tree_digest(&staged)?);
    if let (Ok(recorded), Ok(artifact)) =
        (staged.read_to_string(&stamp), dir.read(&plugin.artifact))
    {
        if recorded
            == format!(
                "{source_digest} {}",
                gents_protocol::digest::sha256_hex(&artifact)
            )
        {
            return Ok(());
        }
    }
    let built = Path::new("target").join(STAGED_ARTIFACT);
    staged.create_dir_all("target")?;
    staged.remove_if_present(&built)?;
    compiler.load_and_validate(&owner, staged.path())?;
    compiler.compile(&owner, staged.path(), &staged.path().join(&built))?;
    let artifact = staged
        .read(&built)
        .with_context(|| format!("reading {}", staged.path().join(&built).display()))?;
    publish(dir, &plugin.artifact, &artifact)?;
    staged
        .write(
            &stamp,
            format!(
                "{source_digest} {}",
                gents_protocol::digest::sha256_hex(&artifact)
            ),
        )
        .with_context(|| format!("writing {}", staged.path().join(&stamp).display()))
}

pub const BUILDER_ID: &str = concat!("gents/", env!("CARGO_PKG_VERSION"));

/// The file, in a staged plugin's `target`, its compiler writes the artifact to.
const STAGED_ARTIFACT: &str = "gents-build.afb";

fn tree_digest(dir: &RootDir) -> Result<String> {
    use sha2::Digest;
    let mut files = Vec::new();
    dir.walk(|entry| {
        if entry.relative() == Path::new("target") {
            return Ok(Walk::Skip);
        }
        if entry.kind() != ChildKind::Directory {
            files.push((entry.relative().to_path_buf(), entry.read()?));
        }
        Ok(Walk::Enter)
    })
    .with_context(|| format!("reading {}", dir.path().display()))?;
    files.sort_by(|left, right| left.0.cmp(&right.0));
    let mut hasher = sha2::Sha256::new();
    for (relative, bytes) in files {
        hasher.update(relative.to_string_lossy().as_bytes());
        hasher.update([0]);
        hasher.update((bytes.len() as u64).to_be_bytes());
        hasher.update(&bytes);
    }
    Ok(gents_protocol::digest::lower_hex(hasher.finalize()))
}

pub fn plugin_entry(language: &str) -> Option<&'static str> {
    Some(match language.trim().to_ascii_lowercase().as_str() {
        "rust" => "source/main.rs",
        "go" | "golang" => "source/main.go",
        "c" => "source/main.c",
        "cpp" | "c++" | "cxx" | "cc" => "source/main.cpp",
        "js" | "javascript" => "source/main.js",
        "ts" | "typescript" => "source/main.ts",
        "python" | "py" => "source/main.py",
        "ruby" | "rb" => "source/main.rb",
        _ => return None,
    })
}

fn toml_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_owned())
}

/// Mirrors the plugin source `source` of `pack` into `to`. Each file is read
/// through the pack root, so a link in the source is copied as the file it
/// resolves to beneath the pack, and one leading out of the pack is refused.
fn mirror(pack: &RootDir, source: &Path, to: &RootDir) -> Result<()> {
    mirror_level(pack, source, &pack.subdir(source)?, to, true)
}

fn mirror_level(
    pack: &RootDir,
    relative: &Path,
    from: &RootDir,
    to: &RootDir,
    top: bool,
) -> Result<()> {
    let mut kept = std::collections::BTreeSet::new();
    for entry in from
        .entries()
        .with_context(|| format!("reading {}", from.path().display()))?
    {
        let name = entry.name;
        if name == "target" || name.to_string_lossy().starts_with('.') {
            continue;
        }
        let below = relative.join(&name);
        if entry.kind == ChildKind::Directory {
            mirror_level(
                pack,
                &below,
                &from.subdir(&name)?,
                &to.create_dir_all(&name)?,
                false,
            )?;
        } else {
            let bytes = pack
                .read(&below)
                .with_context(|| format!("reading {}", pack.path().join(&below).display()))?;
            write_if_changed(to, &name, &bytes)?;
        }
        kept.insert(name);
    }
    for entry in to
        .entries()
        .with_context(|| format!("reading {}", to.path().display()))?
    {
        let name = entry.name;
        let generated =
            top && matches!(name.to_str(), Some("target" | "afb.toml" | "manifold.json"));
        if generated || kept.contains(&name) {
            continue;
        }
        to.remove(&name)
            .with_context(|| format!("removing {}", to.path().join(&name).display()))?;
    }
    Ok(())
}

/// Publishes `bytes` as the build output `relative` of `dir`: staged beside
/// its name in the held directory and renamed over it, so a reader sees the
/// old output or the new, and no file the name was linked to is written
/// through. A symbolic link at the name, or a file with a second hard link,
/// is refused: an output is its own file, never an alias of an authored one.
pub(super) fn publish(dir: &RootDir, relative: impl AsRef<Path>, bytes: &[u8]) -> Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::MetadataExt as _;
    let relative = relative.as_ref();
    let shown = dir.path().join(relative);
    let name = relative
        .file_name()
        .with_context(|| format!("the build output {} names no file", shown.display()))?;
    let held = match relative.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => dir.create_dir_all(parent),
        _ => Ok(dir.clone()),
    }
    .with_context(|| format!("opening the directory of {}", shown.display()))?;
    let target = held
        .without_links()
        .locate_relative(Path::new(name), Intent::Create)
        .with_context(|| {
            format!(
                "the build output {} is refused; it must be a regular file of its own",
                shown.display()
            )
        })?;
    if target.exists() {
        let file = target
            .open(Access::Read)
            .with_context(|| format!("reading {}", shown.display()))?;
        let links = file
            .metadata()
            .with_context(|| format!("reading {}", shown.display()))?
            .nlink();
        anyhow::ensure!(
            links == 1,
            "the build output {} is a hard link to another file; remove it so the build can \
             write a file of its own",
            shown.display()
        );
    }
    target
        .replace_with(|file| -> Result<()> {
            file.write_all(bytes)?;
            Ok(())
        })
        .with_context(|| format!("writing {}", shown.display()))
}

fn write_if_changed(dir: &RootDir, name: impl AsRef<Path>, bytes: &[u8]) -> Result<()> {
    let name = name.as_ref();
    if dir.read(name).is_ok_and(|current| current == bytes) {
        return Ok(());
    }
    dir.write(name, bytes)
        .with_context(|| format!("writing {}", dir.path().join(name).display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{RefusingCompiler, WritingCompiler};

    #[test]
    fn preflight_names_the_file_whose_absence_refuses_the_plugin() {
        let plugin = |source: Option<&str>, language: &str| -> PackPlugin {
            let mut plugin = json!({
                "name": "format_check", "description": "Checks formatting",
                "artifact": "plugins/format_check.afb", "language": language,
                "input_schema": {"type": "object", "properties": {}}
            });
            if let Some(source) = source {
                plugin["source"] = json!(source);
            }
            serde_json::from_value(plugin).unwrap()
        };
        let missing = |plugin: &PackPlugin, files: &[&str], dirs: &[&str]| {
            plugin_preflight(
                plugin,
                |path| files.iter().any(|file| Path::new(file) == path),
                |path| dirs.iter().any(|dir| Path::new(dir) == path),
            )
            .map(|held| held.map(|(source, entry)| (source.to_owned(), entry)))
            .map_err(|error| (error.missing_file(), error.to_string()))
        };

        let sourced = plugin(Some("plugin_src"), "rust");
        let (path, text) = missing(&sourced, &["plugin_src/main.rs"], &["plugin_src"]).unwrap_err();
        assert_eq!(path, Some(PathBuf::from("plugin_src/source/main.rs")));
        assert!(
            text.contains("has no source/main.rs in plugin_src"),
            "{text}"
        );

        let (path, text) = missing(&sourced, &[], &[]).unwrap_err();
        assert_eq!(path, Some(PathBuf::from("plugin_src/source/main.rs")));
        assert!(text.contains("which is not a directory"), "{text}");

        assert_eq!(
            missing(&sourced, &["plugin_src/source/main.rs"], &["plugin_src"]).unwrap(),
            Some(("plugin_src".to_owned(), "source/main.rs"))
        );

        let prebuilt = plugin(None, "rust");
        let (path, _) = missing(&prebuilt, &[], &[]).unwrap_err();
        assert_eq!(path, Some(PathBuf::from("plugins/format_check.afb")));
        assert_eq!(
            missing(&prebuilt, &["plugins/format_check.afb"], &[]).unwrap(),
            None
        );

        let (path, text) = missing(&plugin(Some("plugin_src"), "cobol"), &[], &[]).unwrap_err();
        assert_eq!(path, None);
        assert!(text.contains("which gents cannot build"), "{text}");
    }

    fn write_plain_pack(root: &Path, name: &str) {
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(root.join("README.md"), b"# a plain pack").unwrap();
        let manifest = json!({
            "manifest_version": 1,
            "name": name,
            "version": "1.0.0",
            "description": "A plain pack with no plugins",
            "authors": ["gents-ai contributors"],
            "tags": ["example"],
            "assets": ["README.md"],
            "dependencies": [],
        });
        std::fs::write(
            root.join("manifest.json"),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
    }

    fn write_plugin_pack(root: &Path, name: &str, plugin: serde_json::Value) {
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(root.join("README.md"), b"# a plugins pack").unwrap();
        let manifest = json!({
            "manifest_version": 1,
            "name": name,
            "version": "0.1.0",
            "description": "A pack that is nothing but capabilities",
            "authors": ["gents-ai contributors"],
            "tags": ["plugins"],
            "assets": ["README.md", plugin["artifact"]],
            "plugins": [plugin],
        });
        std::fs::write(
            root.join("manifest.json"),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn a_pack_with_no_plugins_builds_and_packs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("plain_pack");
        write_plain_pack(&root, "plain_pack");
        let (compiler, _called) = RefusingCompiler::new();

        let out = dir.path().join("out.pack");
        let report = build_pack(&root, &compiler, Some(&out)).unwrap();

        assert_eq!(report.pack, "plain_pack");
        assert_eq!(report.version, "1.0.0");
        assert!(report.plugins.is_empty());
        assert_eq!(report.out, out);
        assert!(out.is_file());
        assert_eq!(report.size_bytes, std::fs::metadata(&out).unwrap().len());

        let packed =
            crate::pack::archive::PackArchive::from_bytes(&std::fs::read(&out).unwrap()).unwrap();
        assert_eq!(packed.digest(), report.digest);
        assert_eq!(
            packed.manifest().gents_version,
            Some(crate::pack::core_packs::runtime_release().to_string()),
            "the build writes its own release into a manifest that declares none"
        );
        let staging_left: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".building-")
            })
            .collect();
        assert!(
            staging_left.is_empty(),
            "the staging file is renamed, not left"
        );
    }

    #[test]
    fn default_out_path_lands_beside_the_pack_directory() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("plain_pack");
        write_plain_pack(&root, "plain_pack");
        let (compiler, _) = RefusingCompiler::new();

        let report = build_pack(&root, &compiler, None).unwrap();
        assert_eq!(
            report.out,
            std::fs::canonicalize(dir.path())
                .unwrap()
                .join("gents.plain_pack-1.0.0.pack")
        );
        assert!(report.out.is_file());
    }

    #[test]
    fn a_plugin_with_no_source_and_a_missing_artifact_names_both() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("shipping_plugins");
        write_plugin_pack(
            &root,
            "shipping_plugins",
            json!({
                "name": "format_check",
                "description": "Checks formatting",
                "artifact": "plugins/format_check.afb",
                "language": "rust",
                "input_schema": {"type": "object", "properties": {}},
            }),
        );
        let (compiler, called) = RefusingCompiler::new();

        let error = build_pack(&root, &compiler, None).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("format_check"), "{message}");
        assert!(message.contains("plugins/format_check.afb"), "{message}");
        assert!(message.contains("missing"), "{message}");
        assert!(
            !called.load(std::sync::atomic::Ordering::SeqCst),
            "a missing artifact is refused before the compiler seam is asked"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_a_plugin_source_mirrors_its_file_and_a_link_out_of_the_pack_is_refused() {
        use std::os::unix::fs::symlink;
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        let fixtures = root.join("plugin_src/tests/fixtures");
        std::fs::create_dir_all(fixtures.join("data")).unwrap();
        std::fs::create_dir_all(fixtures.join("hostile")).unwrap();
        std::fs::write(fixtures.join("data/sales.csv"), b"month,total\n").unwrap();
        symlink("../data/sales.csv", fixtures.join("hostile/link.csv")).unwrap();
        std::fs::create_dir_all(root.join("shared")).unwrap();
        std::fs::write(root.join("shared/notes.txt"), b"shared").unwrap();
        symlink(
            "../../shared/notes.txt",
            root.join("plugin_src/tests/notes.txt"),
        )
        .unwrap();
        let held = RootDir::open(&root).unwrap();

        let staged = held.create_dir_all("target/plugins/linked").unwrap();
        mirror(&held, Path::new("plugin_src"), &staged).unwrap();
        assert_eq!(
            staged.read("tests/fixtures/hostile/link.csv").unwrap(),
            b"month,total\n"
        );
        assert_eq!(staged.read("tests/notes.txt").unwrap(), b"shared");

        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.txt"), b"secret").unwrap();
        symlink(
            outside.path().join("secret.txt"),
            root.join("plugin_src/tests/escape.txt"),
        )
        .unwrap();
        let staged = held.create_dir_all("target/plugins/escaping").unwrap();
        let error = mirror(&held, Path::new("plugin_src"), &staged).unwrap_err();
        assert!(
            format!("{error:#}").contains("outside the allowed tool root"),
            "{error:#}"
        );
        assert!(staged.read("tests/escape.txt").is_err());
    }

    #[test]
    fn a_plugin_source_that_is_a_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("shipping_plugins");
        write_plugin_pack(
            &root,
            "shipping_plugins",
            json!({
                "name": "format_check",
                "description": "Checks formatting",
                "artifact": "plugins/format_check.afb",
                "source": "plugin_src",
                "language": "rust",
                "input_schema": {"type": "object", "properties": {}},
            }),
        );
        std::fs::write(root.join("plugin_src"), b"not a directory").unwrap();
        let (compiler, called) = RefusingCompiler::new();

        let error = build_pack(&root, &compiler, None).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("format_check"), "{message}");
        assert!(message.contains("is not a directory"), "{message}");
        assert!(
            !called.load(std::sync::atomic::Ordering::SeqCst),
            "a malformed source is refused before the compiler seam is asked"
        );
    }

    #[test]
    fn a_stamp_recorded_by_this_builder_skips_the_seam_and_a_foreign_stamp_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("shipping_plugins");
        let (compiler, called) = RefusingCompiler::new();
        write_plugin_pack(
            &root,
            "shipping_plugins",
            json!({
                "name": "format_check",
                "description": "Checks formatting",
                "artifact": "plugins/format_check.afb",
                "source": "plugin_src",
                "language": "rust",
                "input_schema": {"type": "object", "properties": {}},
            }),
        );
        std::fs::create_dir_all(root.join("plugin_src/source")).unwrap();
        std::fs::write(
            root.join("plugin_src/Cargo.toml"),
            b"[workspace]\n\n[package]\nname = \"format_check\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[[bin]]\nname = \"format_check\"\npath = \"source/main.rs\"\n",
        )
        .unwrap();
        std::fs::write(root.join("plugin_src/source/main.rs"), b"fn main() {}\n").unwrap();
        std::fs::create_dir_all(root.join("plugins")).unwrap();
        std::fs::write(root.join("plugins/format_check.afb"), b"stub artifact").unwrap();

        let manifest: PackManifest =
            serde_json::from_slice(&std::fs::read(root.join("manifest.json")).unwrap()).unwrap();
        let staged = root.join("target/plugins/format_check");
        let held = RootDir::open(&root).unwrap();
        let staged_dir = held.create_dir_all("target/plugins/format_check").unwrap();
        mirror(&held, Path::new("plugin_src"), &staged_dir).unwrap();
        write_if_changed(
            &staged_dir,
            "afb.toml",
            format!(
                "[format]\nversion = \"1.0\"\n\n[package]\nname = {}\nnamespace = {}\nversion = {}\n\
                 language = {}\nentry = {}\n\n[runtime]\nmin = \"0.1.0\"\n",
                toml_string("format_check"),
                toml_string(&manifest.metadata.namespace),
                toml_string(&manifest.version),
                toml_string("rust"),
                toml_string("source/main.rs"),
            )
            .as_bytes(),
        )
        .unwrap();
        let plugin = &manifest.metadata.plugins[0];
        let manifold = plugin.manifold.clone().unwrap_or_else(|| {
            json!({"fs": "None", "net": "None", "env": "None", "crypto": false, "child_process": false})
        });
        write_if_changed(
            &staged_dir,
            "manifold.json",
            &serde_json::to_vec(&manifold).unwrap(),
        )
        .unwrap();
        let source_digest = format!("{BUILDER_ID} {}", tree_digest(&staged_dir).unwrap());
        let artifact = std::fs::read(root.join("plugins/format_check.afb")).unwrap();
        std::fs::create_dir_all(staged.join("target")).unwrap();
        std::fs::write(
            staged.join("target/gents-build.stamp"),
            format!(
                "{source_digest} {}",
                gents_protocol::digest::sha256_hex(&artifact)
            ),
        )
        .unwrap();

        build_pack(&root, &compiler, None).unwrap();
        assert!(
            !called.load(std::sync::atomic::Ordering::SeqCst),
            "unchanged source with this builder's stamp skips the compiler"
        );

        let recorded = std::fs::read_to_string(staged.join("target/gents-build.stamp")).unwrap();
        std::fs::write(
            staged.join("target/gents-build.stamp"),
            recorded.replacen(BUILDER_ID, "gents-cli/0.0.0-other", 1),
        )
        .unwrap();
        let error = build_pack(&root, &compiler, None).unwrap_err();
        assert!(
            format!("{error:#}").contains("no compiler in this test"),
            "{error:#}"
        );
        assert!(
            called.load(std::sync::atomic::Ordering::SeqCst),
            "a foreign stamp reaches the compiler seam"
        );
    }

    #[test]
    fn a_plugin_source_without_its_entry_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("shipping_plugins");
        write_plugin_pack(
            &root,
            "shipping_plugins",
            json!({
                "name": "format_check",
                "description": "Checks formatting",
                "artifact": "plugins/format_check.afb",
                "source": "plugin_src",
                "language": "rust",
                "input_schema": {"type": "object", "properties": {}},
            }),
        );
        std::fs::create_dir_all(root.join("plugin_src")).unwrap();
        std::fs::write(root.join("plugin_src/main.rs"), b"fn main() {}").unwrap();
        let (compiler, _) = RefusingCompiler::new();

        let error = build_pack(&root, &compiler, None).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("format_check"), "{message}");
        assert!(message.contains("has no source/main.rs"), "{message}");
    }

    #[test]
    fn a_plugin_with_an_unknown_language_is_refused_naming_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("shipping_plugins");
        write_plugin_pack(
            &root,
            "shipping_plugins",
            json!({
                "name": "format_check",
                "description": "Checks formatting",
                "artifact": "plugins/format_check.afb",
                "language": "haskell",
                "input_schema": {"type": "object", "properties": {}},
            }),
        );
        std::fs::create_dir_all(root.join("plugins")).unwrap();
        std::fs::write(root.join("plugins/format_check.afb"), b"stub").unwrap();
        let (compiler, _) = RefusingCompiler::new();

        let error = build_pack(&root, &compiler, None).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("format_check"), "{message}");
        assert!(message.contains("haskell"), "{message}");
    }

    #[test]
    fn missing_pack_dir_names_a_clear_error() {
        let (compiler, _) = RefusingCompiler::new();
        let error = build_pack(Path::new("/no/such/pack"), &compiler, None).unwrap_err();
        assert!(format!("{error:#}").contains("manifest"));
    }

    #[test]
    fn build_all_builds_every_pack_directory_under_root() {
        let dir = tempfile::tempdir().unwrap();
        write_plain_pack(&dir.path().join("alpha"), "alpha");
        write_plain_pack(&dir.path().join("beta"), "beta");
        std::fs::write(dir.path().join("catalog.json"), b"[]").unwrap();
        let (compiler, _) = RefusingCompiler::new();

        let reports = build_all(dir.path(), &compiler, |_| Ok(None)).unwrap();
        let mut names: Vec<_> = reports.iter().map(|report| report.pack.clone()).collect();
        names.sort();
        assert_eq!(names, vec!["alpha", "beta"]);
        for report in &reports {
            assert!(report.out.is_file());
        }
    }

    fn write_js_plugin_pack(root: &Path, artifact: &str) -> PackManifest {
        write_plugin_pack(
            root,
            "shipping_plugins",
            json!({
                "name": "format_check",
                "description": "Checks formatting",
                "artifact": artifact,
                "source": "plugin_src",
                "language": "js",
                "input_schema": {"type": "object", "properties": {}},
            }),
        );
        std::fs::create_dir_all(root.join("plugin_src/source")).unwrap();
        std::fs::write(
            root.join("plugin_src/source/main.js"),
            b"module.exports = (input) => input;\n",
        )
        .unwrap();
        serde_json::from_slice(&std::fs::read(root.join("manifest.json")).unwrap()).unwrap()
    }

    #[test]
    fn a_plugin_artifact_outside_the_pack_is_refused_before_anything_is_built() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("shipping_plugins");
        let absolute = folder.path().join("absolute.afb");
        for artifact in ["../escape.afb".to_owned(), absolute.display().to_string()] {
            let manifest = write_js_plugin_pack(&root, &artifact);
            let compiler = WritingCompiler::new(b"built artifact");

            let error = build_plugin(&root, &manifest, &manifest.metadata.plugins[0], &compiler)
                .unwrap_err();
            assert!(
                format!("{error:#}").contains("unsafe plugin artifact path"),
                "{artifact}: {error:#}"
            );
            assert!(
                compiler.outputs().is_empty(),
                "{artifact}: the declaration is refused before the compiler runs"
            );
            assert!(
                !root.join("target").exists(),
                "{artifact}: nothing is staged"
            );
            assert!(!folder.path().join("escape.afb").exists());
            assert!(!absolute.exists());
        }
    }

    #[test]
    fn a_built_artifact_is_written_in_the_staging_directory_and_published_into_the_pack() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("shipping_plugins");
        let manifest = write_js_plugin_pack(&root, "plugins/format_check.afb");
        let compiler = WritingCompiler::new(b"built artifact");

        build_plugin(&root, &manifest, &manifest.metadata.plugins[0], &compiler).unwrap();
        let staged = root
            .canonicalize()
            .unwrap()
            .join("target/plugins/format_check");
        assert_eq!(
            compiler.outputs(),
            vec![staged.join("target").join(STAGED_ARTIFACT)]
        );
        assert_eq!(
            std::fs::read(root.join("plugins/format_check.afb")).unwrap(),
            b"built artifact"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_at_the_artifact_name_is_refused_and_what_it_names_is_left_alone() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("shipping_plugins");
        let manifest = write_js_plugin_pack(&root, "plugins/format_check.afb");
        let outside = folder.path().join("outside.afb");
        std::fs::write(&outside, b"not the pack's").unwrap();
        std::fs::create_dir_all(root.join("plugins")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("plugins/format_check.afb")).unwrap();
        let compiler = WritingCompiler::new(b"built artifact");

        build_plugin(&root, &manifest, &manifest.metadata.plugins[0], &compiler).unwrap_err();
        assert_eq!(std::fs::read(&outside).unwrap(), b"not the pack's");
    }

    #[test]
    fn every_supported_language_names_an_entry() {
        for language in crate::pack::SUPPORTED_PLUGIN_LANGUAGES {
            assert!(plugin_entry(language).is_some(), "{language} has no entry");
        }
        assert_eq!(plugin_entry("rust"), Some("source/main.rs"));
        assert_eq!(plugin_entry("Rust "), Some("source/main.rs"));
        assert_eq!(plugin_entry("haskell"), None);
    }
}
