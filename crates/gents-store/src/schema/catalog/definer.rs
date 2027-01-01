use std::sync::Arc;

use defra_core::RequestContext;
use defra_node::Node as EmbeddedNode;

use super::SchemaError;
use crate::node_scope::ContextCalls as _;

/// Attached to the node of a home whose owner defines its built-in
/// collections (`DocumentAcpChoice.builtInDefiner`).
pub(crate) struct OwnerDefines;

/// Who defines the built-in collections of the home a node serves, and so
/// holds their collection objects.
pub(super) enum Defining {
    Node,
    /// The owner, while the home is created with the delegation its key
    /// minted for this node.
    OwnerCreating {
        did: identity::Did,
        context: RequestContext,
    },
    /// The owner, on a start that holds no delegation of theirs: it defines
    /// nothing and only reads who holds the objects.
    OwnerReadOnly {
        did: identity::Did,
    },
}

impl Defining {
    /// The owner is the User that owns the node's access control
    /// (`Identity.NodeProvisioning.nacOwner`).
    pub(super) async fn of(
        node: &EmbeddedNode,
        owner_delegation: Option<&str>,
    ) -> Result<Self, SchemaError> {
        if crate::node_extension::attached::<OwnerDefines>(node).is_none() {
            return Ok(Self::Node);
        }
        let nac = Arc::clone(node.nac_manager());
        let did = crate::node_scope::on_pool(node, move || async move { nac.owner().await })
            .await?
            .ok_or(SchemaError::MissingHomeOwner)?;
        Ok(match owner_delegation {
            Some(delegation) => Self::OwnerCreating {
                context: RequestContext::default()
                    .with_identity(Some(did.to_string()))
                    .with_bearer(Some(did.to_string()), Some(delegation.to_owned())),
                did,
            },
            None => Self::OwnerReadOnly { did },
        })
    }

    /// Defines `collections`, whose definitions are `sdl`.
    pub(super) async fn add_collection(
        &self,
        node: &EmbeddedNode,
        collections: impl FnOnce() -> String,
        sdl: &str,
    ) -> Result<(), SchemaError> {
        let added = match self {
            Self::Node => node.add_collection(sdl).await,
            Self::OwnerCreating { context, .. } => node.add_collection_as(context, sdl).await,
            Self::OwnerReadOnly { .. } => return Err(SchemaError::OwnerDelegationRequired),
        };
        added
            .map(drop)
            .map_err(|source| SchemaError::BaselineRegister {
                collection: collections(),
                source: source.into(),
            })
    }

    pub(super) fn holder(&self, node: &EmbeddedNode) -> Result<identity::Did, SchemaError> {
        match self {
            Self::Node => identity::Did::new(
                node.node_identity_did()
                    .ok_or(SchemaError::MissingNodeIdentity)?,
            )
            .map_err(|error| SchemaError::InvalidIdentityCollectionOwner { error }),
            Self::OwnerCreating { did, .. } | Self::OwnerReadOnly { did } => Ok(did.clone()),
        }
    }

    /// The provider that registers an unheld collection object to the holder;
    /// `None` when this start may only read who holds it.
    pub(super) fn registrar(&self, node: &EmbeddedNode) -> Option<Arc<dyn acp::DocumentACP>> {
        let provider = node.document_acp();
        match self {
            Self::Node => Some(provider),
            Self::OwnerCreating { context, .. } => Some(acp::bound_to_request(&provider, context)),
            Self::OwnerReadOnly { .. } => None,
        }
    }
}
