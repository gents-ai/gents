use std::collections::BTreeMap;
use std::sync::Arc;

use schema::CollectionVersion;
use serde_json::{Map, Value};

use crate::identity::NodeIdentity;
use crate::local::store_key::StoreKey;
use crate::local::store_migration::catalog::Collection;
use crate::local::store_migration::deployment::{ActorClass, UnreachableOwnerPolicy};
use crate::local::store_migration::export::{ExportedCustomDocument, ExportedDocument};
use crate::local::store_migration::plan::UpgradeStrategy;
use crate::local::store_migration::verify::VerifyOutcome;

#[derive(Clone)]
pub struct MigrationExecutionContext {
    pub store_key: Arc<StoreKey>,
    pub node_identity: Arc<dyn NodeIdentity>,
    pub user_custody_held: bool,
    pub unreachable_owner_policy: UnreachableOwnerPolicy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedMigrationReport {
    pub from_lineage: u64,
    pub to_lineage: u64,
    pub from_contract: u64,
    pub to_contract: u64,
    pub strategy: UpgradeStrategy,
    pub durable_docs_migrated: usize,
    pub custom_docs_migrated: usize,
    pub extracted_attachments: usize,
    pub phase2_patches_applied: usize,
    pub quarantined_external_docs: usize,
    pub verify_outcome: VerifyOutcome,
}

pub(super) struct DerivedAgentEntry {
    pub(super) identity: Arc<dyn NodeIdentity>,
    pub(super) signer: crate::identity::ManagedAgentSigner,
}

pub(super) struct ResolvedDoc {
    pub(super) doc: ExportedDocument,
    pub(super) owner_did: identity::Did,
    pub(super) actor_class: ActorClass,
}

pub(super) struct ResolvedCustomDoc {
    pub(super) doc: ExportedCustomDocument,
    pub(super) owner_did: identity::Did,
    pub(super) actor_class: ActorClass,
}

pub(super) struct ResolvedCustomCollection {
    pub(super) schema: CollectionVersion,
    pub(super) docs: Vec<ResolvedCustomDoc>,
}

pub(super) struct Phase2Backfill {
    pub(super) collection: Collection,
    pub(super) collection_name: String,
    pub(super) new_doc_id: String,
    pub(super) owner_did: identity::Did,
    pub(super) actor_class: ActorClass,
    pub(super) deferred_fields: Map<String, Value>,
    pub(super) deferred_json: Map<String, Value>,
    pub(super) deferred_json_strings: BTreeMap<String, String>,
}

pub(super) struct PendingAcpRelationship {
    pub(super) collection_name: String,
    pub(super) policy_id: String,
    pub(super) resource_name: String,
    pub(super) new_doc_id: String,
    pub(super) owner_did: identity::Did,
    pub(super) relation: String,
    pub(super) raw_subject: String,
}

pub(super) struct AcpVerifyEntry {
    pub(super) collection: Collection,
    pub(super) old_doc_id: String,
    pub(super) owner_did: identity::Did,
    pub(super) node_did: Option<String>,
    pub(super) relationships: Vec<acp::DocumentRelationship>,
}
