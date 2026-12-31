use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{DeploymentMode, PendingRoleSwitch};
use crate::local::document_acp::{self, Deployment, DocumentAcp, SharedDevice, VeraConnection};
use crate::local::store_migration::OpenDisposition;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HomeDeployment {
    Local,
    SoloVera,
    SharedVera,
    UnknownOrCorrupt,
}

impl HomeDeployment {
    pub fn of_deployment_mode(mode: Option<DeploymentMode>) -> Self {
        match mode {
            None => Self::UnknownOrCorrupt,
            Some(DeploymentMode::Local) => Self::Local,
            Some(DeploymentMode::SoloVera) => Self::SoloVera,
            Some(
                DeploymentMode::SharedVeraActive
                | DeploymentMode::SharedVeraBackup
                | DeploymentMode::SharedVeraExternalHost
                | DeploymentMode::SharedVeraExternalFollower
                | DeploymentMode::VeraHomeClient,
            ) => Self::SharedVera,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InvocationMode {
    AutomaticOnStart,
    ExplicitMigrate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreStatus {
    Open,
    Migrate,
    RefuseOlder,
    RefuseOlderContract,
    RefuseNewer,
    RefuseCorrupt,
    Absent,
}

impl From<OpenDisposition> for StoreStatus {
    fn from(value: OpenDisposition) -> Self {
        match value {
            OpenDisposition::Open => Self::Open,
            OpenDisposition::Migrate => Self::Migrate,
            OpenDisposition::RefuseOlder => Self::RefuseOlder,
            OpenDisposition::RefuseOlderContract => Self::RefuseOlderContract,
            OpenDisposition::RefuseNewer => Self::RefuseNewer,
            OpenDisposition::RefuseCorrupt => Self::RefuseCorrupt,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JournalState {
    Absent,
    Staging,
    Verified,
    Promoted,
    StalePromotedPriorHop,
    Corrupt,
}

pub fn classify_promoted_journal(
    matches_target: bool,
    manifest_matches_promoted_journal: bool,
    prior_target_verified: bool,
    valid_hop: bool,
    stage_exists: bool,
) -> JournalState {
    if !valid_hop || stage_exists {
        JournalState::Corrupt
    } else if matches_target {
        JournalState::Promoted
    } else if manifest_matches_promoted_journal && prior_target_verified {
        JournalState::StalePromotedPriorHop
    } else {
        JournalState::Corrupt
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartupDecision {
    OpenDirectly,
    OpenAndFinishMigration,
    ResumeStagedMigration,
    RunAutomaticStagedMigration,
    RunExplicitStagedMigration,
    RefuseSoloVeraUnsupported,
    RefuseMissingUserSigner,
    RefuseSharedVeraUnsupported,
    RefuseNewer,
    RefuseOlderUnsupported,
    RefuseCorrupt,
}

impl StartupDecision {
    pub fn mutates_store(self) -> bool {
        matches!(
            self,
            Self::RunAutomaticStagedMigration
                | Self::RunExplicitStagedMigration
                | Self::ResumeStagedMigration
        )
    }

    pub fn admits_automatic_start(self) -> bool {
        matches!(
            self,
            Self::OpenDirectly
                | Self::OpenAndFinishMigration
                | Self::RunAutomaticStagedMigration
                | Self::ResumeStagedMigration
        )
    }
}

pub fn startup_admission(
    status: StoreStatus,
    journal: JournalState,
    deployment: HomeDeployment,
    invocation: InvocationMode,
    signer_ready: bool,
) -> StartupDecision {
    match status {
        StoreStatus::RefuseNewer => return StartupDecision::RefuseNewer,
        StoreStatus::RefuseCorrupt => return StartupDecision::RefuseCorrupt,
        _ => {}
    }
    match journal {
        JournalState::Corrupt => StartupDecision::RefuseCorrupt,
        JournalState::Promoted => match (deployment, status) {
            (HomeDeployment::UnknownOrCorrupt, _) => StartupDecision::RefuseCorrupt,
            (HomeDeployment::SharedVera, _) => StartupDecision::RefuseSharedVeraUnsupported,
            (HomeDeployment::SoloVera, _) => StartupDecision::RefuseSoloVeraUnsupported,
            (HomeDeployment::Local, StoreStatus::Open) => StartupDecision::OpenAndFinishMigration,
            _ => StartupDecision::RefuseCorrupt,
        },
        JournalState::StalePromotedPriorHop => match (deployment, status) {
            (HomeDeployment::UnknownOrCorrupt, _) => StartupDecision::RefuseCorrupt,
            (HomeDeployment::SharedVera, _) => StartupDecision::RefuseSharedVeraUnsupported,
            (HomeDeployment::SoloVera, _) => StartupDecision::RefuseSoloVeraUnsupported,
            (_, StoreStatus::RefuseOlder | StoreStatus::RefuseOlderContract) => {
                StartupDecision::RefuseOlderUnsupported
            }
            (HomeDeployment::Local, StoreStatus::Migrate) => {
                if !signer_ready {
                    StartupDecision::RefuseMissingUserSigner
                } else {
                    match invocation {
                        InvocationMode::AutomaticOnStart => {
                            StartupDecision::RunAutomaticStagedMigration
                        }
                        InvocationMode::ExplicitMigrate => {
                            StartupDecision::RunExplicitStagedMigration
                        }
                    }
                }
            }
            _ => StartupDecision::RefuseCorrupt,
        },
        JournalState::Verified => match deployment {
            HomeDeployment::UnknownOrCorrupt => StartupDecision::RefuseCorrupt,
            HomeDeployment::SharedVera => StartupDecision::RefuseSharedVeraUnsupported,
            HomeDeployment::SoloVera => StartupDecision::RefuseSoloVeraUnsupported,
            HomeDeployment::Local => StartupDecision::ResumeStagedMigration,
        },
        JournalState::Staging => match deployment {
            HomeDeployment::UnknownOrCorrupt => StartupDecision::RefuseCorrupt,
            HomeDeployment::SharedVera => StartupDecision::RefuseSharedVeraUnsupported,
            HomeDeployment::SoloVera => StartupDecision::RefuseSoloVeraUnsupported,
            HomeDeployment::Local => {
                if signer_ready {
                    StartupDecision::ResumeStagedMigration
                } else {
                    StartupDecision::RefuseMissingUserSigner
                }
            }
        },
        JournalState::Absent => match (deployment, status) {
            (HomeDeployment::UnknownOrCorrupt, _) => StartupDecision::RefuseCorrupt,
            (_, StoreStatus::Open) => StartupDecision::OpenDirectly,
            (_, StoreStatus::Absent) => StartupDecision::RefuseCorrupt,
            (_, StoreStatus::RefuseOlder | StoreStatus::RefuseOlderContract) => {
                StartupDecision::RefuseOlderUnsupported
            }
            (_, StoreStatus::RefuseNewer) => StartupDecision::RefuseNewer,
            (_, StoreStatus::RefuseCorrupt) => StartupDecision::RefuseCorrupt,
            (HomeDeployment::SharedVera, StoreStatus::Migrate) => {
                StartupDecision::RefuseSharedVeraUnsupported
            }
            (HomeDeployment::SoloVera, StoreStatus::Migrate) => {
                StartupDecision::RefuseSoloVeraUnsupported
            }
            (HomeDeployment::Local, StoreStatus::Migrate) => {
                if !signer_ready {
                    StartupDecision::RefuseMissingUserSigner
                } else {
                    match invocation {
                        InvocationMode::AutomaticOnStart => {
                            StartupDecision::RunAutomaticStagedMigration
                        }
                        InvocationMode::ExplicitMigrate => {
                            StartupDecision::RunExplicitStagedMigration
                        }
                    }
                }
            }
        },
    }
}

#[derive(Debug, Clone)]
pub struct ObservedDeployment {
    pub home_deployment: HomeDeployment,
    pub mode: Option<DeploymentMode>,
    pub pending_switch: PendingRoleSwitch,
    pub pending_handover: bool,
    pub deployment_intact: bool,
    pub recorded: Option<Deployment>,
}

pub fn inspect_home_deployment(
    data: &Path,
    manifest_acp: Option<DocumentAcp>,
) -> ObservedDeployment {
    let deployment_record = document_acp::recorded_deployment(data);
    match (manifest_acp, deployment_record) {
        (Some(DocumentAcp::Local), Ok(None)) | (None, Ok(None)) => ObservedDeployment {
            home_deployment: HomeDeployment::Local,
            mode: Some(DeploymentMode::Local),
            pending_switch: PendingRoleSwitch::None,
            pending_handover: false,
            deployment_intact: true,
            recorded: None,
        },
        (Some(DocumentAcp::Vera) | None, Ok(Some(dep))) => {
            let mode = deployment_mode_of(&dep);
            let pending_switch = PendingRoleSwitch::from_recorded(dep.pending.as_ref());
            let pending_handover = dep.pending_handover.is_some();
            ObservedDeployment {
                home_deployment: HomeDeployment::of_deployment_mode(Some(mode)),
                mode: Some(mode),
                pending_switch,
                pending_handover,
                deployment_intact: true,
                recorded: Some(dep),
            }
        }
        (Some(DocumentAcp::Local), Ok(Some(_)) | Err(_))
        | (Some(DocumentAcp::Vera), Ok(None) | Err(_))
        | (None, Err(_)) => ObservedDeployment {
            home_deployment: HomeDeployment::UnknownOrCorrupt,
            mode: None,
            pending_switch: PendingRoleSwitch::None,
            pending_handover: false,
            deployment_intact: false,
            recorded: None,
        },
    }
}

pub fn deployment_mode_of(deployment: &Deployment) -> DeploymentMode {
    match &deployment.connection {
        VeraConnection::Solo { .. } => DeploymentMode::SoloVera,
        VeraConnection::Client { .. } => DeploymentMode::VeraHomeClient,
        VeraConnection::Shared { device, .. } => match device {
            SharedDevice::Active => DeploymentMode::SharedVeraActive,
            SharedDevice::Backup { .. } => DeploymentMode::SharedVeraBackup,
            SharedDevice::ExternalHost { .. } => DeploymentMode::SharedVeraExternalHost,
            SharedDevice::ExternalFollower { .. } => DeploymentMode::SharedVeraExternalFollower,
        },
    }
}
