use serde::{Deserialize, Serialize};

use super::{AcpProvider, MigrationSigner, PolicyRegistration};
use crate::local::document_acp::PendingSwitch;

mod custody;
mod startup;

pub use custody::{resolve_owner_custody, ActorClass, CustodyVerdict, UnreachableOwnerPolicy};
pub use startup::{
    classify_promoted_journal, deployment_mode_of, inspect_home_deployment, startup_admission,
    HomeDeployment, InvocationMode, JournalState, ObservedDeployment, StartupDecision, StoreStatus,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeploymentMode {
    Local,
    SoloVera,
    SharedVeraActive,
    SharedVeraBackup,
    SharedVeraExternalHost,
    SharedVeraExternalFollower,
    VeraHomeClient,
}

impl DeploymentMode {
    pub fn provider(self) -> AcpProvider {
        match self {
            Self::Local => AcpProvider::Local,
            Self::SoloVera
            | Self::SharedVeraActive
            | Self::SharedVeraBackup
            | Self::SharedVeraExternalHost
            | Self::SharedVeraExternalFollower
            | Self::VeraHomeClient => AcpProvider::Vera,
        }
    }

    pub fn is_shared(self) -> bool {
        !matches!(self, Self::Local | Self::SoloVera | Self::VeraHomeClient)
    }

    pub fn is_external(self) -> bool {
        matches!(
            self,
            Self::SharedVeraExternalHost | Self::SharedVeraExternalFollower | Self::VeraHomeClient
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingRoleSwitch {
    None,
    ToActive,
    ToBackup,
}

impl PendingRoleSwitch {
    pub fn from_recorded(pending: Option<&PendingSwitch>) -> Self {
        match pending {
            None => Self::None,
            Some(PendingSwitch::Active) => Self::ToActive,
            Some(PendingSwitch::Backup { .. }) => Self::ToBackup,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeploymentMigrationVerdict {
    AdmitLocal,
    RefuseSoloVeraUnsupported,
    RefuseProviderSwitch,
    RefuseVeraUnavailable,
    RefuseNodeKeyCannotSign,
    RefuseDeploymentDamaged,
    RefusePendingRoleSwitch,
    RefuseSharedActiveRequiresRePair,
    RefuseSharedBackupRequiresRePair,
    RefuseExternalClusterGoverned,
}

impl DeploymentMigrationVerdict {
    pub fn admits_local_staged_execution(self) -> bool {
        matches!(self, Self::AdmitLocal)
    }

    pub fn requires_re_pair(self) -> bool {
        matches!(
            self,
            Self::RefuseSharedActiveRequiresRePair | Self::RefuseSharedBackupRequiresRePair
        )
    }
}

pub fn admit_deployment_migration(
    mode: DeploymentMode,
    requested_provider: AcpProvider,
    vera_available: bool,
    node_key_signs: bool,
    deployment_intact: bool,
    pending_switch: PendingRoleSwitch,
    pending_handover: bool,
) -> DeploymentMigrationVerdict {
    if requested_provider != mode.provider() {
        return DeploymentMigrationVerdict::RefuseProviderSwitch;
    }
    if pending_switch != PendingRoleSwitch::None || pending_handover {
        return DeploymentMigrationVerdict::RefusePendingRoleSwitch;
    }
    match mode {
        DeploymentMode::Local => DeploymentMigrationVerdict::AdmitLocal,
        DeploymentMode::SoloVera => {
            if !vera_available {
                DeploymentMigrationVerdict::RefuseVeraUnavailable
            } else if !node_key_signs {
                DeploymentMigrationVerdict::RefuseNodeKeyCannotSign
            } else if !deployment_intact {
                DeploymentMigrationVerdict::RefuseDeploymentDamaged
            } else {
                DeploymentMigrationVerdict::RefuseSoloVeraUnsupported
            }
        }
        DeploymentMode::SharedVeraActive => {
            if !vera_available {
                DeploymentMigrationVerdict::RefuseVeraUnavailable
            } else if !node_key_signs {
                DeploymentMigrationVerdict::RefuseNodeKeyCannotSign
            } else if !deployment_intact {
                DeploymentMigrationVerdict::RefuseDeploymentDamaged
            } else {
                DeploymentMigrationVerdict::RefuseSharedActiveRequiresRePair
            }
        }
        DeploymentMode::SharedVeraBackup => {
            if !vera_available {
                DeploymentMigrationVerdict::RefuseVeraUnavailable
            } else if !node_key_signs {
                DeploymentMigrationVerdict::RefuseNodeKeyCannotSign
            } else if !deployment_intact {
                DeploymentMigrationVerdict::RefuseDeploymentDamaged
            } else {
                DeploymentMigrationVerdict::RefuseSharedBackupRequiresRePair
            }
        }
        DeploymentMode::SharedVeraExternalHost
        | DeploymentMode::SharedVeraExternalFollower
        | DeploymentMode::VeraHomeClient => {
            DeploymentMigrationVerdict::RefuseExternalClusterGoverned
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyRotationPlan {
    pub provider: AcpProvider,
    pub registration: PolicyRegistration,
    pub rotates_household: bool,
    pub rotates_client_journal: bool,
    pub rotates_tool_file_change: bool,
    pub drops_legacy_mailbox: bool,
    pub binds_transport_v2: bool,
    pub rebuilds_staged_store: bool,
    pub re_registers_documents: bool,
    pub signer: MigrationSigner,
}

pub fn plan_policy_bundle_rotation(
    provider: AcpProvider,
    household_changed: bool,
    client_journal_changed: bool,
    tool_file_change_changed: bool,
    resource_binding_changed: bool,
    drops_legacy_mailbox: bool,
    uses_transport_v2: bool,
) -> PolicyRotationPlan {
    let transport_v2 = match provider {
        AcpProvider::Local => false,
        AcpProvider::Vera => uses_transport_v2,
    };
    let any_policy_change = household_changed
        || client_journal_changed
        || tool_file_change_changed
        || drops_legacy_mailbox
        || transport_v2;
    let any_binding_change = any_policy_change || resource_binding_changed;
    if any_binding_change {
        let registration = if any_policy_change {
            match provider {
                AcpProvider::Local => PolicyRegistration::NodeCounter,
                AcpProvider::Vera => PolicyRegistration::VeraSeed,
            }
        } else {
            PolicyRegistration::None
        };
        PolicyRotationPlan {
            provider,
            registration,
            rotates_household: any_policy_change,
            rotates_client_journal: any_policy_change,
            rotates_tool_file_change: any_policy_change,
            drops_legacy_mailbox,
            binds_transport_v2: transport_v2,
            rebuilds_staged_store: true,
            re_registers_documents: true,
            signer: MigrationSigner::User,
        }
    } else {
        PolicyRotationPlan {
            provider,
            registration: PolicyRegistration::None,
            rotates_household: false,
            rotates_client_journal: false,
            rotates_tool_file_change: false,
            drops_legacy_mailbox: false,
            binds_transport_v2: false,
            rebuilds_staged_store: false,
            re_registers_documents: false,
            signer: MigrationSigner::None,
        }
    }
}

pub fn shared_re_pair_admitted(
    mode: DeploymentMode,
    prior_epoch: u64,
    next_epoch: u64,
    account_approved: bool,
    pending_switch: PendingRoleSwitch,
    pending_handover: bool,
) -> bool {
    matches!(
        mode,
        DeploymentMode::SharedVeraActive | DeploymentMode::SharedVeraBackup
    ) && account_approved
        && pending_switch == PendingRoleSwitch::None
        && !pending_handover
        && prior_epoch < next_epoch
}
