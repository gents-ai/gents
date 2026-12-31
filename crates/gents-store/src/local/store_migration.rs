use serde::{Deserialize, Serialize};

pub mod admission;
pub mod attachments;
pub mod catalog;
pub mod deployment;
mod error;
#[cfg(feature = "http-server")]
pub mod export;
mod fs_ops;
pub mod journal;
pub mod manifest;
pub mod plan;
#[cfg(feature = "http-server")]
pub mod replay;
pub mod verify;

#[cfg(feature = "http-server")]
pub use admission::execute_staged_migration;
pub use admission::{
    admit_startup_store, agreed_home_deployment, home_admits_automatic_migration,
    inspect_startup_admission, inspect_store_disposition, startup_decision_error,
    StartupInspection,
};
pub use attachments::{AttachmentExtractor, ExtractedAttachment};
pub use catalog::{
    backfill_node_key_relations, check_migrated_create, collection_binding, collection_disposition,
    collection_tier, edges_for_collection, field_reference_kind, gated_resource_spec,
    is_import_coord, migrate_household_relation, parent_field_precedes_stage,
    resolve_field_reference, resource_stage, subject_policy_type, AcpRelationDisposition,
    Collection, CollectionBinding, CollectionDisposition, CreateGateVerdict, FieldReferenceKind,
    FieldReferenceResolution, FkEdge, GatedResourceSpec, MigrationStage, ParentField, ReplayPhase,
    FK_EDGES,
};
pub use deployment::{
    admit_deployment_migration, classify_promoted_journal, deployment_mode_of,
    inspect_home_deployment, plan_policy_bundle_rotation, resolve_owner_custody,
    shared_re_pair_admitted, startup_admission, ActorClass, CustodyVerdict,
    DeploymentMigrationVerdict, DeploymentMode, HomeDeployment, InvocationMode, JournalState,
    ObservedDeployment, PendingRoleSwitch, PolicyRotationPlan, StartupDecision, StoreStatus,
    UnreachableOwnerPolicy,
};
pub use error::StoreMigrationError;
pub use journal::{
    abort_staging_clean, begin_staged_migration, compute_source_digest, copy_store_tree,
    copy_store_tree_scratch, export_scratch_path, finish_staged_migration, journal_path,
    load_journal, retired_path, run_staged_migration, spill_file_path, staging_path,
    StagedMigrationJournal,
};
pub use manifest::{
    classify_contract_version, classify_lineage_rel, classify_manifest, inspect_manifest,
    manifest_matches_promoted_journal, manifest_path, read_manifest, read_versioned_manifest,
    write_manifest, write_manifest_async, ContractVersionRel, LegacyStoreManifest, LineageRel,
    ManifestPolicyIds, MarkerAgreement, StorageBackendKind, StoreManifest,
    MIN_SUPPORTED_CONTRACT_VERSION,
};
pub use plan::{
    compose_edges, compose_strategy, find_upgrade_chain, normalize_in_flight_request,
    normalize_request_row, plan_data_transforms, rc9_upgrade_plan, required_signer_of_strategy,
    resolve_upgrade_plan, signer_satisfied, DataTransform, NormalizedRequest, RequestLifecycle,
    UpgradeEdge, UpgradePlan, UpgradeStrategy, RC9_UPGRADE_CATALOG,
};
#[cfg(feature = "http-server")]
pub use replay::{stage_and_verify_rebuild, MigrationExecutionContext, StagedMigrationReport};
pub use verify::{
    evaluate_verification, stage_seal_step, verification_transition, StageSealAction,
    VerificationTransition, VerifyChecks, VerifyOutcome,
};

pub(crate) use admission::{classify_markers, inspect_store_refusal};
pub(crate) use journal::sync_directory;

pub(crate) const MARKER_PREFIX: &str = ".gents-private-backend-v";
pub const LINEAGE_VERSION: u64 = 7;
pub const STORE_MANIFEST_FILE: &str = ".gents-store-manifest.json";
pub const STORE_CONTRACT_VERSION: u32 = 3;
pub const STORAGE_BACKEND_REGOLITH: &str = "regolith";
pub(crate) const MIGRATION_JOURNAL_VERSION: u32 = 1;

pub(crate) type Result<T, E = StoreMigrationError> = std::result::Result<T, E>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lineage {
    Current,
    Older,
    Newer,
    Unmarked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManifestState {
    Absent,
    Matching,
    OlderContract,
    NewerContract,
    CorruptOrMismatched,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenDisposition {
    Open,
    Migrate,
    RefuseOlder,
    RefuseOlderContract,
    RefuseNewer,
    RefuseCorrupt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    NewCollection,
    NewOrdinaryIndex,
    AdditiveNullableField,
    BreakingSchemaChange,
    PolicyIdOrRuleChange,
    DocumentOwnershipOrResourceChange,
    IdentityDerivationChange,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeHandling {
    InPlaceOnBoot,
    StagedMigration,
    Forbidden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationSigner {
    Node,
    User,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeRule {
    pub handling: ChangeHandling,
    pub signer: MigrationSigner,
    pub bumps_lineage: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationPhase {
    Staging,
    Verified,
    Promoted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationAction {
    StageAndTransform,
    RetireSource,
    PromoteStage,
    RecordPromoted,
    VerifyAndFinish,
    Refuse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpProvider {
    Local,
    Vera,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyRegistration {
    None,
    NodeCounter,
    VeraSeed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyTransitionPlan {
    pub policy_registration: PolicyRegistration,
    pub rebind_collections: bool,
    pub re_register_documents: bool,
    pub rebuild_staged_store: bool,
    pub signer: MigrationSigner,
}

pub fn open_disposition(
    lineage: Lineage,
    manifest: ManifestState,
    migratable_from: bool,
    before_lock: bool,
) -> OpenDisposition {
    match (lineage, manifest) {
        (Lineage::Newer, _) | (_, ManifestState::NewerContract) => OpenDisposition::RefuseNewer,
        (_, ManifestState::CorruptOrMismatched) => OpenDisposition::RefuseCorrupt,
        (Lineage::Current, ManifestState::Matching) => OpenDisposition::Open,
        (Lineage::Current, ManifestState::Absent) => OpenDisposition::RefuseOlder,
        (Lineage::Current, ManifestState::OlderContract) => OpenDisposition::RefuseOlderContract,
        (Lineage::Older, ManifestState::OlderContract) => {
            if migratable_from {
                OpenDisposition::Migrate
            } else {
                OpenDisposition::RefuseOlderContract
            }
        }
        (Lineage::Older, ManifestState::Absent) => OpenDisposition::RefuseOlder,
        (Lineage::Older, ManifestState::Matching) => OpenDisposition::RefuseCorrupt,
        (Lineage::Unmarked, ManifestState::Absent | ManifestState::Matching) => {
            if before_lock {
                OpenDisposition::Open
            } else {
                OpenDisposition::RefuseOlder
            }
        }
        (Lineage::Unmarked, ManifestState::OlderContract) => {
            if before_lock && migratable_from {
                OpenDisposition::Migrate
            } else {
                OpenDisposition::RefuseOlderContract
            }
        }
    }
}

pub fn change_rule(kind: ChangeKind) -> ChangeRule {
    match kind {
        ChangeKind::NewCollection | ChangeKind::NewOrdinaryIndex => ChangeRule {
            handling: ChangeHandling::InPlaceOnBoot,
            signer: MigrationSigner::Node,
            bumps_lineage: false,
        },
        ChangeKind::AdditiveNullableField => ChangeRule {
            handling: ChangeHandling::StagedMigration,
            signer: MigrationSigner::Node,
            bumps_lineage: true,
        },
        ChangeKind::BreakingSchemaChange
        | ChangeKind::PolicyIdOrRuleChange
        | ChangeKind::DocumentOwnershipOrResourceChange => ChangeRule {
            handling: ChangeHandling::StagedMigration,
            signer: MigrationSigner::User,
            bumps_lineage: true,
        },
        ChangeKind::IdentityDerivationChange => ChangeRule {
            handling: ChangeHandling::Forbidden,
            signer: MigrationSigner::None,
            bumps_lineage: false,
        },
    }
}

pub fn migration_step(
    phase: MigrationPhase,
    source: bool,
    stage: bool,
    retired: bool,
) -> MigrationAction {
    match (phase, source, stage, retired) {
        (MigrationPhase::Staging, true, _, false) => MigrationAction::StageAndTransform,
        (MigrationPhase::Verified, true, true, false) => MigrationAction::RetireSource,
        (MigrationPhase::Verified, false, true, true) => MigrationAction::PromoteStage,
        (MigrationPhase::Verified, true, false, true) => MigrationAction::RecordPromoted,
        (MigrationPhase::Promoted, true, false, _) => MigrationAction::VerifyAndFinish,
        _ => MigrationAction::Refuse,
    }
}

pub fn may_finish(phase: MigrationPhase, target_accepted: bool) -> bool {
    phase == MigrationPhase::Promoted && target_accepted
}

pub fn policy_transition(
    policy_id_changed: bool,
    resource_changed: bool,
    same_policy_id_rules_changed: bool,
    provider: AcpProvider,
) -> PolicyTransitionPlan {
    let policy_changes = policy_id_changed || same_policy_id_rules_changed;
    let binding_changes = policy_changes || resource_changed;
    if binding_changes {
        let policy_registration = if policy_changes {
            match provider {
                AcpProvider::Local => PolicyRegistration::NodeCounter,
                AcpProvider::Vera => PolicyRegistration::VeraSeed,
            }
        } else {
            PolicyRegistration::None
        };
        PolicyTransitionPlan {
            policy_registration,
            rebind_collections: true,
            re_register_documents: true,
            rebuild_staged_store: true,
            signer: MigrationSigner::User,
        }
    } else {
        PolicyTransitionPlan {
            policy_registration: PolicyRegistration::None,
            rebind_collections: false,
            re_register_documents: false,
            rebuild_staged_store: false,
            signer: MigrationSigner::None,
        }
    }
}

#[cfg(test)]
mod tests;
