use std::collections::BTreeMap;
use std::error::Error;

use serde::{Deserialize, Serialize};

use super::NextCall;

pub mod hosted;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataOperation {
    Query,
    Create,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DataCall {
    pub coordinate: String,
    pub digest: String,
    pub page_id: String,
    pub surface: String,
    pub tool: String,
    pub operation: DataOperation,
    #[serde(default)]
    pub args: serde_json::Map<String, serde_json::Value>,
}

/// Lean `Pack.Operations.Actor`: who signs a pack operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PackActor {
    User,
    Agent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PackOperation {
    Install,
    Update,
    Remove,
    Wire,
}

impl PackOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Update => "update",
            Self::Remove => "remove",
            Self::Wire => "wire",
        }
    }

    pub fn for_verb(verb: &str) -> Option<Self> {
        [Self::Install, Self::Update, Self::Remove, Self::Wire]
            .into_iter()
            .find(|operation| operation.as_str() == verb)
    }
}

/// Lean `Pack.Operations.Edited`: what a change does with documents edited
/// since the pack was installed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub enum EditedDocuments {
    #[default]
    Refuse,
    Overwrite,
    Keep,
}

impl EditedDocuments {
    /// The decision a caller names. Absent is `Refuse`.
    pub fn decision(word: Option<&str>) -> Result<Self, PackOperationError> {
        match word {
            None => Ok(Self::Refuse),
            Some("overwrite") => Ok(Self::Overwrite),
            Some("keep") => Ok(Self::Keep),
            Some(other) => Err(PackOperationError::EditedWord(other.to_owned())),
        }
    }

    /// The decision of a caller's overwrite and keep switches. A caller
    /// refuses both together before it asks; overwrite wins here.
    pub fn of_switches(overwrite: bool, keep: bool) -> Self {
        match (overwrite, keep) {
            (true, _) => Self::Overwrite,
            (false, true) => Self::Keep,
            (false, false) => Self::Refuse,
        }
    }
}

/// Lean `Pack.Operations.Digest`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DigestExpectation {
    Absent,
    Matching,
    Differing,
}

impl DigestExpectation {
    pub fn of(expected: Option<&str>, resolved: &str) -> Self {
        match expected {
            None => Self::Absent,
            Some(expected) if expected == resolved => Self::Matching,
            Some(_) => Self::Differing,
        }
    }
}

/// Lean `Pack.Operations.DigestAdmission`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DigestAdmission {
    Admitted,
    PreviewRequired,
    Changed,
}

/// Lean `Pack.Operations.EditedAdmission`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditedAdmission {
    Admitted,
    DecisionRequired,
}

/// Lean `Pack.Operations.VariableSource`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VariableSource {
    Scoped,
    Shared,
    Environment,
    Unset,
}

/// Lean `Pack.Operations.Planner`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Planner {
    Installer,
    HostedRuntime,
}

/// Lean `Pack.Operations.PlanEnvironment`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanEnvironment {
    Own,
    Sent,
}

/// Lean `Pack.Operations.RootReader`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RootReader {
    NotNeeded,
    Published,
    Unpublished,
}

/// Lean `Pack.Operations.ReaderAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReaderAction {
    None,
    Grant,
    ReportGrantStep,
    ReportPublishStep,
}

/// Lean `Pack.Operations.PackOrigin`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PackOrigin {
    Release,
    Other,
}

/// Lean `Pack.Operations.PrivilegedToolsAdmission`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrivilegedToolsAdmission {
    Admitted,
    ConsentRequired,
}

/// The install variables a caller supplies: `NAME=VALUE` for every pack of
/// the install, `NAMESPACE/PACK:NAME=VALUE` for that pack alone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackVariables {
    pub shared: BTreeMap<String, String>,
    pub scoped: BTreeMap<String, BTreeMap<String, String>>,
}

impl PackVariables {
    pub fn is_empty(&self) -> bool {
        self.shared.is_empty() && self.scoped.is_empty()
    }

    pub fn len(&self) -> usize {
        self.shared.len() + self.scoped.values().map(BTreeMap::len).sum::<usize>()
    }
}

/// One requested install, update or inspection of a pack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackChangeInput {
    pub package: String,
    pub variables: PackVariables,
    /// Declared inference slot to profile ID.
    pub inference_slots: BTreeMap<String, String>,
    pub expected_digest: Option<String>,
}

impl PackChangeInput {
    pub fn of(package: &str) -> Self {
        Self {
            package: package.to_owned(),
            variables: PackVariables::default(),
            inference_slots: BTreeMap::new(),
            expected_digest: None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PackOperationError {
    #[error("pack name must not be blank")]
    PackageBlank,
    #[error("pack {} writes the artifact a preview pinned, and this call names no digest; nothing was written. Preview it, then repeat the call with the digest the preview returns", .0.as_str())]
    PreviewRequired(PackOperation),
    #[error("the pack's digest is {resolved}, not the expected {expected}; nothing was written; preview again, then repeat the call with what it reports")]
    DigestChanged { expected: String, resolved: String },
    #[error(
        "nothing was changed: {} of {coordinate} {} edited since it was installed. Overwrite {}; keep {}",
        .documents.join(", "),
        if .documents.len() == 1 { "was" } else { "were" },
        if *.removal { "deletes them with the rest of the pack" } else { "replaces them with the pack's versions and the live edits are lost" },
        if *.removal { "leaves them on the node and removes the rest of the pack" } else { "leaves them as edited and installs the rest of the pack" }
    )]
    EditedUndecided {
        coordinate: String,
        documents: Vec<String>,
        removal: bool,
    },
    #[error("the edited decision is \"overwrite\" or \"keep\", not {0:?}; a preview says what each does")]
    EditedWord(String),
    #[error("install variable {0:?} must be NAME=VALUE, or NAMESPACE/PACK:NAME=VALUE for one pack of the install")]
    VariableMalformed(String),
    #[error("invalid or protected install variable name {0:?}; a name is upper-case letters, digits and underscores, at most 128 bytes")]
    VariableName(String),
    #[error("inference variable {0:?} is unsupported; bind declared inference slots to profile IDs instead")]
    VariableInference(String),
    #[error("install variable {0:?} is larger than 4096 bytes")]
    VariableTooLarge(String),
    #[error("install variable {0:?} was provided more than once")]
    VariableDuplicate(String),
    #[error("install variables exceed the 32-entry limit")]
    TooManyVariables,
    #[error("inference slot bindings exceed the 32-entry limit")]
    TooManySlots,
    #[error("invalid inference slot binding {0:?}; expected NAME=PROFILE_ID with neither blank")]
    SlotMalformed(String),
    #[error("inference slot {0:?} was bound more than once")]
    SlotDuplicate(String),
    /// Another owner's failure (the pack engine, the registry, the store),
    /// unchanged.
    #[error(transparent)]
    Passthrough(crate::error_chain::PassedThrough),
}

impl PackOperationError {
    /// The call that lets the caller correct this failure of `operation`.
    pub fn recovery(&self, operation: PackOperation) -> NextCall {
        match self {
            Self::PreviewRequired(_)
            | Self::DigestChanged { .. }
            | Self::EditedUndecided { .. } => NextCall::Preview {
                resource: "pack",
                verb: operation.as_str(),
            },
            Self::PackageBlank => NextCall::List { resource: "pack" },
            Self::EditedWord(_)
            | Self::VariableMalformed(_)
            | Self::VariableName(_)
            | Self::VariableInference(_)
            | Self::VariableTooLarge(_)
            | Self::VariableDuplicate(_)
            | Self::TooManyVariables
            | Self::TooManySlots
            | Self::SlotMalformed(_)
            | Self::SlotDuplicate(_)
            | Self::Passthrough(_) => NextCall::VerbHelp {
                resource: "pack",
                verb: operation.as_str(),
            },
        }
    }

    /// The other owner's failure a `Passthrough` carries. `source()` skips it.
    pub fn passthrough(&self) -> Option<&(dyn Error + Send + Sync + 'static)> {
        match self {
            Self::Passthrough(error) => Some(error.get()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{value:?} is not an access; use read or read_write")]
pub struct InvalidBindAccess {
    pub value: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum BindAccess {
    #[default]
    Read,
    ReadWrite,
}

impl BindAccess {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::ReadWrite => "read_write",
        }
    }

    pub fn is_read(&self) -> bool {
        *self == Self::Read
    }
}

impl std::str::FromStr for BindAccess {
    type Err = InvalidBindAccess;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "read" => Ok(Self::Read),
            "read_write" => Ok(Self::ReadWrite),
            other => Err(InvalidBindAccess {
                value: other.to_owned(),
            }),
        }
    }
}

/// Portable description of how an operator obtained a pack archive.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PackSource {
    Local {
        file_name: Option<String>,
    },
    Installed,
    Store,
    Registry {
        namespace: String,
        name: String,
        version: String,
        artifact_digest: String,
    },
    /// A build of a source workspace, published by the install attempt its
    /// Node's install receipt names. The attempt is named before the
    /// publication and committed with it, so the receipt is written from this
    /// record (Lean `SourceInstall.Target`).
    Workspace {
        workspace: String,
        build_receipt: String,
        attempt: String,
    },
}

impl PackSource {
    /// Retain only the final path component, which is portable between nodes.
    pub fn local(path: &std::path::Path) -> Self {
        Self::Local {
            file_name: path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned()),
        }
    }

    /// The serialized `kind` tag, which the model-facing installer reports
    /// as a pack's source.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Local { .. } => "local",
            Self::Installed => "installed",
            Self::Store => "store",
            Self::Registry { .. } => "registry",
            Self::Workspace { .. } => "workspace",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledPack {
    pub coordinate: String,
    pub version: String,
    pub digest: String,
    pub source: Option<PackSource>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct ModelBinding {
    pub node_did: String,
    pub profile_id: String,
}

/// What an install refusal asks of the person in the install review.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum PackInstallRefusalClass {
    DocumentsEdited,
    AuthorityRequired,
    DigestChanged,
}

/// A typed install refusal, with the sentence the install review shows.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct PackInstallRefusal {
    pub class: PackInstallRefusalClass,
    pub coordinate: Option<String>,
    pub named: Vec<String>,
    pub unnamed: usize,
    pub sentence: String,
}
