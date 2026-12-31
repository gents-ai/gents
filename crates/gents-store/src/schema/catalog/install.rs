use crate::node_scope::ContextCalls as _;
use std::sync::{Arc, LazyLock, Weak};
use std::time::Instant;

use defra_node::Node as EmbeddedNode;
use futures::future::BoxFuture;
use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};
use nuclei::sync::Mutex;
use rapidhash::{HashMapExt, RapidHashMap};
use tracing::{debug, info};

use super::compatibility::{
    reject_unknown_lineage, validate_bindings, validate_file_image_bindings,
    validate_file_image_policy, validate_retired_collections, validate_runtime_locality,
    verify_lineages,
};
use super::definer::Defining;
use super::{Catalog, SchemaError, FILE_COLLECTION_POLICIES};

type Result<T, E = SchemaError> = std::result::Result<T, E>;

/// Per-node lock: desktop and runtime paths can race on the same node within
/// one process, while distinct nodes ensure their schemas independently.
static ENSURE_LOCKS: LazyLock<std::sync::Mutex<RapidHashMap<usize, Weak<Mutex<()>>>>> =
    LazyLock::new(|| std::sync::Mutex::new(RapidHashMap::new()));

fn node_ensure_lock(node: &EmbeddedNode) -> Arc<Mutex<()>> {
    let key = (node as *const EmbeddedNode) as usize;
    let mut table = ENSURE_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    table.retain(|_, lock| lock.strong_count() > 0);
    if let Some(existing) = table.get(&key).and_then(Weak::upgrade) {
        return existing;
    }
    let created = Arc::new(Mutex::new(()));
    table.insert(key, Arc::downgrade(&created));
    created
}

#[derive(Debug, thiserror::Error)]
pub enum RuntimeSchemaError {
    #[error("ensuring the runtime schema")]
    Schema(#[source] SchemaError),
    #[error("{0}")]
    Config(#[from] crate::config_client::ConfigClientError),
}

pub async fn ensure_runtime_owned(
    node: Arc<EmbeddedNode>,
) -> std::result::Result<(), RuntimeSchemaError> {
    ensure_runtime_owned_boxed(node).await
}

#[inline(never)]
fn ensure_runtime_owned_boxed(
    node: Arc<EmbeddedNode>,
) -> BoxFuture<'static, std::result::Result<(), RuntimeSchemaError>> {
    Box::pin(async move {
        crate::config_client::ConfigAccess::local(node)
            .run_local_owned(|node| async move {
                ensure_runtime(node.as_ref())
                    .await
                    .map_err(RuntimeSchemaError::Schema)
            })
            .await
    })
}

pub async fn ensure_runtime(node: &EmbeddedNode) -> Result<()> {
    ensure_runtime_with_owner_delegation(node, None).await
}

/// [`ensure_runtime`] while a home is created: `owner_delegation` is what the
/// key of an owner that defines the home's built-in collections minted for
/// `node` (`DocumentAcpChoice.builtInDefiner`).
pub(crate) async fn ensure_runtime_with_owner_delegation(
    node: &EmbeddedNode,
    owner_delegation: Option<&str>,
) -> Result<()> {
    let ids = crate::local::document_acp::node_policy_ids(node);
    validate_retired_collections(node, ids)?;
    validate_runtime_locality(node, ids)?;
    ensure_boxed(node, super::runtime_catalog(ids), owner_delegation).await?;
    validate_runtime_locality(node, ids)
}

/// Recheck that the owner holds the object of every installed built-in
/// collection before serving a reopened home its owner defines. This path
/// registers nothing; a collection not yet installed is the installer's to
/// refuse.
pub(crate) async fn verify_owner_holds_built_ins(node: &EmbeddedNode) -> Result<()> {
    let defining = Defining::of(node, None).await?;
    if matches!(defining, Defining::Node) {
        return Ok(());
    }
    let ids = crate::local::document_acp::node_policy_ids(node);
    register_branchable_identity_collection_owners(
        node,
        super::runtime_catalog(ids),
        ids,
        &defining,
    )
    .await
}

/// Registers the catalog's missing collections, the policies and owner
/// objects they need and their ordinary indexes, under the policy IDs of the
/// home `node` serves. Every refusal is read-only and precedes the first
/// write.
pub async fn ensure(node: &EmbeddedNode, catalog: &Catalog<'_>) -> Result<()> {
    ensure_boxed(node, catalog, None).await
}

#[inline(never)]
fn ensure_boxed<'a>(
    node: &'a EmbeddedNode,
    catalog: &'a Catalog<'_>,
    owner_delegation: Option<&'a str>,
) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move {
        let lock = node_ensure_lock(node);
        let _guard = lock.lock().await;
        let started = Instant::now();
        let ids = crate::local::document_acp::node_policy_ids(node);
        validate_bindings(node, catalog, ids).await?;
        reject_unknown_lineage(node, catalog).await?;
        let file_image_owner = validate_file_image_bindings(node, catalog, ids)?;
        super::node_policies::register(node, catalog, ids).await?;
        let defining = Defining::of(node, owner_delegation).await?;
        let registered = register_baseline(node, catalog, ids, &defining).await?;
        register_branchable_identity_collection_owners(node, catalog, ids, &defining).await?;
        if let Some(owner) = file_image_owner {
            register_file_image_owner(node, owner, catalog, ids).await?;
        }
        verify_lineages(node, catalog).await?;
        reconcile_ordinary_indexes(node, catalog).await?;
        info!(
            baseline_registered = registered,
            baseline_already_present = catalog.baseline.len() - registered,
            elapsed_ms = started.elapsed().as_millis(),
            "schema ensured"
        );
        Ok(())
    })
}

async fn register_baseline(
    node: &EmbeddedNode,
    catalog: &Catalog<'_>,
    ids: &HomePolicyIds,
    defining: &Defining,
) -> Result<usize> {
    let mut shared = Vec::new();
    let mut missing = Vec::new();
    for entry in catalog.baseline {
        let active = node.get_collection(entry.name)?;
        if let Some(resource) = super::shared_transport::resource(ids, entry.name) {
            let proof = super::shared_transport::verify(node, entry, resource).await?;
            match active {
                None => shared.push((entry, proof)),
                Some(collection) if collection.collection_id == proof.child => {}
                Some(_) => {
                    return Err(SchemaError::SharedTransportAdmission {
                        collection: entry.name.to_owned(),
                    })
                }
            }
        } else if active.is_none() {
            missing.push(entry);
        }
    }
    let registered = shared.len() + missing.len();
    for (entry, proof) in shared {
        node.restore_shared_transport_collection_as(
            &super::node_context(node),
            &ids.render(entry.sdl),
            proof,
        )
        .await?;
    }
    if missing.is_empty() {
        return Ok(registered);
    }
    let batch = ids.render(
        &missing
            .iter()
            .map(|entry| entry.sdl)
            .collect::<Vec<_>>()
            .join("\n"),
    );
    defining
        .add_collection(
            node,
            || {
                missing
                    .iter()
                    .map(|entry| entry.name)
                    .collect::<Vec<_>>()
                    .join(",")
            },
            &batch,
        )
        .await?;
    debug!(
        collections = missing.len(),
        "baseline schemas registered in one batch"
    );
    Ok(registered)
}

/// Branchable reads fall back to a collection ACP object when a document has
/// no registered genesis. The identity that defines the home's built-in
/// collections holds that object so missing or unverified registrations do
/// not become public reads.
async fn register_branchable_identity_collection_owners(
    node: &EmbeddedNode,
    catalog: &Catalog<'_>,
    ids: &HomePolicyIds,
    defining: &Defining,
) -> Result<()> {
    use gents_protocol::schemas::IDENTITY_POLICY_BINDINGS;
    let household = ids.id(BuiltInPolicy::Household);
    let owned: Vec<_> = IDENTITY_POLICY_BINDINGS
        .iter()
        .filter(|(name, _)| {
            gents_protocol::schemas::is_replicated_protocol_collection(name)
                && catalog.manages(name)
                && super::shared_transport::resource(ids, name).is_none()
        })
        .collect();
    if owned.is_empty() {
        return Ok(());
    }
    let holder = defining.holder(node)?;
    let registrar = defining.registrar(node);
    let reader = node.document_acp();
    for (name, resource) in owned {
        let Some(collection) = node.get_collection(name)? else {
            if registrar.is_none() {
                continue;
            }
            return Err(SchemaError::CollectionMissing {
                collection: (*name).to_owned(),
            });
        };
        let claim = OwnerClaim {
            acp: Arc::clone(registrar.as_ref().unwrap_or(&reader)),
            owner: holder.clone(),
            policy: household.to_owned(),
            resource: (*resource).to_owned(),
            object: collection.collection_id,
        };
        let registers = registrar.is_some();
        let held = crate::node_scope::on_pool(node, move || async move {
            if registers {
                claim.settle().await.map(Some)
            } else {
                claim.held().await
            }
        })
        .await?
        .map_err(defra_node::Error::from)?;
        match held {
            Some(true) => {}
            Some(false) => {
                return Err(SchemaError::ForeignIdentityCollectionOwner {
                    collection: (*name).to_owned(),
                })
            }
            None => return Err(SchemaError::OwnerDelegationRequired),
        }
    }
    Ok(())
}

/// A collection object `owner` holds under `policy`.
struct OwnerClaim {
    acp: Arc<dyn acp::DocumentACP>,
    owner: identity::Did,
    policy: String,
    resource: String,
    object: String,
}

impl OwnerClaim {
    /// Whether its owner holds the object; `None` when no one does. Reads
    /// only.
    async fn held(&self) -> acp::Result<Option<bool>> {
        if !self
            .acp
            .is_doc_registered(&self.policy, &self.resource, &self.object)
            .await?
        {
            return Ok(None);
        }
        let holder = self
            .acp
            .get_doc_owner(&self.policy, &self.resource, &self.object)
            .await?;
        Ok(Some(holder.as_ref() == Some(&self.owner)))
    }

    /// Registers the object to its owner when no one holds it; `false` when
    /// another actor does.
    async fn settle(self) -> acp::Result<bool> {
        if let Some(held) = self.held().await? {
            return Ok(held);
        }
        self.acp
            .register_object(&self.owner, &self.policy, &self.resource, &self.object)
            .await?;
        Ok(true)
    }
}

/// DefraDB's branchable read guard falls back to the collection object when a
/// document has no local ACP registration. That fallback must remain private.
async fn register_file_image_owner(
    node: &EmbeddedNode,
    owner: &str,
    catalog: &Catalog<'_>,
    ids: &HomePolicyIds,
) -> Result<()> {
    let owner = owner
        .parse::<identity::Did>()
        .map_err(|error| SchemaError::InvalidImageOwner { error })?;
    for (name, branchable) in FILE_COLLECTION_POLICIES {
        if !catalog.manages(name) {
            continue;
        }
        let collection =
            node.get_collection(name)?
                .ok_or_else(|| SchemaError::CollectionMissing {
                    collection: (*name).into(),
                })?;
        validate_file_image_policy(&collection, *branchable, ids)?;
        // Vera checks the document itself for a non-branchable read. Registering
        // the schema ID would claim the same object on every device.
        if !collection.is_branchable
            && crate::local::document_acp::provider_of(node)
                == crate::local::document_acp::DocumentAcp::Vera
        {
            continue;
        }
        let acp = node.document_acp();
        let policy = ids.id(BuiltInPolicy::ToolFileChange);
        let resource = gents_protocol::schemas::TOOL_FILE_CHANGE_POLICY_RESOURCE;
        let claim = OwnerClaim {
            acp,
            owner: owner.clone(),
            policy: policy.to_owned(),
            resource: resource.to_owned(),
            object: collection.collection_id,
        };
        if !crate::node_scope::on_pool(node, move || claim.settle())
            .await?
            .map_err(defra_node::Error::from)?
        {
            return Err(SchemaError::ForeignFileImageOwner);
        }
    }
    Ok(())
}

/// Returns an existing unique index on `collection` that already covers the
/// exact same ordered field sequence under another name (e.g., an SDL-declared
/// unique index on a fresh home that supersedes an ordinary index reconciled
/// for older homes).
pub(super) fn unique_index_satisfying_ordinary<'a>(
    collection: &'a schema::CollectionVersion,
    index: &super::OrdinaryIndex<'_>,
) -> Option<&'a schema::IndexDescription> {
    collection.indexes.iter().find(|existing| {
        existing.name != index.name
            && existing.resolved_unique()
            && existing.fields.len() == index.fields.len()
            && existing
                .fields
                .iter()
                .zip(index.fields.iter())
                .all(|(actual, expected)| {
                    actual.name == expected.name && actual.descending == expected.descending
                })
    })
}

async fn reconcile_ordinary_indexes(node: &EmbeddedNode, catalog: &Catalog<'_>) -> Result<()> {
    for index in catalog.ordinary_indexes {
        if node
            .get_collection(index.collection)?
            .is_some_and(|collection| {
                unique_index_satisfying_ordinary(&collection, index).is_some()
            })
        {
            continue;
        }
        let fields = index
            .fields
            .iter()
            .map(|field| schema::IndexedFieldDescription {
                name: field.name.to_owned(),
                descending: field.descending,
            })
            .collect();
        node.ensure_ordinary_index(index.collection, index.name, fields)
            .await?;
    }
    Ok(())
}
