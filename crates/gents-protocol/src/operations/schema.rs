use serde::{Deserialize, Serialize};

use super::NextCall;

/// Lean `SchemaInstall.Live`: a declared collection against the node's live
/// collection of that name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveCollection {
    Missing,
    Exact,
    Extra,
    Pending,
    Conflicting,
}

/// Lean `SchemaInstall.Decision`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SchemaInstallDecision {
    Publish,
    Satisfied,
    AwaitsFields,
    FieldsPending,
    Mismatch,
}

impl SchemaInstallDecision {
    /// The call that lets the caller correct a refused install.
    pub fn recovery(self) -> Option<NextCall> {
        match self {
            Self::FieldsPending => Some(NextCall::VerbHelp {
                resource: "collection",
                verb: "update",
            }),
            Self::Mismatch => Some(NextCall::Inspect {
                resource: "collection",
            }),
            Self::Publish | Self::Satisfied | Self::AwaitsFields => None,
        }
    }
}

/// Lean `SchemaInstall.ConstraintMismatch`: which collection-level constraint
/// differs between a requested schema and the live collection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SchemaConstraintMismatch {
    Policy,
    Indexes,
    Branchable,
    EmbeddedOnly,
}

/// Lean `SchemaInstall.MismatchKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SchemaMismatchKind {
    Field,
    Policy,
    Indexes,
    Branchable,
    EmbeddedOnly,
}

/// Lean `SchemaInstall.InstallRefusalGuidance`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallRefusalGuidance {
    UseCollectionUpdate,
    RecreateOrRenamePolicy,
    RecreateOrRenameIndexes,
    RecreateOrRenameBranchable,
    RecreateOrRenameEmbeddedOnly,
    InspectFieldMismatch,
}

/// Lean `SchemaInstall.classifyConstraintMismatch`.
pub fn classify_constraint_mismatch(
    policy_matches: bool,
    indexes_match: bool,
    branchable_matches: bool,
    embedded_only_matches: bool,
) -> Option<SchemaConstraintMismatch> {
    if !policy_matches {
        Some(SchemaConstraintMismatch::Policy)
    } else if !indexes_match {
        Some(SchemaConstraintMismatch::Indexes)
    } else if !branchable_matches {
        Some(SchemaConstraintMismatch::Branchable)
    } else if !embedded_only_matches {
        Some(SchemaConstraintMismatch::EmbeddedOnly)
    } else {
        None
    }
}

/// Lean `SchemaInstall.constraintMismatchPatchable`.
pub fn constraint_mismatch_patchable(_mismatch: SchemaConstraintMismatch) -> bool {
    false
}

/// Lean `SchemaInstall.mismatchGuidance`.
pub fn mismatch_guidance(kind: SchemaMismatchKind) -> InstallRefusalGuidance {
    match kind {
        SchemaMismatchKind::Policy => InstallRefusalGuidance::RecreateOrRenamePolicy,
        SchemaMismatchKind::Indexes => InstallRefusalGuidance::RecreateOrRenameIndexes,
        SchemaMismatchKind::Branchable => InstallRefusalGuidance::RecreateOrRenameBranchable,
        SchemaMismatchKind::EmbeddedOnly => InstallRefusalGuidance::RecreateOrRenameEmbeddedOnly,
        SchemaMismatchKind::Field => InstallRefusalGuidance::InspectFieldMismatch,
    }
}
