use gents_protocol::operations::install_repair::IncompatibleStoreKind;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SchemaError {
    #[error("collection {collection} still has branchable storage; DefraDB cannot change this property in place. Use a separate fresh runtime home for this build; the existing store has not been changed")]
    RuntimeLocalityMismatch { collection: String },

    #[error("collection {collection} is missing its required unique index. Use a separate fresh runtime home for this build")]
    MissingRequiredUniqueIndex { collection: String },

    #[error("collection {collection} was retired before 1.0 and is no longer supported. Use a separate fresh runtime home for this build; the existing store has not been changed")]
    RetiredCollection { collection: String },

    #[cfg(feature = "embedded-node")]
    #[error("baseline schema registration failed for {collection}: {source}")]
    BaselineRegister {
        collection: String,
        #[source]
        source: Box<defra_node::Error>,
    },

    #[error("shared transport admission could not be verified for {collection}")]
    SharedTransportAdmission { collection: String },

    #[error("managed collection {collection} missing after baseline registration")]
    CollectionMissing { collection: String },

    #[error(
        "unknown lineage for collection {collection}: versions [{versions}] are not this build's baseline; the store is not converted"
    )]
    UnknownLineage {
        collection: String,
        versions: String,
    },

    #[error(
        "foreign version in collection {collection}: version_id={version_id} is not in the known pin set"
    )]
    ForeignVersion {
        collection: String,
        version_id: String,
    },

    #[error(
        "version pin mismatch for collection {collection}: expected {expected}, active is {actual}"
    )]
    VersionPinMismatch {
        collection: String,
        expected: String,
        actual: String,
    },

    #[cfg(feature = "embedded-node")]
    #[error("defra node error: {0}")]
    Node(#[source] Box<defra_node::Error>),

    #[error("defra node error: retained file image storage requires the configured node identity")]
    MissingNodeIdentity,

    #[error("defra node error: the home names no owner to define its built-in collections")]
    MissingHomeOwner,

    #[error(
        "defra node error: the home's owner defines its built-in collections, and this start holds no delegation of theirs"
    )]
    OwnerDelegationRequired,

    #[error("defra node error: retained file image policy does not match its schema binding")]
    FileImagePolicyMismatch,

    #[error(
        "defra node error: retained file image collection has an incompatible document policy"
    )]
    IncompatibleFileImagePolicy,

    #[error("defra node error: {collection} has an incompatible identity policy")]
    IncompatibleIdentityPolicy { collection: String },

    #[error("defra node error: identity policy does not match its schema binding")]
    IdentityPolicyMismatch,

    #[error("defra node error: invalid identity collection owner DID: {error}")]
    InvalidIdentityCollectionOwner { error: identity::Error },

    #[error(
        "defra node error: branchable identity collection {collection} belongs to a different identity"
    )]
    ForeignIdentityCollectionOwner { collection: String },

    #[error("defra node error: invalid image owner DID: {error}")]
    InvalidImageOwner { error: identity::Error },

    #[error("defra node error: retained file image collection belongs to a different node")]
    ForeignFileImageOwner,
}

#[cfg(feature = "embedded-node")]
impl From<defra_node::Error> for SchemaError {
    fn from(error: defra_node::Error) -> Self {
        Self::Node(Box::new(error))
    }
}

impl SchemaError {
    pub fn in_chain<'a>(error: &'a (dyn std::error::Error + 'static)) -> Option<&'a Self> {
        gents_protocol::error_chain::find_source::<Self>(error)
    }

    /// Whether another identity owns, on the home's ledger, a collection
    /// object this node would register. External premise: DefraDB refuses to
    /// define a branchable collection whose object another identity owns
    /// with `acp::Error::DocumentAlreadyRegistered`
    /// (`db::collection::acp::collection_to_register`), of which adding a
    /// collection keeps only the text, in `db::AddCollectionError::Create`.
    #[cfg(feature = "embedded-node")]
    pub fn owned_by_another_identity(&self) -> bool {
        match self {
            Self::ForeignIdentityCollectionOwner { .. } | Self::ForeignFileImageOwner => true,
            Self::BaselineRegister { source, .. } | Self::Node(source) => match source.as_ref() {
                defra_node::Error::Acp(acp::Error::DocumentAlreadyRegistered(_)) => true,
                defra_node::Error::AddCollection(db::AddCollectionError::Create(refusal)) => {
                    refusal.starts_with("acp error: document already registered")
                }
                _ => false,
            },
            _ => false,
        }
    }

    pub fn refusal(&self) -> Option<IncompatibleStoreKind> {
        match self {
            Self::UnknownLineage { .. } => Some(IncompatibleStoreKind::UnknownLineage),
            Self::ForeignVersion { .. } => Some(IncompatibleStoreKind::ForeignVersion),
            Self::RuntimeLocalityMismatch { .. }
            | Self::MissingRequiredUniqueIndex { .. }
            | Self::RetiredCollection { .. }
            | Self::IncompatibleIdentityPolicy { .. }
            | Self::IncompatibleFileImagePolicy => Some(IncompatibleStoreKind::OtherVersionSchema),
            _ => None,
        }
    }
}
