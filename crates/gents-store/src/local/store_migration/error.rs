use std::path::PathBuf;

use super::deployment::{CustodyVerdict, DeploymentMigrationVerdict};
use super::verify::VerifyOutcome;
use super::ChangeKind;

#[derive(Debug, thiserror::Error)]
pub enum StoreMigrationError {
    #[error("inspecting {}", path.display())]
    Inspect {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("reading store manifest {}", path.display())]
    ReadManifest {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("parsing store manifest {}", path.display())]
    InvalidManifest {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("unsupported store manifest contract version {contract_version} at {}", path.display())]
    UnsupportedManifestContract {
        path: PathBuf,
        contract_version: u32,
    },
    #[error("source store manifest is missing at {}", path.display())]
    SourceManifestMissing { path: PathBuf },
    #[error("writing store manifest {}", path.display())]
    WriteManifest {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("syncing migration directory {}", path.display())]
    SyncDirectory {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("migration path is a symlink: {}", path.display())]
    SymlinkPath { path: PathBuf },
    #[error("migration change kind {kind:?} cannot run as a staged migration")]
    ChangeNotStaged { kind: ChangeKind },
    #[error("staged migration requires a named data directory")]
    UnnamedDataDirectory,
    #[error("source store {} has no existing Regolith database", path.display())]
    SourceStoreAbsent { path: PathBuf },
    #[error("unrecorded migration artifacts exist beside {}", data.display())]
    UnrecordedArtifacts { data: PathBuf },
    #[error("staged migration has not been started for {}", data.display())]
    NotBegun { data: PathBuf },
    #[error("staged migration journal for {} does not match requested transition", data.display())]
    JournalMismatch { data: PathBuf },
    #[error("unsupported staged migration journal version {version}")]
    UnsupportedJournalVersion { version: u32 },
    #[error("reading staged migration journal {}", path.display())]
    ReadJournal {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("inconsistent staged migration paths for {}", data.display())]
    InconsistentPaths { data: PathBuf },
    #[error("staged migration for {} cannot finish until promoted and accepted", data.display())]
    CannotFinish { data: PathBuf },
    #[error("cannot copy special file {} during staged migration", path.display())]
    SpecialFile { path: PathBuf },
    #[error("no registered upgrade path from lineage {from_lineage} (contract v{from_contract}) to lineage {to_lineage} (contract v{to_contract})")]
    NoUpgradePath {
        from_lineage: u64,
        from_contract: u32,
        to_lineage: u64,
        to_contract: u32,
    },
    #[error("deployment cannot run local staged migration: {0:?}")]
    DeploymentRefused(DeploymentMigrationVerdict),
    #[error("unsupported or corrupt deployment metadata: {reason}")]
    UnsupportedDeployment { reason: String },
    #[error(
        "owner custody refused for {collection} document {doc_id} (owner {owner_did}): {verdict:?}"
    )]
    OwnerCustodyRefused {
        collection: String,
        doc_id: String,
        owner_did: String,
        verdict: CustodyVerdict,
    },
    #[error("source store has no configured NAC owner")]
    MissingNacOwner,
    #[error("source store NAC is owned by its Node identity rather than its User")]
    NodeOwnedNac,
    #[error("source store immutable reference graph contains a cycle")]
    ImmutableDependencyCycle,
    #[error("extracting inline attachments for session {session_id}: {reason}")]
    AttachmentExtraction { session_id: String, reason: String },
    #[error("conflicting inline attachment payload for session {session_id} digest {digest}")]
    ConflictingAttachmentPayload { session_id: String, digest: String },
    #[error("staged migration requires the matching held store lock for {}", data.display())]
    LockMismatch { data: PathBuf },
    #[error("source store {} has unsettled ephemeral rows in {collection} ({count} rows)", data.display())]
    UnsettledEphemeralWork {
        data: PathBuf,
        collection: String,
        count: usize,
    },
    #[error(
        "unresolved legacy reference {collection}.{field} = {old_id} (expected {expected_target})"
    )]
    UnresolvedReference {
        collection: String,
        field: String,
        old_id: String,
        expected_target: String,
    },
    #[error("unknown wire value for {collection}.{field}: {value}")]
    UnknownWireToken {
        collection: String,
        field: String,
        value: String,
    },
    #[error("custom collection {collection}: {reason}")]
    CustomCollection { collection: String, reason: String },
    #[error("document {collection} {doc_id} has no native ACP owner")]
    MissingDocumentOwner { collection: String, doc_id: String },
    #[error("exporting source store snapshot: {0}")]
    Export(String),
    #[error("replaying staged store: {0}")]
    Replay(String),
    #[error("sealing staged store: {0}")]
    SealStage(String),
    #[error("staged store verification failed: {0:?}")]
    VerificationFailed(VerifyOutcome),
    #[cfg(feature = "embedded-node")]
    #[error(transparent)]
    Backend(#[from] crate::local::backend_protection::BackendProtectionError),
    #[error(transparent)]
    DocumentAcp(#[from] crate::local::document_acp::DocumentAcpError),
    #[error(transparent)]
    StorageBackend(#[from] crate::local::storage_backend::StorageBackendError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Persist(#[from] tempfile::PersistError),
    #[error("{0}")]
    Join(String),
}
