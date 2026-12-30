use std::collections::BTreeMap;

use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};
use serde::{Deserialize, Serialize};

use super::{ManifestState, STORAGE_BACKEND_REGOLITH, STORE_CONTRACT_VERSION};
use crate::local::document_acp::DocumentAcp;

mod io;
pub use io::{
    inspect_manifest, manifest_path, read_manifest, read_versioned_manifest, write_manifest,
    write_manifest_async,
};

pub const MIN_SUPPORTED_CONTRACT_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContractVersionRel {
    ZeroInvalid,
    OlderSupported,
    Current,
    NewerFuture,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineageRel {
    Older,
    Current,
    Newer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageBackendKind {
    Regolith,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkerAgreement {
    MatchesManifest,
    NoMarker,
    DisagreesWithManifest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestPolicyIds {
    pub household: String,
    pub client_journal: String,
    pub tool_file_change: String,
}

impl ManifestPolicyIds {
    pub fn from_home_policy_ids(ids: &HomePolicyIds) -> Self {
        Self {
            household: ids.id(BuiltInPolicy::Household).to_owned(),
            client_journal: ids.id(BuiltInPolicy::ClientJournal).to_owned(),
            tool_file_change: ids.id(BuiltInPolicy::ToolFileChange).to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoreManifest {
    pub contract_version: u32,
    pub lineage: u64,
    pub storage_backend: String,
    pub document_acp: DocumentAcp,
    pub policy_ids: ManifestPolicyIds,
    pub schema_fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migrated_from: Option<u64>,
}

impl StoreManifest {
    pub fn for_fresh_store(
        lineage: u64,
        document_acp: DocumentAcp,
        ids: &HomePolicyIds,
        schema_fingerprint: String,
    ) -> Self {
        Self {
            contract_version: STORE_CONTRACT_VERSION,
            lineage,
            storage_backend: STORAGE_BACKEND_REGOLITH.to_owned(),
            document_acp,
            policy_ids: ManifestPolicyIds::from_home_policy_ids(ids),
            schema_fingerprint,
            migrated_from: None,
        }
    }

    pub fn for_migrated_store(
        from_lineage: u64,
        to_lineage: u64,
        document_acp: DocumentAcp,
        policy_ids: ManifestPolicyIds,
        schema_fingerprint: String,
    ) -> Self {
        Self {
            contract_version: STORE_CONTRACT_VERSION,
            lineage: to_lineage,
            storage_backend: STORAGE_BACKEND_REGOLITH.to_owned(),
            document_acp,
            policy_ids,
            schema_fingerprint,
            migrated_from: Some(from_lineage),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyStoreManifest {
    pub contract_version: u32,
    pub lineage: u64,
    pub storage_backend: String,
    pub document_acp: DocumentAcp,
    pub policy_ids: BTreeMap<String, String>,
    pub schema_fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migrated_from: Option<u64>,
}

impl LegacyStoreManifest {
    pub fn has_legacy_mailbox_policy(&self) -> bool {
        self.policy_ids.contains_key("mailbox")
    }
}

pub fn classify_contract_version(
    observed: u32,
    current: u32,
    min_supported: u32,
) -> ContractVersionRel {
    if observed == 0 {
        ContractVersionRel::ZeroInvalid
    } else if observed > current {
        ContractVersionRel::NewerFuture
    } else if observed == current {
        ContractVersionRel::Current
    } else if observed >= min_supported {
        ContractVersionRel::OlderSupported
    } else {
        ContractVersionRel::ZeroInvalid
    }
}

pub fn classify_lineage_rel(observed: u64, current_lineage: u64) -> LineageRel {
    if observed > current_lineage {
        LineageRel::Newer
    } else if observed == current_lineage {
        LineageRel::Current
    } else {
        LineageRel::Older
    }
}

pub fn classify_manifest(
    contract_rel: ContractVersionRel,
    parse_ok: bool,
    backend: StorageBackendKind,
    lineage_rel: LineageRel,
    marker_agreement: MarkerAgreement,
) -> ManifestState {
    match contract_rel {
        ContractVersionRel::NewerFuture => ManifestState::NewerContract,
        ContractVersionRel::ZeroInvalid => ManifestState::CorruptOrMismatched,
        ContractVersionRel::OlderSupported => {
            if !parse_ok {
                return ManifestState::CorruptOrMismatched;
            }
            match (backend, lineage_rel, marker_agreement) {
                (StorageBackendKind::Other, _, _) => ManifestState::CorruptOrMismatched,
                (StorageBackendKind::Regolith, LineageRel::Newer, _) => {
                    ManifestState::NewerContract
                }
                (StorageBackendKind::Regolith, _, MarkerAgreement::DisagreesWithManifest) => {
                    ManifestState::CorruptOrMismatched
                }
                (
                    StorageBackendKind::Regolith,
                    LineageRel::Older | LineageRel::Current,
                    MarkerAgreement::MatchesManifest | MarkerAgreement::NoMarker,
                ) => ManifestState::OlderContract,
            }
        }
        ContractVersionRel::Current => {
            if !parse_ok {
                return ManifestState::CorruptOrMismatched;
            }
            match (backend, lineage_rel, marker_agreement) {
                (StorageBackendKind::Other, _, _) => ManifestState::CorruptOrMismatched,
                (StorageBackendKind::Regolith, LineageRel::Newer, _) => {
                    ManifestState::NewerContract
                }
                (StorageBackendKind::Regolith, _, MarkerAgreement::DisagreesWithManifest) => {
                    ManifestState::CorruptOrMismatched
                }
                (
                    StorageBackendKind::Regolith,
                    LineageRel::Older,
                    MarkerAgreement::MatchesManifest | MarkerAgreement::NoMarker,
                ) => ManifestState::OlderContract,
                (
                    StorageBackendKind::Regolith,
                    LineageRel::Current,
                    MarkerAgreement::MatchesManifest | MarkerAgreement::NoMarker,
                ) => ManifestState::Matching,
            }
        }
    }
}

pub fn manifest_matches_promoted_journal(
    manifest_lineage: u64,
    manifest_migrated_from: Option<u64>,
    journal_from_lineage: u64,
    journal_to_lineage: u64,
) -> bool {
    manifest_lineage == journal_to_lineage && manifest_migrated_from == Some(journal_from_lineage)
}
