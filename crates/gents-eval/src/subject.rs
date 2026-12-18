//! Pure Engineer subject builder shared by `gents-cli` and `gents-host`.
//! The subject is built from the same `default_engineer_documents` owner that
//! `gents init --engineer` uses, never from a hand-maintained copy.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::runner::divergence::Divergence;
use crate::verify_suites::suite_file::{
    SubjectFixture, SuiteFile, ENGINEER_CONTEXT_ID as CONTEXT_ID, ENGINEER_SLOT as SLOT,
    ENGINEER_TOOLS_ID as TOOLS_ID, SUITE_FILE,
};
use gents_documents::EvalDefinition;
use gents_tools::builtin::self_config::engineer_defaults::{
    default_engineer_documents, wide_open_tools_document, DefaultEngineerDocuments,
};

const PROMPT_PATH: &str = "agents/engineer/system_prompt.md";
const NODE_DID: &str = "${GENTS_PACK_NODE_DID}";
pub const CONFIG: &str = "pack_config.json";
pub const MANIFEST: &str = "manifest.json";
const README: &str = "README.md";
pub const PROVENANCE: &str = "eval_subject.json";

const DOCUMENT_IDS: [(&str, &str); 6] = [
    ("agents", "agent_slot"),
    ("contexts", "context_id"),
    ("tools", "tools_id"),
    ("skills", "skill_id"),
    ("datastore_tool_surfaces", "surface_id"),
    ("agent_targets", "target_id"),
];

/// A suite's `vectors/` hold the expected answers and `.git/` its history,
/// so no subject, which a trial reads, carries a file of either.
const WITHHELD: [&str; 2] = ["vectors", ".git"];

pub type SubjectFiles = BTreeMap<String, Vec<u8>>;
pub type AssetReader<'a> = &'a dyn Fn(&str) -> Result<Vec<(String, Vec<u8>)>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubjectCommandExecution {
    Off,
    Unrestricted,
}

/// What a subject pack was built from, so a run can derive it again and say
/// how it differs from the Engineer init makes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubjectProvenance {
    pub from: Option<String>,
    pub command_execution: SubjectCommandExecution,
    pub fixtures: Vec<SubjectFixture>,
}

/// Command execution `off` changes only the Engineer's host bash mode.
pub fn engineer_subject(command_execution: SubjectCommandExecution) -> Result<SubjectFiles> {
    let agent_did = gents_pack::pack::agent_slot_reference(SLOT);
    let DefaultEngineerDocuments {
        tools,
        context,
        display_name,
        description,
        tags,
        surface,
        own_target,
    } = default_engineer_documents(NODE_DID, &agent_did, TOOLS_ID, CONTEXT_ID);
    let prompt = context
        .system_prompt
        .clone()
        .context("the Engineer's Context has no system prompt")?;
    let mut context = document(&context)?;
    context["system_prompt"] = json!(format!("./{PROMPT_PATH}"));
    let config = json!({
        "agents": [{
            "agent_slot": SLOT,
            "display_name": display_name,
            "description": description,
            "context_id": CONTEXT_ID,
            "inference_profile_id": gents_pack::pack::inference_slot_reference(SLOT),
            "enabled": true,
            "tags": tags,
        }],
        "contexts": [context],
        "tools": [document(&tools)?, document(&wide_open_tools_document(NODE_DID))?],
        "datastore_tool_surfaces": [document(&surface)?],
        "agent_targets": [document(&own_target)?],
    });
    let manifest = json!({
        "manifest_version": 1,
        "name": "engineer",
        "version": "0.1.0",
        "description": "The default Engineer configuration created by `gents init --engineer`.",
        "authors": ["gents-ai contributors"],
        "tags": ["engineer"],
        "assets": [README, PROMPT_PATH, CONFIG],
        "config": CONFIG,
        "inference_slots": [{
            "name": SLOT,
            "description": "Runs the Engineer and every agent its core packs ship.",
            "agents": [SLOT],
        }],
    });
    let mut files = SubjectFiles::from([
        (MANIFEST.to_owned(), pretty(&manifest)?),
        (
            README.to_owned(),
            b"# engineer\n\nThe Engineer `gents init --engineer` makes, written by `gents utils eval subject`.\n"
                .to_vec(),
        ),
        (CONFIG.to_owned(), pretty(&config)?),
        (PROMPT_PATH.to_owned(), prompt.into_bytes()),
    ]);
    if command_execution == SubjectCommandExecution::Off {
        turn_off_commands(&mut files)?;
    }
    Ok(files)
}

/// Builds a self-contained Engineer subject pack for `definition`, applying
/// any inline `definition.subject.subject_fixtures`.
pub fn build_subject_for_definition(
    definition: &EvalDefinition,
    command_execution: SubjectCommandExecution,
) -> Result<SubjectFiles> {
    let base = engineer_subject(SubjectCommandExecution::Unrestricted)?;
    let provenance = SubjectProvenance {
        from: None,
        command_execution,
        fixtures: definition.subject.subject_fixtures.clone(),
    };
    layered(base, &provenance, &|asset| {
        anyhow::bail!(
            "inline subject fixture references external asset {asset:?}, which is unavailable without a suite directory"
        )
    })
}

pub fn write_subject_files(dir: &Path, files: &SubjectFiles) -> Result<()> {
    for (path, bytes) in files {
        let destination = dir.join(path);
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        std::fs::write(&destination, bytes)
            .with_context(|| format!("writing {}", destination.display()))?;
    }
    Ok(())
}

pub fn layered(
    base: SubjectFiles,
    provenance: &SubjectProvenance,
    assets: AssetReader<'_>,
) -> Result<SubjectFiles> {
    let mut files = base;
    if provenance.command_execution == SubjectCommandExecution::Off {
        turn_off_commands(&mut files)?;
    }
    for fixture in &provenance.fixtures {
        apply_fixture(&mut files, fixture, assets)?;
    }
    let mut manifest = read_json(&files, MANIFEST)?;
    manifest["assets"]
        .as_array_mut()
        .context("the subject declares no assets")?
        .push(json!(PROVENANCE));
    files.insert(MANIFEST.to_owned(), pretty(&manifest)?);
    files.insert(
        PROVENANCE.to_owned(),
        pretty(&serde_json::to_value(provenance)?)?,
    );
    Ok(files)
}

/// How the subject pack in `dir` differs from the Engineer init makes.
pub fn pack_divergences(dir: &Path) -> Result<Vec<Divergence>> {
    Ok(subject_divergences(&read_pack_dir(dir)?))
}

/// The subject is checked by writing it again from its provenance with this
/// binary's init: any byte that differs is reported, never trusted.
pub fn subject_divergences(files: &SubjectFiles) -> Vec<Divergence> {
    let files = declared(files);
    let provenance = files
        .get(PROVENANCE)
        .and_then(|bytes| serde_json::from_slice::<SubjectProvenance>(bytes).ok());
    let Some(provenance) = provenance else {
        return vec![Divergence::narrows(
            "subject_unknown",
            "the subject was not written by `gents utils eval subject`, so nothing about it is checked against the Engineer `gents init --engineer` makes",
        )];
    };
    let mut found = Vec::new();
    match &provenance.from {
        Some(dir) => found.push(Divergence::narrows(
            "subject_override",
            format!("the subject starts from {dir}, not the Engineer `gents init --engineer` makes; what that changes is not checked"),
        )),
        None => {
            let from_pack = |asset: &str| -> Result<Vec<(String, Vec<u8>)>> {
                let prefix = format!("{asset}/");
                Ok(files
                    .iter()
                    .filter(|(path, _)| *path == asset || path.starts_with(&prefix))
                    .map(|(path, bytes)| (path.clone(), bytes.clone()))
                    .collect())
            };
            match engineer_subject(SubjectCommandExecution::Unrestricted)
                .and_then(|base| layered(base, &provenance, &from_pack))
            {
                Ok(expected) if expected == files => {}
                Ok(expected) => {
                    let paths: BTreeSet<&String> = expected.keys().chain(files.keys()).collect();
                    let differ: Vec<&str> = paths
                        .into_iter()
                        .filter(|path| expected.get(*path) != files.get(*path))
                        .map(String::as_str)
                        .collect();
                    found.push(Divergence::narrows(
                        "subject_differs",
                        format!(
                            "the subject is not what this gents writes from its provenance: {} differ",
                            differ.join(", ")
                        ),
                    ));
                }
                Err(error) => found.push(Divergence::narrows(
                    "subject_differs",
                    format!("this gents cannot write the subject again from its provenance: {error:#}"),
                )),
            }
        }
    }
    if provenance.command_execution == SubjectCommandExecution::Off {
        found.push(Divergence::narrows(
            "command_execution_off",
            "command execution is off: the Engineer has no bash and no background processes",
        ));
    }
    for fixture in &provenance.fixtures {
        found.push(Divergence::adds(
            "fixture",
            format!("{}: {}", fixture.name, fixture.why),
        ));
    }
    found
}

/// The files a pack declares, which are the ones a run freezes.
pub fn declared(files: &SubjectFiles) -> SubjectFiles {
    let assets: BTreeSet<String> = read_json(files, MANIFEST)
        .ok()
        .and_then(|manifest| {
            manifest["assets"].as_array().map(|assets| {
                assets
                    .iter()
                    .filter_map(|asset| asset.as_str().map(str::to_owned))
                    .collect()
            })
        })
        .unwrap_or_default();
    files
        .iter()
        .filter(|(path, _)| *path == MANIFEST || assets.contains(*path))
        .map(|(path, bytes)| (path.clone(), bytes.clone()))
        .collect()
}

pub fn suite_fixtures(dir: &Path) -> Result<Vec<SubjectFixture>> {
    let path = dir.join(SUITE_FILE);
    let suite: SuiteFile = serde_json::from_slice(
        &std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?,
    )
    .with_context(|| format!("parsing the subject fixtures of {}", path.display()))?;
    Ok(suite.subject_fixtures)
}

/// The files the subject makes of the suite declares, which a run freezes:
/// in either command execution mode it only adds to the Engineer init makes
/// and loads as a pack holding every file it declares.
pub fn layers_on_engineer(suite: &Path) -> Result<SubjectFiles> {
    let fixtures = suite_fixtures(suite)?;
    let mut subject = SubjectFiles::new();
    for command_execution in [
        SubjectCommandExecution::Off,
        SubjectCommandExecution::Unrestricted,
    ] {
        let provenance = SubjectProvenance {
            from: None,
            command_execution,
            fixtures: fixtures.clone(),
        };
        let files = layered(
            engineer_subject(SubjectCommandExecution::Unrestricted)?,
            &provenance,
            &|asset| asset_files(suite, asset),
        )?;
        let manifest: gents_pack::pack::PackManifest = serde_json::from_slice(&files[MANIFEST])
            .context("the layered subject's manifest is not a pack manifest")?;
        let authored = gents_pack::pack::load_pack_authoring_config(
            &manifest,
            &gents_pack::pack::PackInstallOptions {
                node_did: "did:key:subject-owner".into(),
            },
            &|path| files.get(path).cloned().context("missing asset"),
            &|_| None,
        )?;
        anyhow::ensure!(
            authored.agent(SLOT).is_some(),
            "the layered subject has no {SLOT} agent"
        );
        for asset in &manifest.metadata.assets {
            anyhow::ensure!(
                files.contains_key(asset),
                "the layered subject declares {asset} and does not hold it"
            );
        }
        subject = declared(&files);
    }
    Ok(subject)
}

/// A fixture only adds: one that would change or drop anything the subject
/// has is refused and leaves `files` as they were.
pub fn apply_fixture(
    files: &mut SubjectFiles,
    fixture: &SubjectFixture,
    assets: AssetReader<'_>,
) -> Result<()> {
    let name = &fixture.name;
    let mut layered = files.clone();
    let mut config = read_json(&layered, CONFIG)?;
    let mut manifest = read_json(&layered, MANIFEST)?;
    for (key, rows) in &fixture.documents {
        let id = DOCUMENT_IDS
            .iter()
            .find(|(document, _)| document == key)
            .map(|(_, id)| *id)
            .with_context(|| {
                format!(
                    "fixture {name}: {key} is not one of {:?}",
                    DOCUMENT_IDS.map(|(document, _)| document)
                )
            })?;
        let present = object(&mut config)?
            .entry(key.clone())
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .with_context(|| format!("the subject's {key} is not a list"))?;
        for row in rows {
            anyhow::ensure!(
                !present.iter().any(|existing| existing[id] == row[id]),
                "fixture {name}: the subject already has {key} {}; a fixture only adds",
                row[id]
            );
            present.push(row.clone());
        }
    }
    for (part, addition) in &fixture.engineer {
        anyhow::ensure!(
            matches!(part.as_str(), "context" | "tools"),
            "fixture {name}: the Engineer's {part} is not its context or tools"
        );
        add(
            engineer_document(&mut config, part)?,
            addition,
            &format!("fixture {name}: engineer {part}"),
        )?;
    }
    if !fixture.slot_agents.is_empty() {
        let mut slots: Vec<&mut Value> = manifest["inference_slots"]
            .as_array_mut()
            .context("the subject declares no inference slots")?
            .iter_mut()
            .filter(|slot| {
                slot["agents"]
                    .as_array()
                    .is_some_and(|agents| agents.contains(&json!(SLOT)))
            })
            .collect();
        anyhow::ensure!(
            slots.len() == 1,
            "fixture {name}: no one inference slot runs the {SLOT}"
        );
        let slot = slots.remove(0);
        add(
            slot,
            &json!({"agents": fixture.slot_agents}),
            &format!("fixture {name}: inference slot"),
        )?;
    }
    for asset in &fixture.assets {
        anyhow::ensure!(
            Path::new(asset)
                .components()
                .all(|component| matches!(component, Component::Normal(_))),
            "fixture {name}: asset {asset} is not a path inside its suite"
        );
        withheld(name, asset)?;
        let found = assets(asset)?;
        anyhow::ensure!(
            !found.is_empty(),
            "fixture {name}: asset {asset} names no file"
        );
        for (relative, bytes) in found {
            withheld(name, &relative)?;
            anyhow::ensure!(
                relative != PROVENANCE,
                "fixture {name}: {PROVENANCE} is the subject's own record of what it was written from; a fixture may not supply it"
            );
            let declared = manifest["assets"]
                .as_array_mut()
                .context("the subject declares no assets")?;
            anyhow::ensure!(
                !layered.contains_key(&relative) && !declared.contains(&json!(relative)),
                "fixture {name}: the subject already has {relative}; a fixture only adds"
            );
            declared.push(json!(relative));
            layered.insert(relative, bytes);
        }
    }
    layered.insert(CONFIG.to_owned(), pretty(&config)?);
    layered.insert(MANIFEST.to_owned(), pretty(&manifest)?);
    *files = layered;
    Ok(())
}

pub fn asset_files(suite: &Path, asset: &str) -> Result<Vec<(String, Vec<u8>)>> {
    let root = suite.join(asset);
    let held = suite
        .canonicalize()
        .with_context(|| format!("resolving {}", suite.display()))?;
    let resolved = root
        .canonicalize()
        .with_context(|| format!("reading fixture asset {}", root.display()))?;
    let within = resolved.strip_prefix(&held).ok().with_context(|| {
        format!(
            "fixture asset {} resolves outside its suite",
            root.display()
        )
    })?;
    anyhow::ensure!(
        !within
            .components()
            .next()
            .is_some_and(|top| WITHHELD.iter().any(|name| top.as_os_str() == *name)),
        "fixture asset {} resolves under the suite's {}, which no subject may carry",
        root.display(),
        within.display()
    );
    let mut pending = vec![root.clone()];
    let mut found = Vec::new();
    while let Some(path) = pending.pop() {
        let kind = std::fs::symlink_metadata(&path)
            .with_context(|| format!("reading fixture asset {}", path.display()))?
            .file_type();
        anyhow::ensure!(
            !kind.is_symlink(),
            "fixture asset {} is a symlink",
            path.display()
        );
        if kind.is_dir() {
            for entry in std::fs::read_dir(&path)? {
                pending.push(entry?.path());
            }
            continue;
        }
        let relative = path
            .strip_prefix(suite)?
            .to_str()
            .with_context(|| format!("{} is not UTF-8", path.display()))?
            .replace('\\', "/");
        found.push((relative, std::fs::read(&path)?));
    }
    found.sort();
    Ok(found)
}

pub fn read_pack_dir(dir: &Path) -> Result<SubjectFiles> {
    let mut files = SubjectFiles::new();
    for (relative, bytes) in asset_files(dir, ".")? {
        files.insert(relative.trim_start_matches("./").to_owned(), bytes);
    }
    anyhow::ensure!(
        files.contains_key(MANIFEST) && files.contains_key(CONFIG),
        "{} is not a subject pack: it needs {MANIFEST} and {CONFIG}",
        dir.display()
    );
    Ok(files)
}

fn turn_off_commands(files: &mut SubjectFiles) -> Result<()> {
    let mut config = read_json(files, CONFIG)?;
    let tools = engineer_document(&mut config, "tools")?;
    let host = object(tools)?.entry("host").or_insert_with(|| json!({}));
    let bash = object(host)?.entry("bash").or_insert_with(|| json!({}));
    object(bash)?.insert("mode".to_owned(), json!("Off"));
    files.insert(CONFIG.to_owned(), pretty(&config)?);
    Ok(())
}

fn withheld(fixture: &str, path: &str) -> Result<()> {
    let top = path.split('/').next().unwrap_or(path);
    anyhow::ensure!(
        !WITHHELD.contains(&top),
        "fixture {fixture}: asset {path} is under the suite's {top}/, which no subject may carry"
    );
    Ok(())
}

fn add(base: &mut Value, addition: &Value, at: &str) -> Result<()> {
    let (Some(base), Some(addition)) = (base.as_object_mut(), addition.as_object()) else {
        anyhow::bail!("{at}: a fixture adds fields to an object");
    };
    for (key, value) in addition {
        match base.get_mut(key) {
            None | Some(Value::Null) => {
                base.insert(key.clone(), value.clone());
            }
            Some(current @ Value::Object(_)) if value.is_object() => {
                add(current, value, &format!("{at}.{key}"))?;
            }
            Some(Value::Array(current)) if value.is_array() => {
                for item in value.as_array().into_iter().flatten() {
                    if !current.contains(item) {
                        current.push(item.clone());
                    }
                }
            }
            Some(current) => anyhow::ensure!(
                current == value,
                "{at}.{key}: a fixture may not change {current} to {value}; it only adds"
            ),
        }
    }
    Ok(())
}

fn engineer_document<'a>(config: &'a mut Value, part: &str) -> Result<&'a mut Value> {
    let context_id = config["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|agent| agent["agent_slot"] == SLOT)
        .and_then(|agent| agent["context_id"].as_str())
        .with_context(|| format!("the subject has no {SLOT} agent with a Context"))?
        .to_owned();
    let tools_id = config["contexts"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|context| context["context_id"] == context_id.as_str())
        .with_context(|| format!("the {SLOT}'s Context {context_id} is not in the subject"))?
        ["tools_id"]
        .as_str()
        .map(str::to_owned);
    let (key, field, id) = match part {
        "context" => ("contexts", "context_id", Some(context_id)),
        _ => ("tools", "tools_id", tools_id),
    };
    let id = id.with_context(|| format!("the {SLOT}'s Context selects no Tools"))?;
    config[key]
        .as_array_mut()
        .into_iter()
        .flatten()
        .find(|document| document[field] == id.as_str())
        .with_context(|| format!("the {SLOT}'s {part} {id} is not in the subject"))
}

fn read_json(files: &SubjectFiles, path: &str) -> Result<Value> {
    serde_json::from_slice(
        files
            .get(path)
            .with_context(|| format!("the subject has no {path}"))?,
    )
    .with_context(|| format!("parsing the subject's {path}"))
}

fn object(value: &mut Value) -> Result<&mut serde_json::Map<String, Value>> {
    value.as_object_mut().context("expected a JSON object")
}

fn document<T>(value: &T) -> Result<Value>
where
    T: Serialize,
{
    let mut value = serde_json::to_value(value)?;
    drop_nulls(&mut value);
    object(&mut value)?.remove("node_did");
    Ok(value)
}

fn drop_nulls(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.retain(|_, field| !field.is_null());
            fields.values_mut().for_each(drop_nulls);
        }
        Value::Array(items) => items.iter_mut().for_each(drop_nulls),
        _ => {}
    }
}

fn pretty(value: &Value) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    Ok(bytes)
}
