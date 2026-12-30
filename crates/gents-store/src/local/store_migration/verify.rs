use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{MigrationPhase, Result, StoreMigrationError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifyOutcome {
    Passed,
    FailedDocCountParity,
    FailedIdentityDidParity,
    FailedAcpReadProbe,
    FailedAcpWriteProbe,
    FailedSchemaCompatibility,
    FailedManifestWrite,
    FailedProvenanceHmac,
}

pub fn evaluate_verification(
    doc_count_parity: bool,
    identity_did_parity: bool,
    acp_read_probe: bool,
    acp_write_probe: bool,
    schema_compatible: bool,
    manifest_written: bool,
    provenance_hmac_written: bool,
) -> VerifyOutcome {
    if !doc_count_parity {
        VerifyOutcome::FailedDocCountParity
    } else if !identity_did_parity {
        VerifyOutcome::FailedIdentityDidParity
    } else if !acp_read_probe {
        VerifyOutcome::FailedAcpReadProbe
    } else if !acp_write_probe {
        VerifyOutcome::FailedAcpWriteProbe
    } else if !schema_compatible {
        VerifyOutcome::FailedSchemaCompatibility
    } else if !manifest_written {
        VerifyOutcome::FailedManifestWrite
    } else if !provenance_hmac_written {
        VerifyOutcome::FailedProvenanceHmac
    } else {
        VerifyOutcome::Passed
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageSealAction {
    WriteDeploymentRecord,
    WriteCompatibilityStamp,
    WriteManifest,
    WriteProvenanceHmac,
    Sealed,
    Refuse,
}

pub fn stage_seal_step(
    needs_deployment_record: bool,
    deployment_written: bool,
    compat_written: bool,
    manifest_written: bool,
    provenance_written: bool,
) -> StageSealAction {
    let dep_ok = !needs_deployment_record || deployment_written;
    if provenance_written {
        if dep_ok && compat_written && manifest_written {
            StageSealAction::Sealed
        } else {
            StageSealAction::Refuse
        }
    } else if manifest_written {
        if dep_ok && compat_written {
            StageSealAction::WriteProvenanceHmac
        } else {
            StageSealAction::Refuse
        }
    } else if compat_written {
        if dep_ok {
            StageSealAction::WriteManifest
        } else {
            StageSealAction::Refuse
        }
    } else if !dep_ok {
        StageSealAction::WriteDeploymentRecord
    } else {
        StageSealAction::WriteCompatibilityStamp
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationTransition {
    AdvanceToVerified,
    AbortKeepSource,
    Refuse,
}

pub fn verification_transition(
    phase: MigrationPhase,
    outcome: VerifyOutcome,
) -> VerificationTransition {
    match (phase, outcome) {
        (MigrationPhase::Staging, VerifyOutcome::Passed) => {
            VerificationTransition::AdvanceToVerified
        }
        (MigrationPhase::Staging, _) => VerificationTransition::AbortKeepSource,
        _ => VerificationTransition::Refuse,
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VerifyChecks {
    pub doc_count_parity: bool,
    pub identity_did_parity: bool,
    pub acp_read_probe: bool,
    pub acp_write_probe: bool,
    pub schema_compatible: bool,
    pub manifest_written: bool,
    pub provenance_hmac_written: bool,
}

impl VerifyChecks {
    pub fn pre_seal_passed(self) -> bool {
        self.doc_count_parity
            && self.identity_did_parity
            && self.acp_read_probe
            && self.acp_write_probe
            && self.schema_compatible
    }

    pub fn outcome(self) -> VerifyOutcome {
        evaluate_verification(
            self.doc_count_parity,
            self.identity_did_parity,
            self.acp_read_probe,
            self.acp_write_probe,
            self.schema_compatible,
            self.manifest_written,
            self.provenance_hmac_written,
        )
    }
}

/// Writes the provenance HMAC marker strictly last so an interrupted stage
/// never appears verified.
#[cfg(feature = "http-server")]
pub async fn seal_stage_in_order(
    stage: &Path,
    key: &crate::local::store_key::StoreKey,
    target_ids: &'static gents_protocol::schemas::HomePolicyIds,
    manifest: &super::StoreManifest,
    deployment: Option<&crate::local::document_acp::Deployment>,
    checks: &mut VerifyChecks,
) -> Result<()> {
    let needs_dep = deployment.is_some();
    let mut dep_written = false;
    let mut compat_written = false;
    let mut manifest_written = false;
    let mut provenance_written = false;
    loop {
        match stage_seal_step(
            needs_dep,
            dep_written,
            compat_written,
            manifest_written,
            provenance_written,
        ) {
            StageSealAction::WriteDeploymentRecord => {
                if let Some(dep) = deployment.cloned() {
                    let dir = stage.to_path_buf();
                    nuclei::task::spawn_blocking(move || {
                        crate::local::document_acp::record(&dir, &dep)
                    })
                    .join()
                    .await
                    .map_err(|error| StoreMigrationError::Join(error.to_string()))?
                    .map_err(|error| StoreMigrationError::SealStage(error.to_string()))?;
                }
                dep_written = true;
            }
            StageSealAction::WriteCompatibilityStamp => {
                let dir = stage.to_path_buf();
                let ids = target_ids;
                nuclei::task::spawn_blocking(move || {
                    crate::local::store_compat::record_compatible(&dir, ids)
                })
                .join()
                .await
                .map_err(|error| StoreMigrationError::Join(error.to_string()))??;
                compat_written = true;
            }
            StageSealAction::WriteManifest => {
                let dir = stage.to_path_buf();
                let manifest_owned = manifest.clone();
                let verified_manifest = nuclei::task::spawn_blocking(move || -> Result<bool> {
                    super::write_manifest(&dir, &manifest_owned)?;
                    Ok(super::read_manifest(&dir)?.as_ref() == Some(&manifest_owned))
                })
                .join()
                .await
                .map_err(|error| StoreMigrationError::Join(error.to_string()))??;
                manifest_written = verified_manifest;
                checks.manifest_written = verified_manifest;
                if !verified_manifest {
                    return Err(StoreMigrationError::SealStage(
                        "manifest readback verification failed".to_owned(),
                    ));
                }
            }
            StageSealAction::WriteProvenanceHmac => {
                crate::local::backend_protection::write_provenance_marker_for_lineage(
                    stage,
                    key,
                    manifest.lineage,
                    storage::backends::DurabilityMode::Immediate,
                )
                .await?;
                let verified_hmac =
                    crate::local::backend_protection::verify_provenance_marker_for_lineage(
                        stage,
                        key,
                        manifest.lineage,
                    )
                    .await
                    .is_ok();
                provenance_written = verified_hmac;
                checks.provenance_hmac_written = verified_hmac;
                if !verified_hmac {
                    return Err(StoreMigrationError::SealStage(
                        "provenance HMAC readback verification failed".to_owned(),
                    ));
                }
            }
            StageSealAction::Sealed => return Ok(()),
            StageSealAction::Refuse => {
                return Err(StoreMigrationError::SealStage(
                    "stage seal order invariant violated".to_owned(),
                ));
            }
        }
    }
}
