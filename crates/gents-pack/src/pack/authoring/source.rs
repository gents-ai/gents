//! A plugin source workspace turned into the pack directory the build owner
//! compiles or `pack export` writes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use gents_documents::source_workspace::{
    role_of, PluginCase, PluginSpec, Role, SourceTree, PLUGIN_SOURCE_NAMESPACE,
};
use gents_fs_runner::beneath::RootDir;
use gents_protocol::job::PluginDataDeclaration;
use serde_json::{json, Value};

use super::edit::{PackAddition, PackEdit};
use super::scaffold::{scaffold, ScaffoldInput};
use super::template::Template;
use crate::pack::{PackPlugin, PLUGIN_ARTIFACT_PREFIX};

#[derive(Debug, thiserror::Error)]
pub enum PluginLayoutError {
    #[error("gents cannot build {language:?} plugins")]
    Language { language: String },
    #[error("the workspace has no entry file {path:?}")]
    EntryMissing { path: String },
    #[error("file {path:?} holds neither text nor a blob of bytes")]
    FileContent { path: String },
    #[error(
        "case file {path:?} must be directly under tests/ (nested test paths are not supported)"
    )]
    NestedCase { path: String },
    #[error("files {path:?} and {other:?} both map to {destination:?}")]
    Destination {
        path: String,
        other: String,
        destination: String,
    },
}

pub fn case_name(path: &str) -> String {
    let leaf = path.strip_prefix("tests/").unwrap_or(path);
    leaf.strip_suffix(".json").unwrap_or(leaf).to_owned()
}

/// One plugin workspace laid out for a build.
#[derive(Debug, Clone)]
pub struct PluginLayout {
    pub plugin_id: String,
    pub description: Option<String>,
    pub language: String,
    pub entry_source: String,
    pub input_schema: Option<Value>,
    pub data: Option<PluginDataDeclaration>,
    pub modules: Vec<(PathBuf, Vec<u8>)>,
    pub cases: Vec<(String, String)>,
}

impl PluginLayout {
    pub fn coordinate(&self) -> String {
        format!("{PLUGIN_SOURCE_NAMESPACE}/{}", self.plugin_id)
    }

    pub fn validate(&self) -> Result<()> {
        let id = &self.plugin_id;
        if !gents_documents::is_snake_case_name(id) {
            if let Some(suggested) = gents_documents::suggest_snake_case_name(id) {
                anyhow::bail!("plugin name must be snake_case: {id:?}; use {suggested:?}");
            }
            anyhow::bail!("plugin name must be snake_case: {id:?}");
        }
        anyhow::ensure!(
            !self.language.trim().is_empty(),
            "plugin {id:?} needs a language"
        );
        anyhow::ensure!(
            !self.entry_source.trim().is_empty(),
            "plugin {id:?} needs a non-empty entry source file"
        );
        anyhow::ensure!(
            self.input_schema.as_ref().is_none_or(Value::is_object),
            "plugin {id:?} needs an object input_schema"
        );
        Ok(())
    }
}

/// Warns when `data` is unset while any test expectation includes top-level
/// `"writes"` (array of write objects) or `"data_calls"`: without `spec.data`,
/// the host ignores `"writes"` and refuses `"data_calls"` at runtime.
pub fn missing_data_grant_warning(
    plugin_id: &str,
    data: Option<&PluginDataDeclaration>,
    cases: &[PluginCase],
) -> Option<String> {
    if data.is_some() {
        return None;
    }
    let mut expects_writes = false;
    let mut expects_data_calls = false;
    for case in cases {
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
        "spec.data is not set, but test expectations include {fields}: without spec.data ({{collections, ops: [query|insert|update|delete]}}), the host ignores writes and refuses data_calls at runtime. Set spec.data and rebuild with [\"source\",\"build\",{plugin_id:?}]."
    ))
}

/// The manifest entry for a laid-out plugin build.
pub fn manifest_entry(layout: &PluginLayout) -> PackPlugin {
    PackPlugin {
        name: layout.plugin_id.clone(),
        description: layout
            .description
            .clone()
            .filter(|text| !text.trim().is_empty())
            .unwrap_or_else(|| format!("{} tool.", layout.plugin_id)),
        artifact: format!("{PLUGIN_ARTIFACT_PREFIX}{}.afb", layout.plugin_id),
        source: Some(format!("{PLUGIN_ARTIFACT_PREFIX}{}", layout.plugin_id)),
        language: layout.language.trim().to_ascii_lowercase(),
        input_schema: layout
            .input_schema
            .clone()
            .unwrap_or_else(|| json!({"type": "object"})),
        data: layout.data.clone(),
        ..PackPlugin::default()
    }
}

/// The single owner for a plugin's generated `TOOL.md` / `README.md` body.
pub fn tool_markdown_body(plugin: &PackPlugin) -> String {
    format!("# {}\n\n{}\n", plugin.name, plugin.description)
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

/// Replaces what the scaffold wrote for `plugin` in the pack at `dir` with
/// `layout`'s entry file, extra source/asset modules, cases and description.
fn write_scaffolded_plugin(
    dir: &RootDir,
    plugin: &PackPlugin,
    layout: &PluginLayout,
) -> Result<()> {
    let source_dir = Path::new(plugin.source.as_deref().context("plugin source path")?);
    let entry = super::build::plugin_entry(&plugin.language)
        .with_context(|| format!("gents cannot build {:?} plugins", plugin.language))?;
    dir.write(source_dir.join(entry), &layout.entry_source)
        .with_context(|| format!("writing {entry}"))?;
    let source_files_dir = dir
        .create_dir_all(source_dir.join("source"))
        .context("creating the source directory")?;
    for (relative, bytes) in &layout.modules {
        source_files_dir
            .write(relative, bytes)
            .with_context(|| format!("writing source/{}", relative.display()))?;
    }
    let cases_dir = dir
        .create_dir_all(source_dir.join("tests"))
        .context("creating the cases directory")?;
    cases_dir.clear().context("clearing the scaffolded cases")?;
    for (name, text) in &layout.cases {
        cases_dir
            .write(format!("{name}.json"), text)
            .with_context(|| format!("writing case {name}"))?;
    }
    let (instructions, _) = super::scaffold::tool_markdown(&plugin.name);
    dir.write(&instructions, tool_markdown_body(plugin))
        .with_context(|| format!("writing {instructions}"))
}

impl PluginLayout {
    /// Extracts one plugin layout from a workspace tree and spec, rejecting
    /// colliding source paths (case-insensitively), nested test paths, and
    /// colliding case names (case-insensitively).
    pub fn from_tree_checked(
        tree: &SourceTree,
        spec: &PluginSpec,
    ) -> std::result::Result<Self, PluginLayoutError> {
        let id = &tree.header.workspace_id;
        let language = spec.language.trim_ascii().to_ascii_lowercase();
        let main = super::build::plugin_entry(&language)
            .and_then(|entry| entry.strip_prefix("source/"))
            .ok_or_else(|| PluginLayoutError::Language {
                language: spec.language.clone(),
            })?;
        let entry_path = spec.entry.clone().unwrap_or_else(|| format!("src/{main}"));
        let mut entry_source = None;
        let mut modules = Vec::new();
        let mut cases = Vec::new();
        let mut destinations: BTreeMap<String, &str> = BTreeMap::new();
        let mut case_destinations: BTreeMap<String, &str> = BTreeMap::new();
        for file in &tree.files {
            let path = file.document.path.as_str();
            let content = || PluginLayoutError::FileContent {
                path: path.to_owned(),
            };
            let destination = match role_of(path) {
                Role::Case => {
                    let leaf = path.strip_prefix("tests/").unwrap_or(path);
                    if leaf.contains('/') {
                        return Err(PluginLayoutError::NestedCase {
                            path: path.to_owned(),
                        });
                    }
                    let name = case_name(path);
                    if let Some(other) = case_destinations.insert(name.to_ascii_lowercase(), path) {
                        return Err(PluginLayoutError::Destination {
                            path: path.to_owned(),
                            other: other.to_owned(),
                            destination: format!("tests/{name}.json"),
                        });
                    }
                    let text = file.document.text.clone().ok_or_else(content)?;
                    cases.push((name, text));
                    continue;
                }
                Role::Source | Role::Asset if path == entry_path => {
                    entry_source = Some(file.document.text.clone().ok_or_else(content)?);
                    main
                }
                Role::Source | Role::Asset => {
                    let destination = path.strip_prefix("src/").unwrap_or(path);
                    let bytes = file.document.bytes().ok_or_else(content)?;
                    modules.push((PathBuf::from(destination), bytes));
                    destination
                }
            };
            if let Some(other) = destinations.insert(destination.to_ascii_lowercase(), path) {
                return Err(PluginLayoutError::Destination {
                    path: path.to_owned(),
                    other: other.to_owned(),
                    destination: format!("source/{destination}"),
                });
            }
        }
        cases.sort_by(|left, right| left.0.cmp(&right.0));
        Ok(Self {
            plugin_id: id.clone(),
            description: spec.description.clone(),
            language,
            entry_source: entry_source
                .ok_or(PluginLayoutError::EntryMissing { path: entry_path })?,
            input_schema: spec.input_schema.clone(),
            data: spec.data.clone(),
            modules,
            cases,
        })
    }

    /// Extracts and validates one plugin layout from a workspace tree and spec,
    /// rejecting colliding source paths, nested test paths, and colliding case names.
    pub fn from_tree(tree: &SourceTree, spec: &PluginSpec) -> Result<Self> {
        let layout = Self::from_tree_checked(tree, spec)?;
        layout.validate()?;
        Ok(layout)
    }
}

/// Adds a plugin `SourceWorkspace` tree to the pack being edited: copies all
/// `Role::Source` / `Role::Asset` files into `plugins/<name>/source/...` and
/// all `Role::Case` files into `plugins/<name>/tests/...`.
pub fn add_source_plugin(pack: &mut PackEdit, tree: &SourceTree, spec: &PluginSpec) -> Result<()> {
    let layout = PluginLayout::from_tree(tree, spec)?;
    let plugin = manifest_entry(&layout);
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
    write_scaffolded_plugin(pack.root(), &plugin, &layout)
}

/// Writes `layout` as a one-plugin pack at `dir` for a host compiler build,
/// replacing what an earlier build left except the compiler's `target` cache.
pub fn materialize_plugin_layout(
    dir: &Path,
    layout: &PluginLayout,
    version: &str,
    schemas: &BTreeMap<String, String>,
) -> Result<()> {
    layout.validate()?;
    let plugin = manifest_entry(layout);
    plugin.validate()?;
    let name = plugin.name.as_str();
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
    write_scaffolded_plugin(dir, &plugin, layout)?;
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

    #[test]
    fn each_installed_build_gets_the_next_patch_version() {
        assert_eq!(next_version(None), "0.1.0");
        assert_eq!(next_version(Some("0.1.0")), "0.1.1");
        assert_eq!(next_version(Some("0.1.41")), "0.1.42");
        assert_eq!(next_version(Some("weird")), "0.1.0");
    }

    #[test]
    fn missing_data_grant_warning_flags_writes_and_data_calls_without_data() {
        let writes_case: PluginCase = serde_json::from_value(json!({
            "name": "writes",
            "input": {},
            "expect": {
                "ok": true,
                "writes": [{"op": "insert", "collection": "Order", "fields": {"k": "1"}}]
            }
        }))
        .unwrap();
        let warning =
            missing_data_grant_warning("writer", None, std::slice::from_ref(&writes_case)).unwrap();
        assert!(
            warning.contains("\"writes\"") && warning.contains("spec.data"),
            "{warning}"
        );

        let data_calls_case: PluginCase = serde_json::from_value(json!({
            "name": "reads",
            "input": {},
            "expect": {
                "data_calls": {"requests": []}
            }
        }))
        .unwrap();
        let warning = missing_data_grant_warning("reader", None, &[data_calls_case]).unwrap();
        assert!(warning.contains("\"data_calls\""), "{warning}");

        let data: PluginDataDeclaration =
            serde_json::from_value(json!({"collections": ["Order"], "ops": ["insert"]})).unwrap();
        assert_eq!(
            missing_data_grant_warning("writer", Some(&data), &[writes_case]),
            None
        );

        let plain: PluginCase = serde_json::from_value(json!({
            "name": "two",
            "input": {"n": 2},
            "expect": {"n": 4}
        }))
        .unwrap();
        assert_eq!(missing_data_grant_warning("double", None, &[plain]), None);
    }

    #[test]
    fn plugin_layout_rejects_nested_and_colliding_test_cases() {
        use gents_documents::source_workspace::{
            SourceFileDocument, SourceKind, SourceWorkspaceDocument, StoredFile,
        };

        let make_tree = |paths: &[&str]| SourceTree {
            header: SourceWorkspaceDocument {
                workspace_id: "double".into(),
                node_did: "did:key:n".into(),
                kind: SourceKind::Plugin,
                display_name: None,
                description: None,
                spec: json!({"language": "js"}),
                tags: Vec::new(),
                membership_rev: 0,
                file_count: paths.len() as u64,
                created_at: "2026-01-01T00:00:00.000Z".into(),
                updated_at: "2026-01-01T00:00:00.000Z".into(),
            },
            files: paths
                .iter()
                .enumerate()
                .map(|(idx, path)| StoredFile {
                    doc_id: format!("f-{idx}"),
                    document: SourceFileDocument {
                        workspace_doc_id: "ws-1".into(),
                        path: (*path).to_owned(),
                        created_at: "2026-01-01T00:00:00.000Z".into(),
                        text: Some(if *path == "src/main.js" {
                            "module.exports = () => ({});".into()
                        } else {
                            "{}".into()
                        }),
                        blob: None,
                    },
                })
                .collect(),
        };
        let spec: PluginSpec = serde_json::from_value(json!({"language": "js"})).unwrap();

        let nested =
            PluginLayout::from_tree(&make_tree(&["src/main.js", "tests/sub/a.json"]), &spec)
                .unwrap_err();
        assert!(
            format!("{nested:#}").contains("nested test paths"),
            "{nested:#}"
        );

        let colliding = PluginLayout::from_tree(
            &make_tree(&["src/main.js", "tests/Foo", "tests/foo.json"]),
            &spec,
        )
        .unwrap_err();
        assert!(
            format!("{colliding:#}").contains("tests/foo.json"),
            "{colliding:#}"
        );

        let case_colliding_source = PluginLayout::from_tree(
            &make_tree(&["src/main.js", "src/Lib.js", "src/lib.js"]),
            &spec,
        )
        .unwrap_err();
        assert!(
            format!("{case_colliding_source:#}").contains("source/lib.js"),
            "{case_colliding_source:#}"
        );
    }
}
