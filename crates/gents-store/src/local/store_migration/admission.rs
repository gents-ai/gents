use std::fs;
use std::path::Path;

use crate::local::document_acp::DocumentAcp;

use super::deployment::{
    admit_deployment_migration, classify_promoted_journal, inspect_home_deployment,
    startup_admission, DeploymentMigrationVerdict, HomeDeployment, InvocationMode, JournalState,
    ObservedDeployment, PendingRoleSwitch, StartupDecision, StoreStatus,
};
use super::journal::{exists_no_symlink, load_journal, retired_path, staging_path};
use super::manifest::{inspect_manifest, read_versioned_manifest, LegacyStoreManifest};
use super::plan::{rc9_upgrade_plan, UpgradePlan};
#[cfg(feature = "http-server")]
pub use super::replay::execute_staged_migration;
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
    let data_exists = exists_no_symlink(data).unwrap_or(false) && data.is_dir();
    let stage_exists = exists_no_symlink(&staging_path(data)).unwrap_or(false);
    let is_verified_journal = matches!(
        &journal_res,
        Ok(Some(j)) if j.phase == MigrationPhase::Verified
    );
    let probe_dir = if data_exists {
        Some(data.to_path_buf())
    } else if is_verified_journal && stage_exists {
        Some(staging_path(data))
    } else if exists_no_symlink(&retired_path(data)).unwrap_or(false) {
        Some(retired_path(data))
    } else {
        None
    };

    let source_manifest = probe_dir
        .as_deref()
        .and_then(|dir| read_versioned_manifest(dir).ok().flatten());

    let journal_state = match &journal_res {
        Ok(None) => JournalState::Absent,
        Ok(Some(j)) => match j.phase {
            MigrationPhase::Staging => JournalState::Staging,
            MigrationPhase::Verified => JournalState::Verified,
            MigrationPhase::Promoted => {
                let matches_target = j.to_lineage == LINEAGE_VERSION;
                let manifest_matches_promoted = source_manifest.as_ref().is_some_and(|m| {
                    m.lineage == j.to_lineage
                        && m.lineage < LINEAGE_VERSION
                        && m.migrated_from.is_none_or(|from| from == j.from_lineage)
                });
                let prior_target_verified = data_exists
                    && data.join("MANIFEST").is_file()
                    && exists_no_symlink(&data.join(format!("{MARKER_PREFIX}{}", j.to_lineage)))
                        .unwrap_or(false);
                classify_promoted_journal(
                    matches_target,
                    manifest_matches_promoted,
                    prior_target_verified,
                    j.from_lineage < j.to_lineage,
                    stage_exists,
                )
            }
        },
        Err(_) => JournalState::Corrupt,
    };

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

fn deployment_agreement(data: &Path, observed: &ObservedDeployment) -> Result<()> {
    crate::local::document_acp::recorded_deployment(data)?;
    if observed.home_deployment == HomeDeployment::UnknownOrCorrupt {
        return Err(StoreMigrationError::UnsupportedDeployment {
            reason: "deployment metadata is missing or inconsistent with manifest".to_owned(),
        });
    }
    Ok(())
}

/// The deployment of the store at `data`, refused when its manifest and its
/// deployment record do not name one provider. Reads only; a refusal leaves
/// the home untouched.
pub fn agreed_home_deployment(data: &Path) -> Result<ObservedDeployment> {
    let manifest = read_versioned_manifest(data)?;
    let observed = inspect_home_deployment(data, manifest.map(|manifest| manifest.document_acp));
    deployment_agreement(data, &observed)?;
    Ok(observed)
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
                collection: "Store".to_owned(),
                doc_id: data.display().to_string(),
                owner_did: String::new(),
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
            if let Err(error) = deployment_agreement(data, &inspection.deployment) {
                return Some(error);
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
