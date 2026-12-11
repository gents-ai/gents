//! A plugin's source held on the node, turned into the pack directory the
//! build owner compiles. A `PluginSource` document is one entry file plus its
//! cases; this writes them where `build_plugin` and `plugin::authoring_test::run_plugin_cases`
//! already look, through the scaffold owner, so a plugin built from a
//! document and one built from a directory share the compiler, the cases
//! runner and the manifest shape.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use gents_fs_runner::beneath::RootDir;
use serde_json::{json, Value};

use super::edit::{PackAddition, PackEdit};
use super::scaffold::{scaffold, ScaffoldInput};
use super::template::Template;
use crate::pack::resolve::{ResolvedFrom, ResolvedNamedPack};
use crate::pack::{PackPlugin, PLUGIN_ARTIFACT_PREFIX};
use gents_documents::{PluginSourceDocument, PLUGIN_SOURCE_NAMESPACE};

/// The build's sandbox root for the plugin `plugin_id` under `home`; the pack
/// directory is `<root>/<plugin_id>`.
pub fn plugin_source_build_root(home: &Path, plugin_id: &str) -> PathBuf {
    home.join(gents_store::local::home::PLUGIN_BUILDS_DIR_NAME)
        .join(plugin_id)
}

/// Removes `<home>/plugin-builds/<plugin_id>` when a `PluginSource` document
/// is deleted. Returns `true` if a build directory existed and was removed.
pub fn remove_plugin_source_build_root(home: &Path, plugin_id: &str) -> Result<bool> {
    anyhow::ensure!(
        gents_documents::pack_spec::is_valid_pack_name(plugin_id),
        "invalid plugin source id {plugin_id:?}"
    );
    let builds_dir = home.join(gents_store::local::home::PLUGIN_BUILDS_DIR_NAME);
    let builds = match RootDir::open(&builds_dir) {
        Ok(root) => root,
        Err(error) if error.is_not_found() => return Ok(false),
        Err(error) => {
            return Err(error).with_context(|| format!("opening {}", builds_dir.display()));
        }
    };
    match builds.remove(plugin_id) {
        Ok(()) => Ok(true),
        Err(error) if error.is_not_found() => Ok(false),
        Err(error) => Err(error).with_context(|| {
            format!(
                "removing {}",
                plugin_source_build_root(home, plugin_id).display()
            )
        }),
    }
}

/// Warns when `document.data` is unset while any test expectation includes
/// top-level `"writes"` (array of write objects) or `"data_calls"`: without
/// `PluginSource.data`, the host ignores `"writes"` and refuses `"data_calls"`
/// at runtime.
pub fn missing_data_grant_warning(document: &PluginSourceDocument) -> Option<String> {
    if document.data.is_some() {
        return None;
    }
    let mut expects_writes = false;
    let mut expects_data_calls = false;
    for case in document.cases() {
        let Some(expect) = case.expect.as_ref().and_then(Value::as_object) else {
            continue;
        };
        if expect
            .get("writes")
            .and_then(Value::as_array)
            .is_some_and(|writes| !writes.is_empty() && writes.iter().all(Value::is_object))
        {
            expects_writes = true;
        }
        if expect.contains_key("data_calls") {
            expects_data_calls = true;
        }
    }
    if !expects_writes && !expects_data_calls {
        return None;
    }
    let fields = match (expects_writes, expects_data_calls) {
        (true, true) => "\"writes\" and \"data_calls\"",
        (true, false) => "\"writes\"",
        (false, true) => "\"data_calls\"",
        (false, false) => unreachable!(),
    };
    Some(format!(
        "PluginSource.data is not set, but test expectations include {fields}: without set.data ({{collections, ops: [query|insert|update|delete]}}), the host ignores writes and refuses data_calls at runtime. Set data and rebuild with [\"plugin\",\"build\",{:?}].",
        document.plugin_id
    ))
}

/// The manifest entry the build owner compiles for `document`: sealed (no
/// manifold), with the document's schema and data declaration.
pub fn manifest_entry(document: &PluginSourceDocument) -> PackPlugin {
    let name = &document.plugin_id;
    PackPlugin {
        name: name.clone(),
        description: document
            .description
            .clone()
            .filter(|text| !text.trim().is_empty())
            .unwrap_or_else(|| format!("{name} tool.")),
        artifact: format!("{PLUGIN_ARTIFACT_PREFIX}{name}.afb"),
        source: Some(format!("{PLUGIN_ARTIFACT_PREFIX}{name}")),
        language: document.language.trim().to_ascii_lowercase(),
        input_schema: document
            .input_schema
            .clone()
            .unwrap_or_else(|| json!({"type": "object"})),
        data: document.data.clone(),
        ..PackPlugin::default()
    }
}

/// One source document laid out for a build.
#[derive(Clone, Debug)]
pub struct PreparedPluginSource {
    /// The build's sandbox root.
    pub root: PathBuf,
    /// The one-plugin pack directory inside it.
    pub dir: PathBuf,
    /// The pack's version: the installed build's patch number plus one.
    pub version: String,
    /// Whether an earlier build of this plugin is installed.
    pub installed: bool,
}

/// The version of the next build, so each install is a distinct, ordered
/// version of the one-plugin pack.
pub(crate) fn next_version(installed: Option<&str>) -> String {
    let patch = installed
        .and_then(|version| version.rsplit('.').next())
        .and_then(|patch| patch.parse::<u64>().ok())
        .map_or(0, |patch| patch + 1);
    format!("0.1.{patch}")
}

/// Lays `document` out under `home` for the build owner: refuses what the
/// manifest would, picks the next version and writes the pack directory.
/// `schemas` is the SDL of each collection `document.data` names, read from
/// the node the plugin is built on; the pack carries it as the declaration
/// the install's data check reads.
pub fn prepare_plugin_source(
    home: &Path,
    document: &PluginSourceDocument,
    schemas: &BTreeMap<String, String>,
) -> Result<PreparedPluginSource> {
    let installed = crate::pack::read_home_install(home, &document.coordinate())?;
    let version = next_version(installed.as_ref().map(|record| record.version.as_str()));
    let root = plugin_source_build_root(home, &document.plugin_id);
    let dir = root.join(&document.plugin_id);
    materialize_plugin_source(&dir, document, &version, schemas)?;
    Ok(PreparedPluginSource {
        root,
        dir,
        version,
        installed: installed.is_some(),
    })
}

/// The built pack directory, imported into the home's pack store and opened
/// for the plugins-pack installer.
pub fn open_built_plugin_source(
    home: &Path,
    prepared: &PreparedPluginSource,
) -> Result<ResolvedNamedPack> {
    let archive =
        crate::pack::local::open(&crate::pack::local::LocalName::Path(&prepared.dir), home)?;
    Ok(ResolvedNamedPack {
        archive,
        from: ResolvedFrom::Store,
    })
}

/// Replaces what the scaffold wrote for `plugin` in the pack at `dir` with
/// `document`'s entry file, cases and description.
fn write_scaffolded_plugin(
    dir: &RootDir,
    plugin: &PackPlugin,
    document: &PluginSourceDocument,
) -> Result<()> {
    let source_dir = Path::new(plugin.source.as_deref().context("plugin source path")?);
    let entry = super::build::plugin_entry(&plugin.language)
        .with_context(|| format!("gents cannot build {:?} plugins", plugin.language))?;
    dir.write(source_dir.join(entry), &document.source)
        .with_context(|| format!("writing {entry}"))?;
    let cases_dir = dir
        .create_dir_all(source_dir.join("tests"))
        .context("creating the cases directory")?;
    cases_dir.clear().context("clearing the scaffolded cases")?;
    for (index, case) in document.cases().iter().enumerate() {
        let label = case
            .name
            .as_deref()
            .map(super::names::to_snake_case)
            .filter(|label| !label.is_empty())
            .unwrap_or_else(|| "case".to_owned());
        let mut body = json!({ "input": case.input });
        if let Some(expect) = &case.expect {
            body["expect"] = expect.clone();
        }
        cases_dir
            .write(
                format!("{:02}_{label}.json", index + 1),
                serde_json::to_vec_pretty(&body)?,
            )
            .with_context(|| format!("writing case {}", index + 1))?;
    }
    let (instructions, _) = super::scaffold::tool_markdown(&plugin.name);
    dir.write(
        &instructions,
        format!("# {}\n\n{}\n", plugin.name, plugin.description),
    )
    .with_context(|| format!("writing {instructions}"))
}

/// Adds `document` to the pack being edited as a plugin the pack ships: the
/// same manifest entry, entry file and cases a live build of it compiles.
pub fn add_plugin_source(pack: &mut PackEdit, document: &PluginSourceDocument) -> Result<()> {
    document.validate()?;
    let plugin = manifest_entry(document);
    plugin.validate()?;
    pack.add(PackAddition::Plugin {
        name: plugin.name.clone(),
        language: Some(plugin.language.clone()),
        prebuilt: None,
    })?;
    let entries = pack.manifest_list("plugins")?;
    let scaffolded = entries.pop().context("the added plugin's manifest entry")?;
    let mut entry = serde_json::to_value(&plugin)?;
    entry["instructions"] = scaffolded["instructions"].clone();
    entries.push(entry);
    write_scaffolded_plugin(pack.root(), &plugin, document)
}

/// Writes `document` as a one-plugin pack at `dir`, replacing what an earlier
/// build left except the compiler's `target` cache. `version` is the pack's
/// version; the caller raises it per installed build.
pub fn materialize_plugin_source(
    dir: &Path,
    document: &PluginSourceDocument,
    version: &str,
    schemas: &BTreeMap<String, String>,
) -> Result<()> {
    document.validate()?;
    let plugin = manifest_entry(document);
    plugin.validate()?;
    let name = plugin.name.as_str();
    // The compiler is not reproducible, so the artifact stays with the
    // compiler cache: the build owner's stamp reuses it for an unchanged
    // source tree and replaces it for any other, and a source built twice is
    // one digest.
    let mut built = None;
    if dir.exists() {
        let earlier = RootDir::open(dir)?;
        built = earlier.read(&plugin.artifact).ok();
        for entry in earlier
            .entries()
            .with_context(|| format!("reading {}", dir.display()))?
        {
            if entry.name == "target" {
                continue;
            }
            earlier
                .remove(&entry.name)
                .with_context(|| format!("clearing {}", dir.join(&entry.name).display()))?;
        }
    }
    let scaffolded = scaffold(
        dir,
        name,
        &ScaffoldInput {
            namespace: PLUGIN_SOURCE_NAMESPACE.to_owned(),
            template: Some(Template::PluginTool),
            language: Some(plugin.language.clone()),
            ux: false,
        },
    )?;
    let dir = &scaffolded.root;
    if let Some(built) = built {
        dir.write(&plugin.artifact, built)
            .with_context(|| format!("keeping {}", plugin.artifact))?;
    }
    write_scaffolded_plugin(dir, &plugin, document)?;
    let mut manifest: Value = serde_json::from_slice(
        &dir.read("manifest.json")
            .context("reading the scaffolded manifest")?,
    )
    .context("parsing the scaffolded manifest")?;
    let scaffolded = manifest["plugins"][0].take();
    let mut entry = serde_json::to_value(&plugin)?;
    entry["instructions"] = scaffolded["instructions"].clone();
    manifest["plugins"] = json!([entry]);
    manifest["version"] = json!(version);
    manifest["description"] = json!(plugin.description);
    let mut assets = manifest["assets"]
        .as_array()
        .map(|assets| {
            assets
                .iter()
                .filter(|asset| {
                    asset
                        .as_str()
                        .is_some_and(|path| !path.ends_with("/tests/echo.json"))
                })
                .cloned()
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    for (index, (collection, sdl)) in schemas.iter().enumerate() {
        // Collection names differ by case only; the index keeps paths apart.
        let path = format!(
            "schemas/{:02}_{}.graphql",
            index + 1,
            super::names::to_snake_case(collection)
        );
        dir.write(&path, sdl)
            .with_context(|| format!("writing {path}"))?;
        assets.push(json!(path));
    }
    manifest["assets"] = json!(assets);
    dir.write(
        "manifest.json",
        serde_json::to_string_pretty(&manifest)? + "\n",
    )
    .context("writing manifest.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(value: Value) -> PluginSourceDocument {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn a_source_document_becomes_the_pack_the_build_owner_compiles() {
        let home = tempfile::tempdir().unwrap();
        let root = plugin_source_build_root(home.path(), "double");
        let dir = root.join("double");
        let source = document(json!({
            "plugin_id": "double", "node_did": "did:key:n", "language": "js",
            "description": "Doubles n.",
            "source": "module.exports = (input) => ({ n: input.n * 2 });",
            "input_schema": {"type": "object", "properties": {"n": {"type": "number"}}},
            "tests": [{"name": "Two", "input": {"n": 2}, "expect": {"n": 4}}, {"input": {"n": 0}}],
        }));
        std::fs::create_dir_all(dir.join("target/plugins")).unwrap();
        std::fs::write(dir.join("stale.txt"), "old").unwrap();
        materialize_plugin_source(&dir, &source, "0.1.3", &BTreeMap::new()).unwrap();

        assert!(!dir.join("stale.txt").exists());
        assert!(
            dir.join("target/plugins").is_dir(),
            "the compiler cache stays"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("plugins/double/source/main.js")).unwrap(),
            source.source
        );
        let cases: Vec<_> = std::fs::read_dir(dir.join("plugins/double/tests"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        assert_eq!(cases, ["01_two.json", "02_case.json"]);
        let manifest = crate::pack::authoring::read_manifest(&dir).unwrap();
        assert_eq!(manifest.metadata.namespace, "node");
        assert_eq!(manifest.version, "0.1.3");
        assert!(manifest.has_plugins());
        assert!(!manifest.has_documents());
        let plugin = &manifest.metadata.plugins[0];
        assert_eq!(plugin.source.as_deref(), Some("plugins/double"));
        assert_eq!(plugin.input_schema["properties"]["n"]["type"], "number");
        assert_eq!(plugin.description, "Doubles n.");
        assert_eq!(
            crate::pack::authoring::plugins_with_source(&manifest),
            ["double"]
        );

        std::fs::write(dir.join("plugins/double.afb"), b"built").unwrap();
        materialize_plugin_source(&dir, &source, "0.1.4", &BTreeMap::new()).unwrap();
        assert_eq!(
            std::fs::read(dir.join("plugins/double.afb")).unwrap(),
            b"built",
            "the build owner's stamp decides whether the artifact is reused"
        );
        assert_eq!(
            crate::pack::authoring::read_manifest(&dir).unwrap().version,
            "0.1.4"
        );

        let prepared = prepare_plugin_source(home.path(), &source, &BTreeMap::new()).unwrap();
        assert_eq!(prepared.dir, dir);
        assert_eq!(prepared.version, "0.1.0", "nothing is installed yet");
        assert!(!prepared.installed);
    }

    #[test]
    fn the_manifest_rules_refuse_a_source_before_anything_is_written() {
        let home = tempfile::tempdir().unwrap();
        let cobol = document(json!({
            "plugin_id": "ledger", "node_did": "did:key:n", "language": "cobol", "source": "x",
        }));
        let error = format!(
            "{:#}",
            prepare_plugin_source(home.path(), &cobol, &BTreeMap::new()).unwrap_err()
        );
        assert!(error.contains("supported languages"), "{error}");
        assert!(!plugin_source_build_root(home.path(), "ledger").exists());
    }

    #[test]
    fn each_installed_build_gets_the_next_patch_version() {
        assert_eq!(next_version(None), "0.1.0");
        assert_eq!(next_version(Some("0.1.0")), "0.1.1");
        assert_eq!(next_version(Some("0.1.41")), "0.1.42");
        assert_eq!(next_version(Some("weird")), "0.1.0");
    }

    #[test]
    fn remove_plugin_source_build_root_removes_only_valid_build_dirs() {
        let home = tempfile::tempdir().unwrap();
        let root = plugin_source_build_root(home.path(), "double");
        std::fs::create_dir_all(root.join("double/target")).unwrap();
        std::fs::write(root.join("double/target/stamp"), "cached").unwrap();

        assert!(remove_plugin_source_build_root(home.path(), "double").unwrap());
        assert!(!root.exists());
        assert!(!remove_plugin_source_build_root(home.path(), "double").unwrap());
        assert!(remove_plugin_source_build_root(home.path(), "../escape").is_err());
        assert!(remove_plugin_source_build_root(home.path(), "a/b").is_err());
    }

    #[test]
    fn missing_data_grant_warning_flags_writes_and_data_calls_without_data() {
        let writes_without_data = document(json!({
            "plugin_id": "writer",
            "node_did": "did:key:n",
            "language": "js",
            "source": "module.exports = () => ({ ok: true });",
            "tests": [{
                "name": "writes",
                "input": {},
                "expect": {
                    "ok": true,
                    "writes": [{"op": "insert", "collection": "Order", "fields": {"k": "1"}}]
                }
            }]
        }));
        let warning = missing_data_grant_warning(&writes_without_data).unwrap();
        assert!(
            warning.contains("\"writes\"") && warning.contains("PluginSource.data"),
            "{warning}"
        );

        let data_calls_without_data = document(json!({
            "plugin_id": "reader",
            "node_did": "did:key:n",
            "language": "js",
            "source": "module.exports = () => ({ ok: true });",
            "tests": [{
                "name": "reads",
                "input": {},
                "expect": {
                    "data_calls": {"requests": []}
                }
            }]
        }));
        let warning = missing_data_grant_warning(&data_calls_without_data).unwrap();
        assert!(warning.contains("\"data_calls\""), "{warning}");

        let with_data = document(json!({
            "plugin_id": "writer",
            "node_did": "did:key:n",
            "language": "js",
            "source": "module.exports = () => ({ ok: true });",
            "data": {"collections": ["Order"], "ops": ["insert"]},
            "tests": [{
                "name": "writes",
                "input": {},
                "expect": {
                    "ok": true,
                    "writes": [{"op": "insert", "collection": "Order", "fields": {"k": "1"}}]
                }
            }]
        }));
        assert_eq!(missing_data_grant_warning(&with_data), None);

        let plain = document(json!({
            "plugin_id": "double",
            "node_did": "did:key:n",
            "language": "js",
            "source": "module.exports = ({n}) => ({n: n * 2});",
            "tests": [{"name": "two", "input": {"n": 2}, "expect": {"n": 4}}]
        }));
        assert_eq!(missing_data_grant_warning(&plain), None);
    }
}
