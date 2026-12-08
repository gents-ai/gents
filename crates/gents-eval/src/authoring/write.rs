use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use gents::runtime::embedded::EmbeddedHome;
use gents_documents::apply_desired_state_plan;
use gents_documents::pack_spec::is_valid_pack_name;
use gents_documents::{read_desired_state_record_in_txn, DesiredStateApplyPlan};
use gents_documents::{EvalDefinition, EvalSplit};
use gents_pack::pack::{interpolate, load_pack_config, PackInstallOptions, PackManifest};
use gents_store::identity::NodeIdentity;
use gents_store::{collection::Collection, config_client::ConfigAccess};
use serde_json::json;
use tempfile::TempDir;

use super::dossier::{read_pack, Dossier};
use super::validate::Assembled;

mod recovery;
pub use recovery::recover_output;

/// What eval output writing needs from the process that hosts it: the
/// user-home path-safety check, whether a directory is a Gents home, and the
/// client identity that installs into the scratch home.
#[async_trait::async_trait]
pub trait WriteHost: Sync {
    /// `Ok(None)` when `home_dir` does not exist; otherwise its resolved path,
    /// refused when it is not safe to overwrite.
    fn overwritable_home(
        &self,
        home_dir: &Path,
        user_home: Option<&Path>,
    ) -> Result<Option<PathBuf>>;

    fn is_gents_home(&self, dir: &Path) -> Result<bool>;

    async fn caller_identity(&self) -> Result<std::sync::Arc<dyn NodeIdentity>>;
}

const CONFIG: &str = "pack_config.json";
const README: &str = "README.md";
const GENERATED_BY: &str = "gents utils eval init";

pub struct PilotNote {
    pub run_ids: Vec<String>,
    pub revised: bool,
}

#[derive(Debug)]
pub struct Written {
    pub out: PathBuf,
    pub pack_name: String,
}

pub struct Staged {
    dir: TempDir,
    pack_name: String,
}

/// Why a draft was not staged. A draft defect goes back to the author, who can
/// correct it; a host fault is not the author's to correct and ends the
/// attempt.
#[derive(Debug, thiserror::Error)]
pub enum StageError {
    #[error("{}", .0.join("\n"))]
    Draft(Vec<String>),
    #[error("staging the definition pack")]
    Host(#[source] anyhow::Error),
}

impl From<Vec<String>> for StageError {
    fn from(messages: Vec<String>) -> Self {
        Self::Draft(messages)
    }
}

pub async fn stage(
    assembled: &Assembled,
    interview_summary: &str,
    subject: &Dossier,
    pilot: Option<&PilotNote>,
    host: &dyn WriteHost,
) -> Result<Staged, StageError> {
    let definition = &assembled.definition;
    let pack_name = pack_name(&definition.definition_id).map_err(|message| vec![message])?;
    let dir = tempfile::Builder::new()
        .prefix("gents-eval-init-")
        .tempdir()
        .context("creating a temporary directory")
        .map_err(StageError::Host)?;
    write_files(
        dir.path(),
        &pack_name,
        assembled,
        interview_summary,
        subject,
        pilot,
    )
    .context("writing the definition pack")
    .map_err(StageError::Host)?;
    let mut home = EmbeddedHome::create_temp("eval-init-roundtrip")
        .await
        .context("creating a scratch home")
        .map_err(StageError::Host)?;
    let installed = round_trip(&mut home, dir.path(), definition, host).await;
    if let Err(error) = home.node.shutdown().await {
        tracing::warn!(error = %gents_protocol::error_chain::ErrorChain(&error), "failed to shut down trial node");
    }
    installed?;
    Ok(Staged { dir, pack_name })
}

pub fn commit(
    staged: Staged,
    out: &Path,
    force: bool,
    gents_home: &Path,
    host: &dyn WriteHost,
) -> Result<Written> {
    replaceable_destination(out, force, gents_home, host)?;
    let _output_lock = recovery::lock_output(out)?;
    recovery::recover_locked(out, gents_home, host)?;
    let replaced = replaceable_destination(out, force, gents_home, host)?;
    if let Some(parent) = out.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    // The new pack lands complete beside `out` first, inside a directory this
    // call creates exclusively (a copy when the staging directory is on
    // another filesystem), so publishing it is a rename on one filesystem and
    // never exposes a partial pack at `out`. Each step's directory is owned by
    // this call alone and removes itself, so no cleanup can reach a path
    // another process created.
    let landing = private_sibling(out, "new")?;
    let new_pack = landing.path().join("pack");
    if std::fs::rename(staged.dir.path(), &new_pack).is_err() {
        copy_tree(staged.dir.path(), &new_pack)
            .with_context(|| format!("copying the definition pack to {}", new_pack.display()))?;
    }
    // The old pack moves aside, is checked again where no other path names
    // it, and is removed only once the new one is in place; an error between
    // the renames restores it. Only a process killed between the two renames
    // leaves `out` absent; the next writer restores the validated old pack
    // under the same output lock before checking replacement eligibility.
    let aside = match &replaced {
        Some(existing) => {
            let holder = private_sibling(existing, "replaced")?;
            let old_pack = holder.path().join("pack");
            std::fs::rename(existing, &old_pack)
                .with_context(|| format!("moving {} aside", existing.display()))?;
            // Whatever is aside now is what would be deleted: it must still be
            // a pack gents utils eval init wrote, with nothing else in it.
            let changed = if !is_generated_eval_pack(&old_pack) {
                Some(anyhow::anyhow!(
                    "refusing to replace --out {}: it stopped being a definition pack gents utils eval init wrote while replacing it",
                    out.display()
                ))
            } else {
                match undeclared_entry(&old_pack) {
                    Ok(None) => None,
                    Ok(Some(extra)) => Some(anyhow::anyhow!(
                        "refusing to replace --out {}: {} appeared while replacing it",
                        out.display(),
                        extra
                            .strip_prefix(&old_pack)
                            .map(|relative| existing.join(relative))
                            .unwrap_or(extra)
                            .display()
                    )),
                    Err(error) => Some(error),
                }
            };
            if let Some(error) = changed {
                restore(
                    existing,
                    holder,
                    &old_pack,
                    "it changed while being replaced",
                )?;
                return Err(error);
            }
            Some((existing, holder, old_pack))
        }
        None => None,
    };
    if let Err(error) = std::fs::rename(&new_pack, out) {
        if let Some((existing, holder, old_pack)) = aside {
            restore(existing, holder, &old_pack, "the new pack failed to land")?;
        }
        return Err(error).with_context(|| {
            format!(
                "moving the definition pack from {} to {}",
                new_pack.display(),
                out.display()
            )
        });
    }
    if let Some((_, holder, _)) = aside {
        let path = holder.path().to_path_buf();
        holder
            .close()
            .with_context(|| format!("removing the replaced pack at {}", path.display()))?;
    }
    Ok(Written {
        out: out.to_path_buf(),
        pack_name: staged.pack_name,
    })
}

fn replaceable_destination(
    out: &Path,
    force: bool,
    gents_home: &Path,
    host: &dyn WriteHost,
) -> Result<Option<PathBuf>> {
    match out.symlink_metadata() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("inspecting eval output"),
        Ok(_) => {}
    }
    anyhow::ensure!(
        force,
        "{} already exists; pass --force to replace it",
        out.display()
    );
    let user_home = std::env::home_dir();
    let cwd = std::env::current_dir().context("resolving the working directory")?;
    replaceable_out(out, user_home.as_deref(), gents_home, &cwd, host).map(Some)
}

fn restore(existing: &Path, holder: TempDir, old_pack: &Path, why: &str) -> Result<()> {
    std::fs::rename(old_pack, existing).map_err(|error| {
        let kept = holder.keep();
        anyhow::Error::new(error).context(format!(
            "restoring {} after {why}; the old pack is kept at {}",
            existing.display(),
            kept.join("pack").display()
        ))
    })
}

fn private_sibling(path: &Path, step: &str) -> Result<TempDir> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let prefix = recovery::sibling_name(path, &format!(".{step}-"))?;
    tempfile::Builder::new()
        .prefix(&prefix)
        .tempdir_in(parent)
        .with_context(|| format!("creating a directory beside {}", path.display()))
}

fn replaceable_out(
    out: &Path,
    user_home: Option<&Path>,
    gents_home: &Path,
    cwd: &Path,
    host: &dyn WriteHost,
) -> Result<PathBuf> {
    anyhow::ensure!(
        !out.symlink_metadata()?.file_type().is_symlink(),
        "refusing to replace --out {}: it is a symbolic link",
        out.display()
    );
    let resolved = host
        .overwritable_home(out, user_home)
        .map_err(|error| anyhow::anyhow!("refusing to replace --out: {error:#}"))?
        .with_context(|| format!("{} does not exist", out.display()))?;
    let contains =
        |path: &Path| std::fs::canonicalize(path).is_ok_and(|path| path.starts_with(&resolved));
    anyhow::ensure!(
        !contains(gents_home) && !host.is_gents_home(&resolved)?,
        "refusing to replace --out {}: it is or contains a Gents home",
        out.display()
    );
    anyhow::ensure!(
        !contains(cwd),
        "refusing to replace --out {}: it is or contains the working directory",
        out.display()
    );
    anyhow::ensure!(
        is_generated_eval_pack(&resolved),
        "refusing to replace --out {}: it is not a definition pack gents utils eval init wrote; choose another --out or remove it yourself",
        out.display()
    );
    if let Some(extra) = undeclared_entry(&resolved)? {
        anyhow::bail!(
            "refusing to replace --out {}: {} is not part of the pack gents utils eval init wrote; move it out or remove --out yourself",
            out.display(),
            extra.display()
        );
    }
    Ok(resolved)
}

fn undeclared_entry(dir: &Path) -> Result<Option<PathBuf>> {
    let manifest: PackManifest = serde_json::from_slice(
        &std::fs::read(dir.join("manifest.json")).context("reading the pack manifest")?,
    )
    .context("parsing the pack manifest")?;
    let declared: std::collections::BTreeSet<PathBuf> = gents_pack::pack::declared_paths(&manifest)
        .into_iter()
        .map(PathBuf::from)
        .collect();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        let listed = dir.join(&relative);
        for entry in
            std::fs::read_dir(&listed).with_context(|| format!("listing {}", listed.display()))?
        {
            let entry = entry?;
            let path = relative.join(entry.file_name());
            let file_type = entry.file_type()?;
            if file_type.is_dir() && declared.iter().any(|asset| asset.starts_with(&path)) {
                pending.push(path);
            } else if !(file_type.is_file() && declared.contains(&path)) {
                return Ok(Some(dir.join(path)));
            }
        }
    }
    Ok(None)
}

fn is_generated_eval_pack(dir: &Path) -> bool {
    let Ok((manifest, assets)) = read_pack(dir) else {
        return false;
    };
    manifest
        .metadata
        .authors
        .iter()
        .any(|author| author == GENERATED_BY)
        && load_pack_config(
            &manifest,
            &PackInstallOptions {
                node_did: "did:key:eval-init-replace-check".to_owned(),
            },
            &|path| {
                assets
                    .get(path)
                    .cloned()
                    .with_context(|| format!("pack has no asset {path:?}"))
            },
            &|_| None,
        )
        .is_ok_and(|config| !config.eval_definitions.is_empty())
}

pub fn refuse_subject_overlap(out: &Path, subject_dir: &Path) -> Result<()> {
    let subject = subject_dir
        .canonicalize()
        .with_context(|| format!("resolving the subject directory {}", subject_dir.display()))?;
    let out_resolved = resolve_through_existing_ancestor(out)
        .with_context(|| format!("resolving --out {}", out.display()))?;
    anyhow::ensure!(
        !out_resolved.starts_with(&subject) && !subject.starts_with(&out_resolved),
        "--out {} overlaps the subject pack at {}; write the eval pack somewhere outside the subject",
        out.display(),
        subject.display()
    );
    Ok(())
}

fn resolve_through_existing_ancestor(path: &Path) -> std::io::Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut existing = absolute.as_path();
    let mut missing = Vec::new();
    loop {
        if existing.symlink_metadata().is_ok() {
            break;
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name.to_owned());
                existing = parent;
            }
            _ => break,
        }
    }
    let mut resolved = existing.canonicalize()?;
    for name in missing.into_iter().rev() {
        match name.to_str() {
            Some(".") => {}
            Some("..") => {
                resolved.pop();
            }
            _ => resolved.push(name),
        }
    }
    Ok(resolved)
}

pub fn readme(
    assembled: &Assembled,
    interview_summary: &str,
    subject: &Dossier,
    pilot: Option<&PilotNote>,
) -> String {
    let definition = &assembled.definition;
    let mut text = String::new();
    let _ = writeln!(
        text,
        "# {}\n",
        definition
            .title
            .as_deref()
            .unwrap_or(&definition.definition_id)
    );
    let _ = writeln!(
        text,
        "Eval definition `{}` (comparability version {}), drafted by `gents utils eval init` on {} for agent `{}` of pack `{}` ({}), bound to inference slot {}.\n",
        definition.definition_id,
        definition.comparability_version,
        chrono::Utc::now().format("%Y-%m-%d"),
        subject.agent_slot,
        subject.pack_name,
        subject.pack_digest,
        definition
            .subject
            .inference_slots
            .iter()
            .map(|slot| format!("`{slot}`"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    text.push_str("## What the author was told\n\n");
    text.push_str(interview_summary.trim_end());
    text.push_str("\n\n## Cases\n\n");
    text.push_str(&case_table(definition));
    if let Some(pilot) = pilot {
        text.push_str("\n## Pilot\n\n");
        let _ = writeln!(
            text,
            "Piloted once at one trial per case, one run per populated split: {}.",
            pilot
                .run_ids
                .iter()
                .map(|run_id| format!("`{run_id}`"))
                .collect::<Vec<_>>()
                .join(", ")
        );
        if pilot.revised {
            text.push_str(
                "\nThe draft was revised after the pilot; the revised cases were not piloted again.\n",
            );
        }
    }
    text
}

pub fn case_table(definition: &EvalDefinition) -> String {
    let mut text = String::from("| case | split | stages | checks |\n|---|---|---|---|\n");
    for case in &definition.cases {
        let mut checks: Vec<&str> = case
            .stages
            .iter()
            .flat_map(|stage| stage.checks.iter().map(|check| check.check.as_str()))
            .collect();
        checks.sort_unstable();
        checks.dedup();
        let _ = writeln!(
            text,
            "| {} | {} | {} | {} |",
            case.case_id,
            split_name(case.split),
            case.stages.len(),
            checks.join(", ")
        );
    }
    text
}

pub fn rewrite_readme(
    out: &Path,
    assembled: &Assembled,
    interview_summary: &str,
    subject: &Dossier,
    pilot: &PilotNote,
) -> Result<()> {
    let path = out.join(README);
    std::fs::write(
        &path,
        readme(assembled, interview_summary, subject, Some(pilot)),
    )
    .with_context(|| format!("writing {}", path.display()))
}

fn pack_name(definition_id: &str) -> Result<String, String> {
    let name = definition_id.replace('-', "_");
    if is_valid_pack_name(&name) {
        Ok(name)
    } else {
        Err(format!(
            "definition_id {definition_id:?} does not name a pack: with `-` read as `_`, it must be a lowercase letter followed by lowercase letters, digits and underscores"
        ))
    }
}

fn case_asset(case_id: &str) -> String {
    format!("cases/{}.json", case_id.replace('-', "_"))
}

pub fn split_name(split: EvalSplit) -> String {
    serde_json::to_value(split)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn write_files(
    dir: &Path,
    pack_name: &str,
    assembled: &Assembled,
    interview_summary: &str,
    subject: &Dossier,
    pilot: Option<&PilotNote>,
) -> Result<()> {
    let definition = &assembled.definition;
    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut references = Vec::new();
    for case in &definition.cases {
        let path = case_asset(&case.case_id);
        anyhow::ensure!(
            !files.contains_key(&path),
            "cases {:?} and another share the sidecar {path}; case ids must differ after `-` is read as `_`",
            case.case_id
        );
        let mut bytes = serde_json::to_vec_pretty(case)?;
        bytes.push(b'\n');
        files.insert(path.clone(), bytes);
        references.push(format!("./{path}"));
    }
    let mut entry = json!({
        "definition_id": definition.definition_id,
        "comparability_version": definition.comparability_version,
        "subject": serde_json::to_value(&definition.subject)?,
    });
    if let Some(title) = &definition.title {
        entry["title"] = json!(title);
    }
    interpolate::escape_values(&mut entry);
    entry["cases"] = json!(references);
    let config = json!({"eval_definitions": [entry]});
    let mut bytes = serde_json::to_vec_pretty(&config)?;
    bytes.push(b'\n');
    files.insert(CONFIG.to_owned(), bytes);
    files.insert(
        README.to_owned(),
        readme(assembled, interview_summary, subject, pilot).into_bytes(),
    );

    let manifest = json!({
        "manifest_version": 1,
        "name": pack_name,
        "version": "1.0.0",
        "description": format!(
            "Eval definition {}, drafted by gents utils eval init.",
            definition.definition_id
        ),
        "authors": [GENERATED_BY],
        "tags": ["eval"],
        "assets": files.keys().collect::<Vec<_>>(),
        "config": CONFIG,
    });
    let mut bytes = serde_json::to_vec_pretty(&manifest)?;
    bytes.push(b'\n');
    files.insert("manifest.json".to_owned(), bytes);

    // Validation already refuses case ids that could not name an asset; this
    // keeps every write inside `dir` whatever produced the name.
    if let Some(path) = files
        .keys()
        .find(|path| !gents_pack::pack::is_distributable_asset_path(path))
    {
        anyhow::bail!("refusing to write {path:?}: it is not a pack asset path");
    }
    for (path, bytes) in files {
        let file = dir.join(&path);
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&file, bytes).with_context(|| format!("writing {path}"))?;
    }
    Ok(())
}

async fn round_trip(
    home: &mut EmbeddedHome,
    dir: &Path,
    expected: &EvalDefinition,
    host: &dyn WriteHost,
) -> Result<(), StageError> {
    let does_not_install = |error: anyhow::Error| {
        StageError::Draft(vec![format!(
            "the definition pack does not load and install: {error:#}"
        )])
    };
    let (manifest, assets) = read_pack(dir).map_err(does_not_install)?;
    let loaded = load(home.did(), &manifest, &assets, expected).map_err(does_not_install)?;
    let access = admit_caller(home, host)
        .await
        .context("admitting the operator's client to the scratch home")
        .map_err(StageError::Host)?;
    install_and_read_back(&access, home.did(), &loaded)
        .await
        .map_err(does_not_install)
}

struct Loaded {
    config: gents_documents::PackConfig,
    definition: EvalDefinition,
}

fn load(
    owner: &str,
    manifest: &PackManifest,
    assets: &BTreeMap<String, Vec<u8>>,
    expected: &EvalDefinition,
) -> Result<Loaded> {
    let config = load_pack_config(
        manifest,
        &PackInstallOptions {
            node_did: owner.to_owned(),
        },
        &|path| {
            assets
                .get(path)
                .cloned()
                .with_context(|| format!("pack has no asset {path:?}"))
        },
        &|_name| None,
    )?;
    let [loaded] = config.eval_definitions.as_slice() else {
        anyhow::bail!(
            "the pack loads {} eval definitions, not one",
            config.eval_definitions.len()
        );
    };
    let mut as_drafted = expected.clone();
    as_drafted.node_did = owner.to_owned();
    anyhow::ensure!(
        *loaded == as_drafted,
        "the loaded definition differs from the validated draft"
    );
    let definition = loaded.clone();
    Ok(Loaded { config, definition })
}

// The scratch home's runtime admits the operator's client as an operator;
// the client then installs through the home's client-signed endpoint, as
// every User write does.
async fn admit_caller(home: &mut EmbeddedHome, host: &dyn WriteHost) -> Result<ConfigAccess> {
    let caller = host.caller_identity().await?;
    let capability = caller.client_signing_capability()?;
    home.set_evaluator(caller.clone(), capability);
    gents_store::identity::GrantSet::for_recipient(
        gents_store::identity::Recipient::AuthoringOperator,
    )
    .grant_direct(
        &ConfigAccess::local_as(home.node.clone(), home.did().parse()?),
        &caller.did().parse()?,
    )
    .await?;
    home.client_access(caller.did())
}

async fn install_and_read_back(access: &ConfigAccess, owner: &str, loaded: &Loaded) -> Result<()> {
    let node_record: gents_documents::Node = serde_json::from_value(json!({ "node_did": owner }))?;
    let node_value = serde_json::to_value(&node_record)?;
    let node_plan = DesiredStateApplyPlan::new(vec![gents_documents::DesiredStateApplyDocument {
        collection: Collection::Node,
        add: node_value.clone(),
        update: node_value,
    }])?;
    let plan = DesiredStateApplyPlan::from_pack_config(&loaded.config)?;
    access
        .transact_write("eval.init.round_trip", |txn| {
            let node_plan = &node_plan;
            let plan = &plan;
            Box::pin(async move {
                apply_desired_state_plan(
                    txn,
                    node_plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await?;
                apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
                .map(|_| ())
            })
        })
        .await
        .context("installing the definition pack into a scratch home")?;
    let definition_id = loaded.definition.definition_id.as_str();
    let installed = access
        .transact_write("eval.init.round_trip_read", |txn| {
            Box::pin(async move {
                read_desired_state_record_in_txn(
                    txn,
                    Collection::EvalDefinition,
                    owner,
                    definition_id,
                )
                .await
            })
        })
        .await?
        .with_context(|| format!("the scratch home has no eval definition {definition_id:?}"))?;
    let installed: EvalDefinition =
        serde_json::from_value(installed.1).context("decoding the installed definition")?;
    installed.validate()?;
    anyhow::ensure!(
        installed.cases == loaded.definition.cases,
        "the installed definition's cases differ from the pack's"
    );
    Ok(())
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}
