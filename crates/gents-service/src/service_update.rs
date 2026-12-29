//! Constrained, independently supervised native-service replacement. Durable
//! receipts survive runtime retirement; they never stand in for store locks or
//! the runtime's authenticated admission fence.
use crate::args::ServiceUpdateArgs;
use crate::home_state::{read_init_config, read_runtime_state, resolve_home_dir};
use crate::native_service::{NativeServiceConfig, NativeServiceManager};
use crate::network_settings::NetworkSettings;
use anyhow::{Context, Result};
use gents_protocol::serve_lifecycle::update::{Action, Phase};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[cfg(test)]
mod backup_conformance;
#[cfg(all(test, target_os = "linux"))]
mod copy_executable_tests;
mod execute;
pub(crate) mod files;
pub(crate) mod preflight;
mod recovery;
mod repair_backups;
mod stage;
#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Intent {
    digest: String,
    executable_update: bool,
    network: NetworkSettings,
    environment: Option<std::collections::BTreeMap<String, String>>,
    drain_timeout_secs: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Plan {
    version: u32,
    id: uuid::Uuid,
    home: PathBuf,
    node_did: String,
    endpoint: String,
    prior_build: String,
    intent: Intent,
    prior_network: NetworkSettings,
    prior_definition: Vec<u8>,
    next_definition: Vec<u8>,
    enabled: bool,
    accepted_deadline: String,
    p2p_enabled: bool,
    target_p2p_transport: Option<crate::args::P2pTransportArg>,
    prior_peer_id: Option<String>,
    service_config_dir: PathBuf,
    user_home: PathBuf,
}

impl Plan {
    fn is_same_build(&self) -> bool {
        gents_protocol::serve_lifecycle::update::is_same_build(
            self.intent.executable_update,
            self.intent.digest == self.prior_build,
        )
    }
}

/// Lean `RuntimeReconcile.UpdateHandoff.finishedUpdateLimit`.
pub(super) const FINISHED_UPDATE_LIMIT: usize = 2;

/// Minimum age before an unlocked, non-terminal operation directory whose
/// acceptance deadline has passed is treated as abandoned.
const ABANDONED_OPERATION_GRACE: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// Heavy payload entries reclaimed when pruning old finished or abandoned
/// update directories while preserving `plan.json` and `receipt.json` so CLI
/// idempotency keys remain intact.
const PRUNABLE_UPDATE_PAYLOAD_ENTRIES: &[&str] = &[
    "backup",
    "before-stop",
    "gents",
    "gents.app",
    "prior-gents",
    "prior-gents.app",
    "helper",
    "helper.app",
    "helper-ready.json",
];

/// Lean `RuntimeReconcile.UpdateHandoff.UpdateRetentionStatus`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum UpdateRetentionStatus {
    Active,
    Finished,
    AbandonedUnlocked,
}

/// Lean `RuntimeReconcile.UpdateHandoff.PrunePayloadAction`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum PrunePayloadAction {
    KeepAll,
    PrunePayloadsKeepReceipts,
}

/// Lean `RuntimeReconcile.UpdateHandoff.classifyUpdateStatus`.
/// Only pre-acceptance phases (`Staged`, `Registered`) may become
/// `AbandonedUnlocked`; resumable accepted operations (`Accepted`..=`Installed`)
/// remain `Active` so pruning never removes their payloads or leaves
/// `reject_pending` deadlocked.
pub(super) fn classify_update_status(
    phase: Phase,
    expired: bool,
    unlocked: bool,
) -> UpdateRetentionStatus {
    match phase {
        Phase::Healthy | Phase::Failed => UpdateRetentionStatus::Finished,
        Phase::Staged | Phase::Registered => {
            if expired && unlocked {
                UpdateRetentionStatus::AbandonedUnlocked
            } else {
                UpdateRetentionStatus::Active
            }
        }
        Phase::Accepted | Phase::Retired | Phase::Released | Phase::BackedUp | Phase::Installed => {
            UpdateRetentionStatus::Active
        }
    }
}

/// Lean `RuntimeReconcile.UpdateHandoff.pruneEntryDecision`.
pub(super) fn prune_entry_decision(
    status: UpdateRetentionStatus,
    is_current: bool,
    is_in_use: bool,
    in_use_known: bool,
    within_finished_limit: bool,
) -> PrunePayloadAction {
    if !in_use_known
        || status == UpdateRetentionStatus::Active
        || is_current
        || is_in_use
        || (status == UpdateRetentionStatus::Finished && within_finished_limit)
    {
        PrunePayloadAction::KeepAll
    } else {
        PrunePayloadAction::PrunePayloadsKeepReceipts
    }
}

pub(super) struct UpdateRetentionEntry<I> {
    pub(super) id: I,
    pub(super) status: UpdateRetentionStatus,
}

/// Lean `RuntimeReconcile.UpdateHandoff.retainedUpdates`.
/// Fails closed when `in_use_known` is `false` so an unreadable service
/// definition can never cause the live executable to be pruned.
pub(super) fn retained_updates<'a, I>(
    newest_first: &'a [UpdateRetentionEntry<I>],
    current: Option<&I>,
    in_use: Option<&I>,
    in_use_known: bool,
) -> Vec<&'a I>
where
    I: PartialEq,
{
    if !in_use_known {
        return newest_first.iter().map(|entry| &entry.id).collect();
    }
    let kept_newest_finished: Vec<&I> = newest_first
        .iter()
        .filter(|entry| entry.status == UpdateRetentionStatus::Finished)
        .take(FINISHED_UPDATE_LIMIT)
        .map(|entry| &entry.id)
        .collect();
    newest_first
        .iter()
        .filter(|entry| {
            prune_entry_decision(
                entry.status,
                current == Some(&entry.id),
                in_use == Some(&entry.id),
                true,
                kept_newest_finished.contains(&&entry.id),
            ) == PrunePayloadAction::KeepAll
        })
        .map(|entry| &entry.id)
        .collect()
}

fn has_prunable_payload(dir: &Path) -> bool {
    PRUNABLE_UPDATE_PAYLOAD_ENTRIES
        .iter()
        .any(|name| std::fs::symlink_metadata(dir.join(name)).is_ok())
}

fn parse_rfc3339_nanos(raw: &str) -> Option<i128> {
    chrono::DateTime::parse_from_rfc3339(raw)
        .ok()
        .and_then(|dt| dt.timestamp_nanos_opt())
        .map(i128::from)
}

fn immutable_operation_rank(
    receipt: Option<&Receipt>,
    plan: Option<&Plan>,
    fallback_mtime: std::time::SystemTime,
) -> i128 {
    if let Some(ts) = receipt.and_then(|r| parse_rfc3339_nanos(&r.updated_at)) {
        return ts;
    }
    if let Some(ts) = plan.and_then(|p| parse_rfc3339_nanos(&p.accepted_deadline)) {
        return ts;
    }
    fallback_mtime
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as i128)
        .unwrap_or(0)
}

fn pre_acceptance_expired(
    receipt: Option<&Receipt>,
    plan: Option<&Plan>,
    fallback_mtime: std::time::SystemTime,
) -> bool {
    let expired_by_plan = plan
        .and_then(|plan| chrono::DateTime::parse_from_rfc3339(&plan.accepted_deadline).ok())
        .is_some_and(|deadline| {
            chrono::Utc::now() > deadline.with_timezone(&chrono::Utc) + chrono::Duration::hours(1)
        });
    let expired_by_receipt = receipt
        .and_then(|receipt| chrono::DateTime::parse_from_rfc3339(&receipt.updated_at).ok())
        .is_some_and(|updated| {
            chrono::Utc::now() - updated.with_timezone(&chrono::Utc)
                >= chrono::Duration::seconds(ABANDONED_OPERATION_GRACE.as_secs() as i64)
        });
    let expired_by_mtime = std::time::SystemTime::now()
        .duration_since(fallback_mtime)
        .is_ok_and(|age| age >= ABANDONED_OPERATION_GRACE);
    expired_by_plan || expired_by_receipt || expired_by_mtime
}

fn classify_update_dir_status(
    canonical_path: &Path,
    receipt: Option<&Receipt>,
    plan: Option<&Plan>,
    fallback_mtime: std::time::SystemTime,
) -> UpdateRetentionStatus {
    let Some(receipt) = receipt else {
        return UpdateRetentionStatus::Active;
    };
    let expired = pre_acceptance_expired(Some(receipt), plan, fallback_mtime);
    let unlocked = match files::try_lock(&canonical_path.join("helper.lock")) {
        Ok(Some(_guard)) => true,
        Ok(None) | Err(_) => false,
    };
    classify_update_status(receipt.phase, expired, unlocked)
}

fn prune_update_dir_payloads(dir: &Path) -> bool {
    let mut removed_any = false;
    for name in PRUNABLE_UPDATE_PAYLOAD_ENTRIES {
        let target = dir.join(name);
        let Ok(meta) = std::fs::symlink_metadata(&target) else {
            continue;
        };
        let result = if meta.is_dir() && !meta.file_type().is_symlink() {
            std::fs::remove_dir_all(&target)
        } else {
            std::fs::remove_file(&target)
        };
        match result {
            Ok(()) => removed_any = true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                tracing::warn!(
                    path = %target.display(),
                    %error,
                    "failed pruning service-update payload entry"
                );
            }
        }
    }
    removed_any
}

/// Prunes heavy payloads (`backup/`, staged executables/bundles) from older
/// finished (`Phase::Healthy` / `Phase::Failed`) and expired unlocked
/// pre-acceptance (`Phase::Staged` / `Phase::Registered`)
/// `service-updates/<uuid>` directories while preserving `plan.json` and
/// `receipt.json` for CLI idempotency, and preserving `current`, `in_use`,
/// active/resumable operations (`Accepted`..=`Installed`), and the newest
/// [`FINISHED_UPDATE_LIMIT`] finished operations with payloads. Fails closed
/// whenever `installed_program` cannot be resolved (`in_use_known = false`).
pub(super) fn prune_finished_updates(
    root: &Path,
    current: Option<&Path>,
    installed_program: Option<&Path>,
) -> Result<usize> {
    let Ok(canonical_root) = std::fs::canonicalize(root) else {
        return Ok(0);
    };
    let Some(program) = installed_program else {
        return Ok(0);
    };
    // Fail closed on any canonicalize error (including NotFound) per Lean
    // `UpdateHandoff.unknown_in_use_prunes_nothing`.
    let in_use = match std::fs::canonicalize(program) {
        Ok(canonical) => canonical
            .strip_prefix(&canonical_root)
            .ok()
            .and_then(|relative| relative.components().next())
            .map(|component| canonical_root.join(component.as_os_str())),
        Err(error) => {
            tracing::warn!(
                program = %program.display(),
                %error,
                "could not resolve installed service executable; failing closed and skipping service-update pruning"
            );
            return Ok(0);
        }
    };
    let in_use_known = true;
    let current_canonical = current.and_then(|path| std::fs::canonicalize(path).ok());
    let mut found = Vec::new();
    for entry in std::fs::read_dir(&canonical_root)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !entry.file_type()?.is_dir() || uuid::Uuid::parse_str(name_str).is_err() {
            continue;
        }
        let Ok(canonical_path) = std::fs::canonicalize(&path) else {
            continue;
        };
        // Skip directories whose heavy payloads were already pruned so they
        // never consume retention slots or disturb subsequent sweeps.
        if !has_prunable_payload(&canonical_path) {
            continue;
        }
        let fallback_mtime = entry
            .metadata()
            .and_then(|meta| meta.modified().or_else(|_| meta.created()))
            .unwrap_or(std::time::UNIX_EPOCH);
        let receipt = files::read_json::<Receipt>(&canonical_path.join("receipt.json")).ok();
        let plan = files::read_json::<Plan>(&canonical_path.join("plan.json")).ok();
        let rank = immutable_operation_rank(receipt.as_ref(), plan.as_ref(), fallback_mtime);
        let status = classify_update_dir_status(
            &canonical_path,
            receipt.as_ref(),
            plan.as_ref(),
            fallback_mtime,
        );
        found.push((rank, fallback_mtime, canonical_path, status));
    }
    found.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| right.2.cmp(&left.2)));
    let entries: Vec<UpdateRetentionEntry<PathBuf>> = found
        .iter()
        .map(|(_, _, path, status)| UpdateRetentionEntry {
            id: path.clone(),
            status: *status,
        })
        .collect();
    let kept = retained_updates(
        &entries,
        current_canonical.as_ref(),
        in_use.as_ref(),
        in_use_known,
    );
    let mut pruned = 0usize;
    for (_, fallback_mtime, path, _) in &found {
        if kept.contains(&path) {
            continue;
        }
        let Ok(Some(_helper_lock)) = files::try_lock(&path.join("helper.lock")) else {
            continue;
        };
        // Acquire `receipt.lock` after `helper.lock` (canonical lock order) so
        // receipt transitions (`Registered -> Accepted`) cannot race payload
        // pruning.
        let Ok(Some(_receipt_lock)) = files::try_lock(&path.join("receipt.lock")) else {
            continue;
        };
        let Ok(mut live_receipt) = files::read_json::<Receipt>(&path.join("receipt.json")) else {
            continue;
        };
        let live_plan = files::read_json::<Plan>(&path.join("plan.json")).ok();
        let live_status = classify_update_status(
            live_receipt.phase,
            pre_acceptance_expired(Some(&live_receipt), live_plan.as_ref(), *fallback_mtime),
            true,
        );
        if live_status == UpdateRetentionStatus::Active {
            continue;
        }
        if live_status == UpdateRetentionStatus::AbandonedUnlocked {
            let Some(failed) = live_receipt.phase.step(Action::Fail) else {
                continue;
            };
            live_receipt.phase = failed;
            live_receipt.message =
                "Pre-acceptance service update expired before acknowledgement; payloads pruned."
                    .into();
            live_receipt.updated_at = chrono::Utc::now().to_rfc3339();
            if let Err(error) = files::write_json(&path.join("receipt.json"), &live_receipt) {
                tracing::warn!(
                    path = %path.display(),
                    %error,
                    "could not mark expired pre-acceptance update failed; skipping payload prune"
                );
                continue;
            }
        }
        if prune_update_dir_payloads(path) {
            pruned += 1;
        }
    }
    Ok(pruned)
}

/// Startup sweep of stale `service-updates/<uuid>` payloads for a serving home.
/// Returns `Ok(0)` immediately if `service-updates/` does not exist or if the
/// installed native service executable cannot be resolved (fail-closed).
pub fn prune_stale_updates_on_startup(home: &Path) -> Result<usize> {
    let root = home.join(gents_store::local::home::SERVICE_UPDATES_DIR_NAME);
    if !root.is_dir() {
        return Ok(0);
    }
    let current_exe = std::env::current_exe()?;
    let config = NativeServiceConfig::new(home.to_path_buf(), current_exe)?;
    let manager = NativeServiceManager::new(config)?;
    let definition = match manager.installed_definition() {
        Ok(def) => def,
        Err(_) => return Ok(0),
    };
    let installed = manager.definition_executable(&definition)?;
    prune_finished_updates(&root, None, Some(&installed))
}

#[derive(Serialize, Deserialize)]
struct HelperReady {
    operation_id: uuid::Uuid,
    pid: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Receipt {
    operation_id: uuid::Uuid,
    node_did: String,
    phase: Phase,
    message: String,
    updated_at: String,
    directory: PathBuf,
}
impl Receipt {
    async fn transition(&mut self, action: Action, message: &str) -> Result<()> {
        let mut receipt = self.clone();
        let message = message.to_owned();
        receipt = nuclei::task::spawn_blocking(move || {
            receipt.transition_sync(action, &message)?;
            Ok::<_, anyhow::Error>(receipt)
        })
        .await?;
        *self = receipt;
        Ok(())
    }

    fn transition_sync(&mut self, action: Action, message: &str) -> Result<()> {
        let expected = self.phase;
        let mut receipt = self.clone();
        receipt.phase = expected
            .step(action)
            .context("invalid managed update transition")?;
        receipt.message = message.to_owned();
        receipt.updated_at = chrono::Utc::now().to_rfc3339();
        // The helper and submitting process share a receipt, so a stale
        // acknowledgement must never overwrite a terminal helper failure.
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(receipt.directory.join("receipt.lock"))?;
        lock.lock()?;
        let path = receipt.directory.join("receipt.json");
        let current: Receipt = files::read_json(&path)?;
        anyhow::ensure!(
            current.operation_id == receipt.operation_id && current.phase == expected,
            "managed update receipt changed; read service update-status"
        );
        files::write_json(&path, &receipt)?;
        *self = receipt;
        Ok(())
    }
}

fn management_config(plan: &Plan) -> Result<NativeServiceConfig> {
    let mut config = NativeServiceConfig::new(
        plan.home.clone(),
        operation_dir(&plan.home, plan.id).join("gents"),
    )?;
    config.service_config_dir = plan.service_config_dir.clone();
    config.user_home = plan.user_home.clone();
    Ok(config)
}

fn service_config(plan: &Plan) -> Result<NativeServiceConfig> {
    let mut config = management_config(plan)?;
    if plan.intent.executable_update {
        let directory = operation_dir(&plan.home, plan.id);
        config.executable = files::staged_executable_path(&directory, "gents")?;
    } else {
        config.executable = NativeServiceManager::new(config.clone())?
            .definition_executable(&plan.prior_definition)?;
    }
    Ok(config)
}

fn operation_dir(home: &Path, id: uuid::Uuid) -> PathBuf {
    home.join(gents_store::local::home::SERVICE_UPDATES_DIR_NAME)
        .join(id.to_string())
}

async fn emit(value: &impl Serialize) -> Result<()> {
    use nuclei::io::AsyncWriteExt as _;
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    let mut stdout = nuclei::io::stdout();
    stdout.write_all(&bytes).await?;
    stdout.flush().await?;
    Ok(())
}

pub async fn submit(args: ServiceUpdateArgs) -> Result<()> {
    submit_to(args, None, &mut nuclei::io::stdout())
        .await
        .map(drop)
}

async fn submit_to<W>(
    args: ServiceUpdateArgs,
    helper: Option<PathBuf>,
    writer: &mut W,
) -> Result<Receipt>
where
    W: nuclei::io::AsyncWrite + Unpin,
{
    let home = nuclei::fs::canonicalize(resolve_home_dir(args.home.as_deref())).await?;
    let id = args.operation_id.unwrap_or_else(uuid::Uuid::new_v4);
    let (plan, mut receipt, _submission_lock) =
        nuclei::task::spawn_blocking(move || stage::prepare(home, id, args, helper)).await?;
    if receipt.phase == Phase::Staged {
        let registration = async {
            execute::validate_live(&plan).await?;
            let copy = plan.clone();
            nuclei::task::spawn_blocking(move || {
                let directory = operation_dir(&copy.home, copy.id);
                register_unless_helper_runs(&directory, Registrant::Submitter, || {
                    NativeServiceManager::new(service_config(&copy)?)?
                        .register_updater(&directory, copy.id)
                })
            })
            .await?;
            wait_for_helper(&plan, Duration::from_secs(20)).await?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        if let Err(error) = registration {
            receipt
                .transition(
                    Action::Fail,
                    &format!(
                        "Preflight or helper registration failed; runtime unchanged: {error:#}"
                    ),
                )
                .await?;
            return Err(error.context(format!(
                "update {} failed; inspect `gents runtime service update-status --home {} {}`",
                plan.id,
                plan.home.display(),
                plan.id
            )));
        }
        receipt
            .transition(
                Action::Register(true),
                "Independent updater registered; no retirement before acknowledgement",
            )
            .await?;
    }
    if !matches!(receipt.phase, Phase::Healthy | Phase::Failed) {
        // An acknowledged operation may outlive a host reboot or an unloaded
        // helper job. Re-register the same constrained job, never a second plan.
        let copy = plan.clone();
        nuclei::task::spawn_blocking(move || {
            let directory = operation_dir(&copy.home, copy.id);
            register_unless_helper_runs(&directory, Registrant::Submitter, || {
                NativeServiceManager::new(service_config(&copy)?)?
                    .register_updater(&directory, copy.id)
            })
        })
        .await?;
        if receipt.phase == Phase::Registered {
            wait_for_helper(&plan, Duration::from_secs(20)).await?;
        }
    }
    if receipt.phase == Phase::Registered {
        acknowledge(&mut receipt, writer).await?;
        return Ok(receipt);
    }
    use nuclei::io::AsyncWriteExt as _;
    let mut bytes = serde_json::to_vec(&receipt)?;
    bytes.push(b'\n');
    writer.write_all(&bytes).await?;
    writer.flush().await?;
    Ok(receipt)
}

async fn wait_for_helper(plan: &Plan, limit: Duration) -> Result<()> {
    let path = operation_dir(&plan.home, plan.id).join("helper-ready.json");
    nuclei::time::timeout(limit, async {
        let mut changes =
            files::Changes::watch(path.parent().context("operation directory")?).await?;
        loop {
            if nuclei::fs::try_exists(&path).await? {
                let ready: HelperReady = files::read_json_async(&path).await?;
                anyhow::ensure!(
                    ready.operation_id == plan.id && ready.pid != 0,
                    "helper readiness belongs to a different operation"
                );
                return Ok::<_, anyhow::Error>(());
            }
            changes.changed().await?;
        }
    })
    .await
    .context("native updater did not acknowledge startup; runtime unchanged")?
}

async fn acknowledge<W>(receipt: &mut Receipt, writer: &mut W) -> Result<()>
where
    W: nuclei::io::AsyncWrite + Unpin,
{
    use nuclei::io::AsyncWriteExt as _;
    let mut accepted = receipt.clone();
    accepted.phase = Phase::Accepted;
    accepted.message =
        "Accepted, not completed. Finish this turn; read service update-status after reconnect."
            .into();
    let mut bytes = serde_json::to_vec(&accepted)?;
    bytes.push(b'\n');
    // Do not release the helper on a failed or unflushed acknowledgement.
    // The runtime's existing busy fence still waits for this tool and turn.
    writer.write_all(&bytes).await?;
    writer.flush().await?;
    receipt
        .transition(Action::Acknowledge, &accepted.message)
        .await
}

/// A running helper holds its operation's lock from start through its terminal
/// cleanup, and owns its registration until then: that cleanup removes the job
/// definition, so registering beside it races the removal (`systemctl start`
/// of a unit just deleted). Every registrant decides under the lock on the
/// receipt read under it (Lean `RuntimeReconcile.UpdateHandoff.helperRegistration`)
/// and registers while holding it.
fn register_unless_helper_runs(
    directory: &Path,
    caller: Registrant,
    register: impl FnOnce() -> Result<()>,
) -> std::result::Result<HelperRegistration, HelperRegistrationError> {
    let Some(_helper) =
        files::try_lock(&directory.join("helper.lock")).map_err(HelperRegistrationError::Lock)?
    else {
        return Ok(HelperRegistration::HelperOwns);
    };
    let receipt: Receipt = files::read_json(&directory.join("receipt.json"))
        .map_err(HelperRegistrationError::Register)?;
    let decision = helper_registration(caller, receipt.phase);
    if decision == HelperRegistration::Register {
        register().map_err(HelperRegistrationError::Register)?;
    }
    Ok(decision)
}

fn helper_registration(caller: Registrant, phase: Phase) -> HelperRegistration {
    match (phase, caller) {
        (Phase::Healthy | Phase::Failed, _) => HelperRegistration::Finished,
        (Phase::Staged | Phase::Registered, Registrant::Status) => {
            HelperRegistration::SubmitterOwns
        }
        _ => HelperRegistration::Register,
    }
}

/// Before acknowledgement only the submitter and the helper contend for
/// `helper.lock`, so a submitter that cannot take it knows the helper holds it
/// (Lean `RuntimeReconcile.UpdateHandoff.statusTakesLock`).
fn status_takes_lock(phase: Phase) -> bool {
    helper_registration(Registrant::Status, phase) == HelperRegistration::Register
}

#[derive(Clone, Copy, Debug, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Registrant {
    Submitter,
    Status,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum HelperRegistration {
    Register,
    HelperOwns,
    Finished,
    SubmitterOwns,
}

#[derive(Debug, thiserror::Error)]
enum HelperRegistrationError {
    #[error("could not open or take the update helper's lock")]
    Lock(#[source] std::io::Error),
    #[error("could not register the update helper")]
    Register(#[source] anyhow::Error),
}

pub async fn status(home: Option<PathBuf>, id: uuid::Uuid) -> Result<()> {
    let home = resolve_home_dir(home.as_deref());
    let receipt = nuclei::task::spawn_blocking(move || -> Result<Receipt> {
        let directory = operation_dir(&home, id);
        let receipt: Receipt = files::read_json(&directory.join("receipt.json"))?;
        if status_takes_lock(receipt.phase) {
            register_unless_helper_runs(&directory, Registrant::Status, || {
                let plan: Plan = files::read_json(&directory.join("plan.json"))?;
                anyhow::ensure!(
                    plan.id == id && plan.home == std::fs::canonicalize(&home)?,
                    "update plan does not match home"
                );
                NativeServiceManager::new(service_config(&plan)?)?.register_updater(&directory, id)
            })?;
        }
        Ok(receipt)
    })
    .await?;
    emit(&receipt).await
}

pub fn executable_digest(path: &Path) -> Result<String> {
    files::digest(path)
}

pub async fn check(home: Option<PathBuf>) -> Result<()> {
    emit(&check_metadata(home, preflight::check_store_key).await?).await
}

async fn check_metadata<R>(home: Option<PathBuf>, read_key: R) -> Result<serde_json::Value>
where
    R: FnOnce(
            &Path,
            Option<&gents_store::local::store_key::StoreEncryption>,
        ) -> std::result::Result<(), preflight::PreflightError>
        + Send
        + 'static,
{
    let Some(home) = home else {
        return Ok(metadata(false));
    };
    let _keychain = crate::process_resources::prevent_keychain_prompts(true)?;
    let (identity, state, settings) = nuclei::task::spawn_blocking(move || -> Result<_> {
        gents_store::local::storage_backend::reject_legacy_store(
            &gents_store::local::home::default_data_dir(&home),
        )?;
        let config = read_init_config(&home)?.context("home must be initialized")?;
        read_key(&home, config.store_encryption.as_ref())?;
        let state = read_runtime_state(&home)?.context("runtime endpoint missing")?;
        let settings = NetworkSettings::read(&home)?;
        let identity = crate::home_state::load_initialized_home_identity(&home, &config)?;
        anyhow::ensure!(
            state.node_did == config.node_did,
            "runtime identity mismatch"
        );
        Ok((identity, state, settings))
    })
    .await?;
    execute::endpoint(&state.graphql, &settings)?;
    let access = gents_store::config_client::ConfigAccess::Graphql(
        gents_store::config_client::GraphqlEndpoint::as_principal(state.graphql, identity.did())
            .with_client_signing_capability(identity.client_signing_capability()?)?,
    );
    let versions = access
        .collection_versions()
        .await?
        .into_iter()
        .map(serde_json::from_value)
        .collect::<std::result::Result<Vec<schema::CollectionVersion>, _>>()?;
    gents_store::schema::catalog::check_lineages(&versions, access.home_policy_ids().await?)?;
    Ok(metadata(true))
}

pub(crate) fn metadata(schema_checked: bool) -> serde_json::Value {
    serde_json::json!({
        "handoff_version": 1,
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "schema_checked": schema_checked,
        "network_p2p_transport": true,
        "service_label": crate::native_service::SERVICE_LABEL,
        "systemd_unit": crate::native_service::SYSTEMD_UNIT
    })
}

pub async fn run(home: PathBuf, id: uuid::Uuid) -> Result<()> {
    let directory = operation_dir(&home, id);
    let plan: Plan = files::read_json_async(&directory.join("plan.json")).await?;
    anyhow::ensure!(
        plan.version == 1 && plan.id == id && plan.home == nuclei::fs::canonicalize(&home).await?,
        "update plan does not match helper invocation"
    );
    let guarded = management_config(&plan)?;
    nuclei::task::spawn_blocking(move || -> Result<()> {
        Ok(crate::lifecycle::refuse_update_from_its_runtime(
            &NativeServiceManager::new(guarded)?,
        )?)
    })
    .await?;
    let lock_dir = directory.clone();
    let _lock =
        nuclei::task::spawn_blocking(move || files::lock(&lock_dir.join("helper.lock"))).await?;
    let mut receipt: Receipt = files::read_json_async(&directory.join("receipt.json")).await?;
    if matches!(receipt.phase, Phase::Healthy | Phase::Failed) {
        return cleanup_helper(&plan).await;
    }
    // This is a readiness observation, not authority to retire. The helper
    // still authenticates the node/build through the existing control owner.
    let ready = HelperReady {
        operation_id: plan.id,
        pid: std::process::id(),
    };
    let ready_path = directory.join("helper-ready.json");
    nuclei::task::spawn_blocking(move || files::write_json(&ready_path, &ready)).await?;
    let mut reservation = None;
    let result = execute::apply(&plan, &mut receipt, &mut reservation).await;
    if let Err(error) = result {
        // No automatic binary rollback: opening a newer store can make the
        // old executable incompatible. Keep the cold backup for explicit recovery.
        let recovery = recovery::restore_unstarted(&plan, receipt.phase, &mut reservation).await;
        let detail = match recovery {
            Ok(true) => "Prior runtime restored using the verified compatible build; store data was not rolled back.".to_owned(),
            Ok(false) => "No data reset or automatic store rollback. Inspect this receipt and backup before external recovery.".to_owned(),
            Err(error) => format!("Prior runtime recovery unavailable: {error:#}. No data reset or automatic store rollback."),
        };
        let current: Receipt = files::read_json_async(&directory.join("receipt.json")).await?;
        if !matches!(current.phase, Phase::Healthy | Phase::Failed) {
            receipt = current;
            receipt
                .transition(Action::Fail, &format!("{error:#}. {detail}"))
                .await?;
        }
    }
    let cleanup_result = cleanup_helper(&plan).await;
    let prune_home = plan.home.clone();
    let prune_current = directory.clone();
    let prune_config = management_config(&plan)?;
    let _ = nuclei::task::spawn_blocking(move || {
        let root = prune_home.join(gents_store::local::home::SERVICE_UPDATES_DIR_NAME);
        let installed = NativeServiceManager::new(prune_config)
            .ok()
            .and_then(|manager| manager.installed_definition().ok().map(|def| (manager, def)))
            .and_then(|(manager, def)| manager.definition_executable(&def).ok());
        if let Err(error) =
            prune_finished_updates(&root, Some(&prune_current), installed.as_deref())
        {
            tracing::warn!(error = %format!("{error:#}"), "older finished service-update backups were not pruned");
        }
    })
    .await;
    cleanup_result
}

async fn cleanup_helper(plan: &Plan) -> Result<()> {
    // Manually invoked recovery/status tests have no registered helper. Do not
    // touch the user's native manager unless this operation owns a definition.
    let directory = operation_dir(&plan.home, plan.id);
    let Ok(platform) = crate::native_service::NativeServicePlatform::current() else {
        return Ok(());
    };
    let config = management_config(plan)?;
    let registered = match platform {
        crate::native_service::NativeServicePlatform::Macos => directory.join("updater.plist"),
        crate::native_service::NativeServicePlatform::Linux => {
            config.service_config_dir.join(format!(
                "{}.update-{}.service",
                crate::native_service::SERVICE_LABEL,
                plan.id
            ))
        }
    };
    if !nuclei::fs::try_exists(registered).await? {
        return Ok(());
    }
    let id = plan.id;
    nuclei::task::spawn_blocking(move || {
        NativeServiceManager::new(config)?.unregister_updater(&directory, id)
    })
    .await
}

#[derive(Clone)]
pub(crate) struct RepairBackup {
    pub(crate) directory: PathBuf,
    config: NativeServiceConfig,
    definition: Vec<u8>,
    network: NetworkSettings,
    enabled: bool,
    running: bool,
    prior_executable: Option<PathBuf>,
}

pub(crate) fn begin_repair_backup(manager: &NativeServiceManager) -> Result<Option<RepairBackup>> {
    if !manager.home().is_dir()
        || !gents_store::local::home::default_data_dir(manager.home()).is_dir()
    {
        return Ok(None);
    }
    let definition = manager.installed_definition()?;
    let status = manager.status()?;
    let config = manager.config().clone();
    let network = NetworkSettings::read(&config.home)?;
    let root = config
        .home
        .join(gents_store::local::home::SERVICE_UPDATES_DIR_NAME);
    files::private_dir(&root)?;
    files::check_backup_capacity(&config.home, &root)?;
    let directory = root.join(format!("repair-{}", uuid::Uuid::new_v4()));
    files::private_dir(&directory)?;
    files::backup_snapshot(
        &config.home,
        &definition,
        &network,
        &directory,
        "before-stop",
    )?;
    let original = manager.definition_executable(&definition)?;
    let prior_executable = if original.is_file() {
        Some(repair_backups::save_program(&root, &directory, &original)?)
    } else {
        None
    };
    if let Err(error) = repair_backups::prune(&root, &directory, &original) {
        tracing::warn!(error = %format!("{error:#}"), "older repair backups were not pruned");
    }
    Ok(Some(RepairBackup {
        directory,
        config,
        definition,
        network,
        enabled: status.enabled,
        running: status.running,
        prior_executable,
    }))
}

pub(crate) async fn finish_repair_backup(backup: Option<&RepairBackup>) -> Result<()> {
    let Some(backup) = backup.cloned() else {
        return Ok(());
    };
    let store = gents_store::local::home::acquire_home_store(
        &backup.config.home,
        gents_store::local::home::STORE_RELEASE_WAIT,
    )
    .await?;
    nuclei::task::spawn_blocking(move || {
        let _store = store;
        files::backup_snapshot(
            &backup.config.home,
            &backup.definition,
            &backup.network,
            &backup.directory,
            "backup",
        )
    })
    .await
}

pub(crate) fn can_restore_repair(
    observed: &gents_protocol::operations::install_repair::RepairRecoveryObservation,
) -> bool {
    Phase::Installed.can_restore_prior(observed.candidate_exposed, observed.same_build)
}

pub(crate) fn expose_repair_candidate(directory: Option<&Path>) -> Result<()> {
    if let Some(directory) = directory {
        files::write_json(&directory.join("candidate-exposed.json"), &true)?;
    }
    Ok(())
}

pub(crate) async fn restore_repair_service(
    backup: &RepairBackup,
    target: &NativeServiceConfig,
) -> Result<()> {
    let backup = backup.clone();
    let inspected = backup.clone();
    let target = target.clone();
    let (cleanup, observation, unchanged, other_home) =
        nuclei::task::spawn_blocking(move || -> Result<_> {
            let manager = NativeServiceManager::new(target.clone())?;
            let path =
                target.definition_path(crate::native_service::NativeServicePlatform::current()?);
            let current = match std::fs::read(&path) {
                Ok(bytes) => Some(bytes),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.into()),
            };
            let prior_definition = current.as_ref() == Some(&inspected.definition);
            let cleanup = if prior_definition {
                inspected.config.clone()
            } else {
                target.clone()
            };
            if let Some(current) = current.as_ref().filter(|_| !prior_definition) {
                anyhow::ensure!(
                    manager.definition_executable(current)? == target.executable,
                    "service changed outside this repair; recovery refused"
                );
            }
            let unchanged = prior_definition
                && NativeServiceManager::new(inspected.config.clone())?
                    .status()?
                    .running
                    == inspected.running;
            let same_build = inspected.prior_executable.as_ref().is_some_and(|prior| {
                matches!((files::digest(prior), files::digest(&target.executable)),
                (Ok(prior), Ok(candidate)) if prior == candidate)
            });
            let candidate_exposed = inspected
                .directory
                .join("candidate-exposed.json")
                .try_exists()?
                || current
                    .as_ref()
                    .is_some_and(|current| *current != inspected.definition);
            let other_home = if target.home.is_dir()
                && std::fs::canonicalize(&target.home)?
                    != std::fs::canonicalize(&inspected.config.home)?
            {
                Some(target.home)
            } else {
                None
            };
            Ok((
                cleanup,
                gents_protocol::operations::install_repair::RepairRecoveryObservation {
                    candidate_exposed,
                    same_build,
                },
                unchanged,
                other_home,
            ))
        })
        .await?;
    if unchanged {
        return Ok(());
    }
    anyhow::ensure!(can_restore_repair(&observation),
        "the replacement may have opened this store; prior executable was not restored. Backup retained at {}",
        backup.directory.display());
    let reservation = nuclei::time::timeout(
        Duration::from_secs(60),
        gents_store::local::home::reserve_runtime_startup(&backup.config.home),
    )
    .await
    .context("prior runtime startup is still active; recovery refused")??;
    let other_reservation = match other_home.as_ref() {
        Some(home) => Some(
            nuclei::time::timeout(
                Duration::from_secs(60),
                gents_store::local::home::reserve_runtime_startup(home),
            )
            .await
            .context("replacement startup is still active; recovery refused")??,
        ),
        None => None,
    };
    let mut locks = vec![
        gents_store::local::home::acquire_home_store(
            &backup.config.home,
            gents_store::local::home::STORE_RELEASE_WAIT,
        )
        .await?,
    ];
    if let Some(home) = other_home {
        locks.push(
            gents_store::local::home::acquire_home_store(
                &home,
                gents_store::local::home::STORE_RELEASE_WAIT,
            )
            .await?,
        );
    }
    let locked = backup.clone();
    let store_locks = nuclei::task::spawn_blocking(move || -> Result<_> {
        let saved_init = locked.directory.join("before-stop/init.json");
        if saved_init.is_file() {
            anyhow::ensure!(
                std::fs::read(saved_init)? == std::fs::read(locked.config.home.join("init.json"))?,
                "node identity or configuration changed; recovery refused"
            );
        }
        anyhow::ensure!(
            NetworkSettings::read(&locked.config.home)? == locked.network,
            "network settings changed outside this repair; recovery refused"
        );
        Ok(locks)
    })
    .await?;
    let stopped = cleanup.clone();
    let pid = nuclei::task::spawn_blocking(move || -> Result<_> {
        let manager = NativeServiceManager::new(stopped)?;
        let pid = manager.job_pid()?;
        manager.stop(false)?;
        Ok(pid)
    })
    .await?;
    #[cfg(unix)]
    if let Some(pid) = pid {
        anyhow::ensure!(
            crate::native_service::wait_for_process_exit(pid, Duration::from_secs(20)).await,
            "replacement process did not stop; prior service was not overwritten"
        );
    }
    #[cfg(not(unix))]
    let _ = pid;
    let restored = backup.clone();
    let config = nuclei::task::spawn_blocking(move || -> Result<_> {
        NativeServiceManager::new(cleanup)?.uninstall()?;
        let replace = restored.prior_executable.is_some();
        let mut config = restored.config;
        if let Some(executable) = restored.prior_executable {
            config.executable = executable;
        }
        NativeServiceManager::new(config.clone())?.install_carrying(
            &restored.definition,
            replace,
            restored.enabled,
        )?;
        Ok(config)
    })
    .await?;
    drop(store_locks);
    drop(other_reservation);
    drop(reservation);
    if backup.running {
        nuclei::task::spawn_blocking(move || NativeServiceManager::new(config)?.start(false))
            .await?;
    }
    Ok(())
}

pub(crate) async fn can_update_live(home: &Path) -> Result<bool> {
    use gents_protocol::serve_lifecycle::control::{
        RuntimeOperation, NATIVE_STARTUP_FENCE_CAPABILITY,
    };
    let selected_home = home.to_path_buf();
    let (state, init) = nuclei::task::spawn_blocking(move || -> Result<_> {
        Ok((
            read_runtime_state(&selected_home)?,
            read_init_config(&selected_home)?,
        ))
    })
    .await?;
    let (Some(state), Some(init)) = (state, init) else {
        return Ok(false);
    };
    let url = url::Url::parse(&state.graphql)?;
    let client = gents_protocol::graphql::http_client_builder()?
        .timeout(Duration::from_secs(5))
        .build()?;
    let observed = match crate::runtime_control::control(
        &client,
        &url,
        &init.node_did,
        RuntimeOperation::Observe,
        None,
    )
    .await
    {
        Ok(Some(observed)) => observed,
        Ok(None) => return Ok(false),
        Err(error) if error.is_unsupported() => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    if observed.capabilities.get(NATIVE_STARTUP_FENCE_CAPABILITY) != Some(&1) {
        return Ok(false);
    }
    let config = NativeServiceConfig::new(home.to_path_buf(), std::env::current_exe()?)?;
    let installed = nuclei::task::spawn_blocking(move || {
        let manager = NativeServiceManager::new(config)?;
        let definition = manager.installed_definition()?;
        files::digest(&manager.definition_executable(&definition)?)
    })
    .await?;
    if observed.build != installed {
        return Ok(false);
    }
    repair_preflight(home, preflight::check_store_key).await
}

async fn repair_preflight<R>(home: &Path, read_key: R) -> Result<bool>
where
    R: FnOnce(
            &Path,
            Option<&gents_store::local::store_key::StoreEncryption>,
        ) -> std::result::Result<(), preflight::PreflightError>
        + Send
        + 'static,
{
    match check_metadata(Some(home.to_path_buf()), read_key).await {
        Ok(_) => Ok(true),
        Err(error)
            if gents_store::local::storage_backend::incompatible_store(
                error.as_ref(),
                &gents_store::local::home::default_data_dir(home),
            )
            .is_some() =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

pub(crate) async fn replace_for_repair(home: &Path, executable: &Path) -> Result<PathBuf> {
    let candidate = executable.to_path_buf();
    let digest = nuclei::task::spawn_blocking(move || files::digest(&candidate)).await?;
    let args = ServiceUpdateArgs {
        home: Some(home.to_path_buf()),
        executable: Some(executable.to_path_buf()),
        sha256: Some(digest),
        operation_id: None,
        network: Default::default(),
        environment_file: None,
        drain_timeout_secs: 300,
    };
    let receipt = submit_to(
        args,
        Some(executable.to_path_buf()),
        &mut nuclei::io::sink(),
    )
    .await?;
    let path = receipt.directory.clone();
    let completed = async {
        let mut changes = files::Changes::watch(&path).await?;
        loop {
            let receipt: Receipt = files::read_json_async(&path.join("receipt.json")).await?;
            match receipt.phase {
                Phase::Healthy => return Ok(path.join("backup")),
                Phase::Failed => anyhow::bail!(
                    "managed update failed: {}; inspect operation {}",
                    receipt.message,
                    receipt.operation_id
                ),
                _ => changes.changed().await?,
            }
        }
    };
    nuclei::time::timeout(Duration::from_secs(420), completed)
        .await
        .context("managed update is still in progress; inspect service update-status")?
}

#[derive(Debug, thiserror::Error)]
#[error("could not stage the repair executable: {0}")]
pub struct ExecutableStageError(#[source] anyhow::Error);

fn stage_repair_app_bundle(
    source_app: &Path,
    exec_name: &str,
    digest: &str,
    directory: &Path,
) -> Result<PathBuf> {
    let _lock = files::submission_lock(&directory.join(".stage.lock"))?;
    let target_bundle = directory.join("gents.app");
    if let Ok(existing) = files::verify_staged_bundle(&target_bundle, Some(exec_name), false) {
        if files::digest(&existing).is_ok_and(|found| found == digest)
            && files::validate_native_executable(&existing).is_ok()
        {
            return Ok(existing);
        }
    }
    let staging = tempfile::Builder::new()
        .prefix(".staging-")
        .tempdir_in(directory)?;
    let staged = files::stage_bundle(source_app, exec_name, staging.path(), "gents")?;
    anyhow::ensure!(
        files::digest(&staged)? == digest,
        "repair source changed while staging"
    );
    files::validate_native_executable(&staged)?;
    let staged_bundle = staging.path().join("gents.app");
    let target = target_bundle.join("Contents").join("MacOS").join(exec_name);
    if std::fs::symlink_metadata(&target_bundle).is_ok() {
        let stale = tempfile::Builder::new()
            .prefix(".stale-")
            .tempdir_in(directory)?;
        let stale_bundle = stale.path().join("gents.app");
        std::fs::rename(&target_bundle, &stale_bundle)?;
        if let Err(error) = std::fs::rename(&staged_bundle, &target_bundle) {
            let _ = std::fs::rename(&stale_bundle, &target_bundle);
            return Err(error.into());
        }
    } else {
        std::fs::rename(&staged_bundle, &target_bundle)?;
    }
    #[cfg(unix)]
    std::fs::File::open(directory)?.sync_all()?;
    Ok(target)
}

pub fn stage_repair_executable(
    source: &Path,
    desktop_root: &Path,
) -> std::result::Result<PathBuf, ExecutableStageError> {
    (|| -> Result<PathBuf> {
        let digest = files::digest(source)?;
        let root = desktop_root.join("runtime");
        std::fs::create_dir_all(&root)?;
        let directory = root.join(format!("repair-{digest}"));
        std::fs::create_dir_all(&directory)?;
        if let Some((source_app, exec_name)) = files::enclosing_macos_app(source) {
            return stage_repair_app_bundle(&source_app, &exec_name, &digest, &directory);
        }
        let target = directory.join("gents");
        if target.exists() && files::digest(&target)? == digest {
            return Ok(target);
        }
        // A directory rather than a NamedTempFile: its open descriptor would
        // be a writer of the executable (see `files::copy_executable`).
        let staging = tempfile::Builder::new()
            .prefix(".staging-")
            .tempdir_in(&directory)?;
        let staged = staging.path().join("gents");
        files::copy_executable(source, &staged)?;
        anyhow::ensure!(
            files::digest(&staged)? == digest,
            "repair source changed while staging"
        );
        files::validate_native_executable(&staged)?;
        std::fs::rename(&staged, &target)?;
        std::fs::File::open(&directory)?.sync_all()?;
        Ok(target)
    })()
    .map_err(ExecutableStageError)
}
