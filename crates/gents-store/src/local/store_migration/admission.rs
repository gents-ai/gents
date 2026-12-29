use std::fs;
use std::path::Path;

use crate::local::document_acp::DocumentAcp;

use super::deployment::{
    admit_deployment_migration, inspect_home_deployment, startup_admission,
    DeploymentMigrationVerdict, HomeDeployment, InvocationMode, JournalState, ObservedDeployment,
    PendingRoleSwitch, StartupDecision, StoreStatus,
};
#[cfg(feature = "http-server")]
use super::fs_ops::verify_store_lock_matches;
use super::journal::{
    abort_staging_clean, exists_no_symlink, load_journal, retired_path, staging_path,
};
use super::manifest::{inspect_manifest, read_versioned_manifest, LegacyStoreManifest};
use super::plan::{rc9_upgrade_plan, UpgradePlan};
#[cfg(feature = "http-server")]
use super::replay::{stage_and_verify_rebuild, MigrationExecutionContext, StagedMigrationReport};
#[cfg(feature = "http-server")]
use super::{begin_staged_migration, run_staged_migration};
use super::{
    open_disposition, AcpProvider, Lineage, MigrationPhase, OpenDisposition, Result,
    StoreMigrationError, LINEAGE_VERSION, MARKER_PREFIX, STORE_CONTRACT_VERSION,
};

pub(crate) fn classify_markers(current: u64, names: &[String]) -> (Lineage, Option<u64>) {
    let mut marked = false;
    let mut newer = false;
    let mut parsed_versions = Vec::new();
    for suffix in names
        .iter()
        .filter_map(|name| name.strip_prefix(MARKER_PREFIX))
    {
        match suffix
            .parse::<u64>()
            .ok()
            .filter(|version| version.to_string() == suffix)
        {
            Some(version) if version == current => return (Lineage::Current, Some(current)),
            Some(version) => {
                newer |= version > current;
                parsed_versions.push(version);
            }
            None => newer = true,
        }
        marked = true;
    }
    if newer {
        (Lineage::Newer, None)
    } else if marked {
        let unique = match parsed_versions.as_slice() {
            [only] => Some(*only),
            _ => None,
        };
        (Lineage::Older, unique)
    } else {
        (Lineage::Unmarked, None)
    }
}

/// Reads only directory entry names and `.gents-store-manifest.json`, taking no
/// lock and mutating nothing so refusals leave the home byte-identical.
pub fn inspect_store_disposition(
    data: &Path,
    current_lineage: u64,
    migratable_from: bool,
    before_lock: bool,
) -> Result<OpenDisposition> {
    let names = fs::read_dir(data)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<std::io::Result<Vec<_>>>()?;
    let (lineage, observed_marker) = classify_markers(current_lineage, &names);
    let manifest = inspect_manifest(data, current_lineage, observed_marker)?;
    Ok(open_disposition(
        lineage,
        manifest,
        migratable_from,
        before_lock,
    ))
}

pub(crate) fn inspect_store_refusal(
    data: &Path,
    before_lock: bool,
) -> Result<Option<gents_protocol::operations::install_repair::IncompatibleStoreKind>> {
    use gents_protocol::operations::install_repair::IncompatibleStoreKind;
    Ok(
        match inspect_store_disposition(data, LINEAGE_VERSION, false, before_lock)? {
            OpenDisposition::Open => None,
            OpenDisposition::RefuseOlder => Some(IncompatibleStoreKind::UnknownLineage),
            OpenDisposition::RefuseOlderContract | OpenDisposition::Migrate => {
                Some(IncompatibleStoreKind::OtherVersionSchema)
            }
            OpenDisposition::RefuseNewer => Some(IncompatibleStoreKind::ForeignVersion),
            OpenDisposition::RefuseCorrupt => Some(IncompatibleStoreKind::UnsupportedOrCorrupt),
        },
    )
}

#[derive(Debug, Clone)]
pub struct StartupInspection {
    pub status: StoreStatus,
    pub journal: JournalState,
    pub deployment: ObservedDeployment,
    pub decision: StartupDecision,
    pub upgrade_plan: Option<UpgradePlan>,
    pub source_manifest: Option<LegacyStoreManifest>,
    pub deployment_verdict: Option<DeploymentMigrationVerdict>,
}

/// Checks `data.migration.json` before requiring `data/` to exist so a crash
/// between `RetireSource` and `PromoteStage` resumes cleanly.
pub fn inspect_startup_admission(
    data: &Path,
    invocation: InvocationMode,
    signer_ready: bool,
) -> StartupInspection {
    let journal_res = load_journal(data);
    let journal_state = match &journal_res {
        Ok(None) => JournalState::Absent,
        Ok(Some(j)) => match j.phase {
            MigrationPhase::Staging => JournalState::Staging,
            MigrationPhase::Verified => JournalState::Verified,
            MigrationPhase::Promoted => JournalState::Promoted,
        },
        Err(_) => JournalState::Corrupt,
    };

    let data_exists = exists_no_symlink(data).unwrap_or(false) && data.is_dir();
    let probe_dir = if data_exists {
        Some(data.to_path_buf())
    } else if journal_state == JournalState::Verified
        && exists_no_symlink(&staging_path(data)).unwrap_or(false)
    {
        Some(staging_path(data))
    } else if exists_no_symlink(&retired_path(data)).unwrap_or(false) {
        Some(retired_path(data))
    } else {
        None
    };

    let source_manifest = probe_dir
        .as_deref()
        .and_then(|dir| read_versioned_manifest(dir).ok().flatten());

    let deployment = match probe_dir.as_deref() {
        Some(dir) => inspect_home_deployment(dir, source_manifest.as_ref().map(|m| m.document_acp)),
        None => ObservedDeployment {
            home_deployment: HomeDeployment::UnknownOrCorrupt,
            mode: None,
            pending_switch: PendingRoleSwitch::None,
            pending_handover: false,
            deployment_intact: false,
            recorded: None,
        },
    };

    let upgrade_plan = source_manifest.as_ref().and_then(|m| {
        let provider = match m.document_acp {
            DocumentAcp::Local => AcpProvider::Local,
            DocumentAcp::Vera => AcpProvider::Vera,
        };
        rc9_upgrade_plan(
            m.lineage,
            u64::from(m.contract_version),
            LINEAGE_VERSION,
            u64::from(STORE_CONTRACT_VERSION),
            provider,
        )
    });

    let status = if !data_exists {
        StoreStatus::Absent
    } else {
        let migratable = upgrade_plan.is_some();
        match inspect_store_disposition(data, LINEAGE_VERSION, migratable, true) {
            Ok(disp) => StoreStatus::from(disp),
            Err(_) => StoreStatus::RefuseCorrupt,
        }
    };

    let deployment_verdict = deployment.mode.map(|mode| {
        let requested = source_manifest.as_ref().map_or_else(
            || mode.provider(),
            |m| match m.document_acp {
                DocumentAcp::Local => AcpProvider::Local,
                DocumentAcp::Vera => AcpProvider::Vera,
            },
        );
        admit_deployment_migration(
            mode,
            requested,
            cfg!(feature = "vera"),
            true,
            deployment.deployment_intact,
            deployment.pending_switch,
            deployment.pending_handover,
        )
    });

    let effective_deployment = match deployment_verdict {
        Some(DeploymentMigrationVerdict::RefusePendingRoleSwitch)
        | Some(DeploymentMigrationVerdict::RefuseDeploymentDamaged) => {
            if deployment.home_deployment == HomeDeployment::SharedVera {
                HomeDeployment::SharedVera
            } else {
                HomeDeployment::UnknownOrCorrupt
            }
        }
        _ => deployment.home_deployment,
    };

    let decision = startup_admission(
        status,
        journal_state,
        effective_deployment,
        invocation,
        signer_ready,
    );

    StartupInspection {
        status,
        journal: journal_state,
        deployment,
        decision,
        upgrade_plan,
        source_manifest,
        deployment_verdict,
    }
}

pub fn home_admits_automatic_migration(home: &Path) -> bool {
    let data = crate::local::home::default_data_dir(home);
    let inspection = inspect_startup_admission(&data, InvocationMode::AutomaticOnStart, true);
    inspection.decision.admits_automatic_start()
        && inspection.decision != StartupDecision::OpenDirectly
}

pub fn startup_decision_error(
    data: &Path,
    inspection: &StartupInspection,
) -> Option<StoreMigrationError> {
    match inspection.decision {
        StartupDecision::OpenDirectly
        | StartupDecision::OpenAndFinishMigration
        | StartupDecision::RunAutomaticStagedMigration
        | StartupDecision::RunExplicitStagedMigration
        | StartupDecision::ResumeStagedMigration => None,
        StartupDecision::RefuseSharedVeraUnsupported => {
            let verdict = inspection
                .deployment_verdict
                .unwrap_or(DeploymentMigrationVerdict::RefuseSharedActiveRequiresRePair);
            Some(StoreMigrationError::DeploymentRefused(verdict))
        }
        StartupDecision::RefuseSoloVeraUnsupported => {
            let verdict = inspection
                .deployment_verdict
                .unwrap_or(DeploymentMigrationVerdict::RefuseSoloVeraUnsupported);
            Some(StoreMigrationError::DeploymentRefused(verdict))
        }
        StartupDecision::RefuseMissingUserSigner => {
            Some(StoreMigrationError::OwnerCustodyRefused {
                doc_id: data.display().to_string(),
                verdict: super::CustodyVerdict::RefuseUserCustodyUnavailable,
            })
        }
        StartupDecision::RefuseOlderUnsupported
        | StartupDecision::RefuseNewer
        | StartupDecision::RefuseCorrupt => {
            #[cfg(feature = "embedded-node")]
            if let Err(err) = crate::local::backend_protection::refuse_other_lineage(data) {
                return Some(StoreMigrationError::Backend(err));
            }
            Some(StoreMigrationError::InconsistentPaths {
                data: data.to_path_buf(),
            })
        }
    }
}

/// Evaluates automatic startup admission for `data` without taking a lock or
/// mutating disk. Returns `Ok(true)` when automatic staged migration or crash
/// resume must run before opening the store, `Ok(false)` to open directly.
pub fn admit_startup_store(data: &Path) -> Result<bool> {
    let inspection = inspect_startup_admission(data, InvocationMode::AutomaticOnStart, true);
    match inspection.decision {
        StartupDecision::OpenDirectly | StartupDecision::OpenAndFinishMigration => {
            if !exists_no_symlink(data)? || !data.is_dir() {
                return Err(StoreMigrationError::SourceStoreAbsent {
                    path: data.to_path_buf(),
                });
            }
            #[cfg(feature = "embedded-node")]
            crate::local::backend_protection::refuse_other_lineage(data)?;
            Ok(false)
        }
        StartupDecision::RunAutomaticStagedMigration | StartupDecision::ResumeStagedMigration => {
            Ok(true)
        }
        _ => Err(
            startup_decision_error(data, &inspection).unwrap_or_else(|| {
                StoreMigrationError::InconsistentPaths {
                    data: data.to_path_buf(),
                }
            }),
        ),
    }
}

#[cfg(feature = "http-server")]
pub async fn execute_staged_migration(
    data: &Path,
    lock: &crate::local::home::StoreLock,
    invocation: InvocationMode,
    ctx: &MigrationExecutionContext,
) -> Result<Option<StagedMigrationReport>> {
    verify_store_lock_matches(data, lock)?;
    let inspection = inspect_startup_admission(data, invocation, ctx.user_custody_held);
    match inspection.decision {
        StartupDecision::OpenDirectly | StartupDecision::OpenAndFinishMigration => {
            return Ok(None);
        }
        StartupDecision::RunAutomaticStagedMigration
        | StartupDecision::RunExplicitStagedMigration => {
            if let Some(verdict) = inspection.deployment_verdict {
                if !verdict.admits_local_staged_execution() {
                    return Err(StoreMigrationError::DeploymentRefused(verdict));
                }
            }
            let plan = inspection.upgrade_plan.ok_or_else(|| {
                let (from_lineage, from_contract) = inspection
                    .source_manifest
                    .as_ref()
                    .map_or((0, 0), |m| (m.lineage, m.contract_version));
                StoreMigrationError::NoUpgradePath {
                    from_lineage,
                    from_contract,
                    to_lineage: LINEAGE_VERSION,
                    to_contract: STORE_CONTRACT_VERSION,
                }
            })?;
            begin_staged_migration(
                data,
                plan.from_lineage,
                plan.to_lineage,
                plan.primary_change_kind(),
            )?;
        }
        StartupDecision::ResumeStagedMigration => {}
        _ => {
            return Err(
                startup_decision_error(data, &inspection).unwrap_or_else(|| {
                    StoreMigrationError::InconsistentPaths {
                        data: data.to_path_buf(),
                    }
                }),
            );
        }
    }

    let report = std::sync::Arc::new(std::sync::Mutex::new(None::<StagedMigrationReport>));
    let ctx_ref = ctx;
    let run_result = run_staged_migration::<_, _, StoreMigrationError>(data, |source, stage| {
        let report_slot = std::sync::Arc::clone(&report);
        async move {
            let staged_report = stage_and_verify_rebuild(&source, &stage, ctx_ref).await?;
            if let Ok(mut guard) = report_slot.lock() {
                *guard = Some(staged_report);
            }
            Ok(())
        }
    })
    .await;

    if let Err(error) = run_result {
        if let Ok(Some(journal)) = load_journal(data) {
            if journal.phase == MigrationPhase::Staging
                && !exists_no_symlink(&retired_path(data)).unwrap_or(true)
            {
                let _ = abort_staging_clean(data);
            }
        }
        return Err(error);
    }

    let final_report = report.lock().ok().and_then(|mut guard| guard.take());
    Ok(final_report)
}
