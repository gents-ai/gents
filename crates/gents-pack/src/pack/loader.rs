use anyhow::{Context, Result};
use serde_json::Value;

use super::{asset_path, interpolate, validate_pack_manifest, PackInstallOptions, PackManifest};
use gents_documents::{EvalCase, PackConfig};

/// Resolves a dependency's install variables (Lean
/// `Configuration.resolvePackInstallVariable`) and records each referenced value
/// once. Without overrides the ambient environment applies; with overrides an
/// installed dependency keeps its recorded values and never reads ambient ones.
pub struct DependencyVariableResolver<'a> {
    installed: bool,
    previous: &'a std::collections::BTreeMap<String, Option<String>>,
    overrides: Option<&'a std::collections::BTreeMap<String, Option<String>>>,
    environment: &'a (dyn Fn(&str) -> Option<String> + Sync),
    captured: std::sync::Mutex<std::collections::BTreeMap<String, Option<String>>>,
    unknown: std::sync::Mutex<std::collections::BTreeSet<String>>,
}

impl<'a> DependencyVariableResolver<'a> {
    pub fn new(
        installed: bool,
        previous: &'a std::collections::BTreeMap<String, Option<String>>,
        overrides: Option<&'a std::collections::BTreeMap<String, Option<String>>>,
        environment: &'a (dyn Fn(&str) -> Option<String> + Sync),
    ) -> Self {
        Self {
            installed,
            previous,
            overrides,
            environment,
            captured: Default::default(),
            unknown: Default::default(),
        }
    }

    pub fn resolve(&self, name: &str) -> Option<String> {
        let mut captured = self.captured.lock().unwrap_or_else(|e| e.into_inner());
        captured
            .entry(name.to_owned())
            .or_insert_with(|| {
                let Some(overrides) = self.overrides else {
                    return (self.environment)(name);
                };
                let explicit = overrides.get(name).cloned();
                let ambient = if !self.installed && explicit.is_none() {
                    (self.environment)(name)
                } else {
                    None
                };
                interpolate::resolve_install_variable(
                    true,
                    self.installed,
                    self.previous.get(name).cloned(),
                    explicit,
                    ambient,
                )
                .unwrap_or_else(|| {
                    self.unknown
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(name.to_owned());
                    None
                })
            })
            .clone()
    }

    /// The captured values, refusing unknown recorded bindings and overrides
    /// the configuration never references.
    pub fn finish(self) -> Result<std::collections::BTreeMap<String, Option<String>>> {
        let unknown = self.unknown.into_inner().unwrap_or_else(|e| e.into_inner());
        anyhow::ensure!(unknown.is_empty(),
            "installed dependency has unknown variable bindings: {}; explicitly configure them before reinstalling",
            unknown.into_iter().collect::<Vec<_>>().join(", "));
        let captured = self
            .captured
            .into_inner()
            .unwrap_or_else(|e| e.into_inner());
        for name in self
            .overrides
            .into_iter()
            .flat_map(|overrides| overrides.keys())
        {
            anyhow::ensure!(
                captured.contains_key(name),
                "dependency does not use variable {name:?}"
            );
        }
        Ok(captured)
    }
}

pub fn load_pack_config(
    manifest: &PackManifest,
    options: &PackInstallOptions,
    read_asset: &dyn Fn(&str) -> Result<Vec<u8>>,
    environment: &dyn Fn(&str) -> Option<String>,
) -> Result<PackConfig> {
    validate_pack_manifest(manifest)?;
    let path = manifest
        .config
        .as_deref()
        .context("pack has no configuration")?;
    let bytes = read_asset(path).with_context(|| format!("reading pack config {path}"))?;
    let value: Value = serde_json::from_slice(&bytes).context("parsing pack config JSON")?;
    load_pack_config_value(manifest, options, value, read_asset, environment)
}

pub(super) fn load_pack_config_value(
    manifest: &PackManifest,
    options: &PackInstallOptions,
    value: Value,
    read_asset: &dyn Fn(&str) -> Result<Vec<u8>>,
    environment: &dyn Fn(&str) -> Option<String>,
) -> Result<PackConfig> {
    let path = manifest.config.as_deref().unwrap_or("");
    let mut config = decode_pack_config(value, Some(options), environment, &|_, _, reference| {
        let mut prompt = reference.to_owned();
        hydrate_sidecar(&mut prompt, path, manifest, read_asset)?;
        Ok(prompt)
    })?;
    pin_pack_plugins(manifest, read_asset, &mut config)?;
    super::inference::validate_pack_inference_authoring(manifest, &config)?;
    Ok(config)
}

pub fn pin_pack_plugins(
    manifest: &PackManifest,
    read_asset: &dyn Fn(&str) -> Result<Vec<u8>>,
    config: &mut PackConfig,
) -> Result<()> {
    pin_callback_plugins(manifest, read_asset, &mut config.callbacks)
}

pub fn pin_callback_plugins(
    manifest: &PackManifest,
    read_asset: &dyn Fn(&str) -> Result<Vec<u8>>,
    callbacks: &mut [gents_documents::Callback],
) -> Result<()> {
    for callback in callbacks {
        pin_callback_plugin(manifest, read_asset, callback)?;
    }
    Ok(())
}

fn prepare_config_value(
    mut value: Value,
    options: Option<&PackInstallOptions>,
    require_node: bool,
    environment: &dyn Fn(&str) -> Option<String>,
    read_sidecar: &dyn Fn(gents_store::collection::Collection, &str, &str) -> Result<String>,
) -> Result<Value> {
    let authored_owner = if require_node && options.is_none() {
        value
            .pointer("/node/node_did")
            .and_then(Value::as_str)
            .map(|owner| {
                interpolate::interpolate_with(owner, environment)
                    .map_err(|names| interpolate::UnsetVariables { names })
            })
            .transpose()?
    } else {
        None
    };
    let owner = options
        .map(|options| options.node_did.as_str())
        .or(authored_owner.as_deref())
        .context("configuration requires an explicit node owner")?;
    anyhow::ensure!(
        !owner.trim().is_empty(),
        "configuration owner DID must not be blank"
    );
    let resolve_env = |name: &str| {
        if name == "GENTS_PACK_NODE_DID" {
            Some(owner.to_owned())
        } else {
            environment(name)
        }
    };
    if require_node {
        substitute::interpolate_node_export_values(&mut value, &resolve_env)?;
    } else {
        interpolate_values(&mut value, &resolve_env)?;
    }
    let root = value
        .as_object_mut()
        .context("pack config must be an object")?;
    if require_node {
        bind_owner(
            root.get_mut("node").context("node export requires node")?,
            owner,
            "node",
        )?;
        if let Some(selection) = root
            .get_mut("default_agent_selection")
            .filter(|value| !value.is_null())
        {
            bind_owner(selection, owner, "default_agent_selection")?;
        }
    }
    for collection in gents_store::collection::Collection::ALL
        .into_iter()
        .filter_map(|collection| collection.dir_name())
    {
        if let Some(values) = root.get_mut(collection) {
            if values.is_null() {
                continue;
            }
            let rows = values
                .as_array_mut()
                .with_context(|| format!("{collection} must be an array or null"))?;
            for (index, row) in rows.iter_mut().enumerate() {
                bind_owner(row, owner, &format!("{collection}[{index}]"))?;
            }
        }
    }
    hydrate_eval_cases(root, read_sidecar)?;
    Ok(value)
}

fn hydrate_sidecar_fields(
    contexts: &mut [gents_documents::AgentContext],
    skills: &mut [gents_documents::SkillDocument],
    tasks: &mut [gents_documents::Task],
    pages: &mut [gents_documents::PageDocument],
    read_sidecar: &dyn Fn(gents_store::collection::Collection, &str, &str) -> Result<String>,
) -> Result<()> {
    for context in contexts {
        if let Some(prompt) = &mut context.system_prompt {
            if prompt.starts_with("./") {
                *prompt = read_sidecar(
                    gents_store::collection::Collection::AgentContext,
                    &context.context_id,
                    prompt,
                )?;
            }
        }
    }
    for skill in skills {
        if let Some(instructions) = &mut skill.instructions {
            if instructions.starts_with("./") {
                *instructions = read_sidecar(
                    gents_store::collection::Collection::Skill,
                    &skill.skill_id,
                    instructions,
                )?;
            }
        }
    }
    for task in tasks {
        if task.prompt_template.starts_with("./") {
            task.prompt_template = read_sidecar(
                gents_store::collection::Collection::Task,
                &task.task_id,
                &task.prompt_template,
            )?;
        }
    }
    for page in pages {
        if page.module.starts_with("./") {
            page.module = read_sidecar(
                gents_store::collection::Collection::Page,
                &page.page_id,
                &page.module,
            )?;
        }
        if let Some(css) = &mut page.css {
            if css.starts_with("./") {
                *css = read_sidecar(
                    gents_store::collection::Collection::Page,
                    &page.page_id,
                    css,
                )?;
            }
        }
    }
    Ok(())
}

pub fn decode_pack_config(
    value: Value,
    options: Option<&PackInstallOptions>,
    environment: &dyn Fn(&str) -> Option<String>,
    read_sidecar: &dyn Fn(gents_store::collection::Collection, &str, &str) -> Result<String>,
) -> Result<PackConfig> {
    let value = prepare_config_value(value, options, false, environment, read_sidecar)?;
    let mut config: PackConfig =
        serde_json::from_value(value).context("decoding canonical pack configuration")?;
    hydrate_sidecar_fields(
        &mut config.contexts,
        &mut config.skills,
        &mut config.tasks,
        &mut config.pages,
        read_sidecar,
    )?;
    Ok(config)
}

pub fn decode_node_export_config(
    value: Value,
    options: Option<&PackInstallOptions>,
    environment: &dyn Fn(&str) -> Option<String>,
    read_sidecar: &dyn Fn(gents_store::collection::Collection, &str, &str) -> Result<String>,
) -> Result<gents_documents::NodeExportConfig> {
    let value = prepare_config_value(value, options, true, environment, read_sidecar)?;
    let mut config: gents_documents::NodeExportConfig =
        serde_json::from_value(value).context("decoding canonical node configuration")?;
    hydrate_sidecar_fields(
        &mut config.contexts,
        &mut config.skills,
        &mut config.tasks,
        &mut config.pages,
        read_sidecar,
    )?;
    Ok(config)
}

fn pin_callback_plugin(
    manifest: &PackManifest,
    read_asset: &dyn Fn(&str) -> Result<Vec<u8>>,
    callback: &mut gents_documents::Callback,
) -> Result<()> {
    let gents_documents::CallbackHandler::Plugin { plugin, digest, .. } = &mut callback.handler
    else {
        return Ok(());
    };
    let what = format!("callback {}", callback.callback_id);
    let authored = Some(digest.as_str()).filter(|digest| !digest.is_empty());
    if let Some((qualified, pinned)) = own_plugin(manifest, read_asset, plugin, authored, &what)? {
        *digest = pinned;
        *plugin = qualified;
    }
    Ok(())
}

fn own_plugin(
    manifest: &PackManifest,
    read_asset: &dyn Fn(&str) -> Result<Vec<u8>>,
    plugin: &str,
    authored: Option<&str>,
    what: &str,
) -> Result<Option<(String, String)>> {
    if plugin.contains('/') {
        return Ok(None);
    }
    let declared = manifest
        .metadata
        .plugins
        .iter()
        .find(|declared| declared.name == plugin)
        .with_context(|| {
            format!("{what} runs plugin {plugin:?}, which this pack does not declare")
        })?;
    let bytes = read_asset(&declared.artifact)
        .with_context(|| format!("reading plugin artifact {}", declared.artifact))?;
    let pinned = gents_protocol::digest::sha256_digest(&bytes);
    if let Some(authored) = authored {
        anyhow::ensure!(
            authored == pinned,
            "{what} pins plugin {plugin:?} to {authored}, but the pack ships {pinned}"
        );
    }
    Ok(Some((
        format!("{}/{}", manifest.metadata.namespace, plugin),
        pinned,
    )))
}

/// The field `bind_owner` fills on every document that omits it.
const OWNER_FIELD: &str = "node_did";
/// The eval definition field whose `./` entries `hydrate_eval_cases` reads.
const EVAL_CASES_FIELD: &str = "cases";

fn bind_owner(value: &mut Value, owner: &str, location: &str) -> Result<()> {
    let object = value
        .as_object_mut()
        .with_context(|| format!("{location} must be a document object"))?;
    match object.get(OWNER_FIELD) {
        None => {
            object.insert(OWNER_FIELD.into(), owner.into());
        }
        Some(value) => anyhow::ensure!(
            value.as_str() == Some(owner),
            "{location} owner does not match installation scope"
        ),
    }
    Ok(())
}

fn hydrate_eval_cases(
    root: &mut serde_json::Map<String, Value>,
    read_sidecar: &dyn Fn(gents_store::collection::Collection, &str, &str) -> Result<String>,
) -> Result<()> {
    let Some(definitions) = root
        .get_mut("eval_definitions")
        .and_then(Value::as_array_mut)
    else {
        return Ok(());
    };
    for definition in definitions {
        let definition_id = definition
            .get("definition_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let Some(cases) = definition
            .get_mut(EVAL_CASES_FIELD)
            .and_then(Value::as_array_mut)
        else {
            continue;
        };
        for case in cases {
            let Some(reference) = case.as_str().map(str::to_owned) else {
                continue;
            };
            anyhow::ensure!(
                reference.starts_with("./"),
                "eval definition {definition_id:?} case {reference:?} must be an inline case or a ./ sidecar path"
            );
            let text = read_sidecar(
                gents_store::collection::Collection::EvalDefinition,
                &definition_id,
                &reference,
            )?;
            let parsed: EvalCase = serde_json::from_str(&text).with_context(|| {
                format!("eval definition {definition_id:?} case sidecar {reference} is not one EvalCase")
            })?;
            *case = serde_json::to_value(parsed)?;
        }
    }
    Ok(())
}

pub(super) fn interpolate_values(
    value: &mut Value,
    environment: &dyn Fn(&str) -> Option<String>,
) -> Result<()> {
    substitute::interpolate_values(value, environment)
}

/// The declared asset a `./` sidecar `reference` in the configuration at
/// `config_path` names; `None` for a value that is not a sidecar reference.
pub(super) fn sidecar_path(
    reference: &str,
    config_path: &str,
    manifest: &PackManifest,
) -> Result<Option<String>> {
    let Some(relative) = reference.strip_prefix("./") else {
        return Ok(None);
    };
    anyhow::ensure!(
        asset_path::is_distributable_asset(relative)
            && asset_path::has_canonical_asset_spelling(relative),
        "unsafe/non-canonical pack sidecar path: {relative}; {}",
        asset_path::canonical_asset_spelling_rule()
    );
    let path = match config_path.rsplit_once('/') {
        Some((parent, _)) => format!("{parent}/{relative}"),
        None => relative.to_owned(),
    };
    anyhow::ensure!(
        manifest.metadata.assets.contains(&path),
        "undeclared pack sidecar: {path}"
    );
    Ok(Some(path))
}

pub(super) fn hydrate_sidecar(
    prompt: &mut String,
    config_path: &str,
    manifest: &PackManifest,
    read_asset: &dyn Fn(&str) -> Result<Vec<u8>>,
) -> Result<()> {
    let Some(path) = sidecar_path(prompt, config_path, manifest)? else {
        return Ok(());
    };
    let bytes = read_asset(&path).with_context(|| format!("reading pack sidecar {path}"))?;
    *prompt =
        String::from_utf8(bytes).with_context(|| format!("pack sidecar {path} is not UTF-8"))?;
    Ok(())
}

mod authored_schema;
#[cfg(feature = "schema-gen")]
pub use authored_schema::live_prebaked_schemas;
pub use authored_schema::{
    authored_document_schema, authored_node_export_config_schema, authored_pack_config_schema,
    document_id, pack_manifest_schema,
};
mod substitute;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod pushdown_tests;
