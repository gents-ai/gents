//! Vocabulary layer: dependency-free DefraDB GraphQL SDL schemas and built-in ACP policy IDs.
//!
//! Access policy YAML is generated from `crates/gents/proofs/Proofs/Store/Identity/`.

mod policy_ids;
pub use policy_ids::{BuiltInPolicy, HomePolicyIds, PUBLISHER_NODE_ID_FIELD};

include!(concat!(env!("OUT_DIR"), "/collections.rs"));

pub const AGENT_OWNERSHIP_POLICY: &str =
    include_str!("../schemas/agent/agent_ownership_policy.yaml");
pub const AGENT_OWNERSHIP_POLICY_TRANSPORT_V2: &str =
    include_str!("../schemas/agent/agent_ownership_policy_v2.yaml");
pub const SESSION_POLICY_RESOURCE: &str = "sessions";
pub const MAILBOX_POLICY: &str = include_str!("../schemas/agent/mailbox_policy.yaml");
pub const MAILBOX_POLICY_RESOURCE: &str = "mailbox_items";
pub const TOOL_FILE_CHANGE_POLICY: &str =
    include_str!("../schemas/agent/tool_file_change_policy.yaml");
pub const TOOL_FILE_CHANGE_POLICY_RESOURCE: &str = "file_images";
pub const CLIENT_JOURNAL_POLICY: &str = include_str!("../schemas/agent/client_journal_policy.yaml");
pub const CLIENT_JOURNAL_POLICY_RESOURCE: &str = "journals";

/// The discovery and enrollment documents Gents' own routes carry across a
/// runtime boundary. Application data crosses only on a node's explicit pairing,
/// never on these routes.
pub const REPLICATED_PROTOCOL_COLLECTION_NAMES: &[&str] = &[
    PEER_REGISTRY_NAME,
    NODE_DIRECTORY_ENTRY_NAME,
    NETWORK_NAME,
    NETWORK_ENROLLMENT_REQUEST_NAME,
    NETWORK_ENROLLMENT_DECISION_NAME,
    NETWORK_AUTHORIZATION_REVISION_NAME,
    NETWORK_ENROLLMENT_ROUTE_RECEIPT_NAME,
    ENROLLMENT_RENEWAL_INTENT_NAME,
    ENROLLMENT_RENEWAL_OFFER_NAME,
];

pub fn is_replicated_protocol_collection(name: &str) -> bool {
    REPLICATED_PROTOCOL_COLLECTION_NAMES.contains(&name)
}

pub const BRANCHABLE_COLLECTION_NAMES: &[&str] = REPLICATED_PROTOCOL_COLLECTION_NAMES;

/// Sensitive runtime facts that stay on the runtime node; every broad
/// replication catalog filters these names explicitly.
pub const LOCAL_AUDIT_COLLECTION_NAMES: &[&str] = &[
    RENDERED_REQUEST_NAME,
    RENDERED_REQUEST_BLOCK_NAME,
    PROVIDER_CONTEXT_REDUCTION_NAME,
    EVAL_DEFINITION_NAME,
    EVAL_VERDICT_NAME,
    OPTIMIZATION_JOB_NAME,
];

/// Representative local families; the positive protocol allowlist is exhaustive.
pub const LOCAL_ONLY_COLLECTION_NAMES: &[&str] = &[
    AGENT_NAME,
    CALLBACK_BINDING_NAME,
    CALLBACK_INVOCATION_NAME,
    CALLBACK_RESULT_NAME,
    NETWORK_ADMIN_PIN_NAME,
    ENROLLMENT_OPERATOR_NONCE_NAME,
    NETWORK_ENROLLMENT_GRANT_NAME,
    CLIENT_RUNTIME_ACCESS_REQUEST_NAME,
    ENROLLMENT_RENEWAL_POLICY_NAME,
    FILE_INVENTORY_REPLY_NAME,
    FILE_INVENTORY_PROGRESS_NAME,
    OWED_DELIVERY_NAME,
    CLIENT_OUTBOX_SEQUENCE_NAME,
    CLIENT_AUTHORED_SUBMISSION_NAME,
    PENDING_CHAT_SUBMISSION_NAME,
];

pub fn is_local_audit_collection(name: &str) -> bool {
    LOCAL_AUDIT_COLLECTION_NAMES.contains(&name)
}

pub fn is_local_only_collection(name: &str) -> bool {
    !is_replicated_protocol_collection(name)
}

/// A schema collection, named exactly as its SDL `type`.
pub trait Collection {
    const NAME: &'static str;
}

pub trait FieldSelection<C>: Sized {
    fn field<K>(self, field: Field<C, K>) -> Self;
}

pub trait SelectFields: Collection + Sized {
    fn select_fields<S>(selection: S) -> S
    where
        S: FieldSelection<Self>;
}

/// A collection whose rows name the session they are filed under through a
/// `filed_under` relation, which DefraDB decides at creation.
pub trait FiledUnderSession: Collection {}

/// A collection keyed by the node, session and requester that own a session.
/// Implemented by the generator for every type that declares all three.
pub trait SessionScoped: Collection + Sized {
    const NODE_DID: Field<Self, kind::Str>;
    const SESSION_ID: Field<Self, kind::Str>;
    const REQUESTER_DID: Field<Self, kind::Str>;
    /// The relation naming the session a row is filed under. DefraDB decides
    /// it at creation, unlike `SESSION_ID`, which the creator writes freely.
    const FILED_UNDER: Option<&'static str>;
}

/// Scalar kinds a schema field can declare. They select which Rust values a
/// field accepts in filters and inputs, and the GraphQL variable type that
/// carries them.
pub mod kind {
    pub struct Relation<C>(std::marker::PhantomData<fn() -> C>);

    pub trait Kind {
        const GRAPHQL: &'static str;
    }

    macro_rules! kinds {
        ($($name:ident => $graphql:literal),* $(,)?) => {
            $(
                #[derive(Debug, Clone, Copy, PartialEq, Eq)]
                pub enum $name {}
                impl Kind for $name {
                    const GRAPHQL: &'static str = $graphql;
                }
            )*
        };
    }

    kinds! {
        Str => "String",
        Int => "Int",
        Float => "Float",
        Bool => "Boolean",
        DateTime => "DateTime",
        Json => "JSON",
        Blob => "Blob",
        StrList => "[String!]",
        IntList => "[Int!]",
        Float32List => "[Float32!]",
        DocId => "ID",
    }
}

/// One field of collection `C` holding a value of kind `K`. Generated from the
/// SDL, so a name that leaves the schema stops compiling at every use.
pub struct Field<C, K> {
    name: &'static str,
    marker: std::marker::PhantomData<fn() -> (C, K)>,
}

impl<C, K> Field<C, K> {
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            marker: std::marker::PhantomData,
        }
    }

    pub const fn name(&self) -> &'static str {
        self.name
    }
}

impl<C, K> Clone for Field<C, K> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<C, K> Copy for Field<C, K> {}

impl<C, K> std::fmt::Debug for Field<C, K> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name)
    }
}

/// Field constants for every collection in the bundle, one module per type.
pub mod fields {
    include!(concat!(env!("OUT_DIR"), "/fields.rs"));
}

#[cfg(test)]
mod field_tests {
    use super::fields::{agent_request, callback_invocation};
    use super::Collection;

    #[test]
    fn generated_fields_follow_the_sdl() {
        assert_eq!(
            <agent_request::Doc as Collection>::NAME,
            AGENT_REQUEST_NAME_CHECK
        );
        assert_eq!(agent_request::LIFECYCLE_STATE.name(), "lifecycle_state");
        assert_eq!(agent_request::DOC_ID.name(), "_docID");
        for name in agent_request::FIELD_NAMES {
            let declared = name
                .strip_prefix('_')
                .and_then(|relation| relation.strip_suffix("ID"))
                .unwrap_or(name);
            assert!(super::AGENT_REQUEST.contains(&format!("{declared}:")));
        }
        assert_eq!(
            <callback_invocation::Doc as Collection>::NAME,
            "CallbackInvocation"
        );
        assert!(callback_invocation::FIELD_NAMES.contains(&"invocation_id"));
    }

    #[test]
    fn generated_collections_contain_no_checkout_path() {
        let generated = include_str!(concat!(env!("OUT_DIR"), "/collections.rs"));
        assert!(
            !generated.contains("CARGO_MANIFEST_DIR"),
            "collections.rs references CARGO_MANIFEST_DIR and breaks cross-checkout compiler caching"
        );
        assert!(
            !generated.contains("include_str!"),
            "collections.rs uses include_str! instead of embedded schema literals"
        );
        if let Ok(manifest_dir) = std::env::var("CARGO_MANIFEST_DIR") {
            assert!(
                !generated.contains(&manifest_dir),
                "collections.rs embeds CARGO_MANIFEST_DIR and breaks cross-checkout compiler caching"
            );
        }
    }

    const AGENT_REQUEST_NAME_CHECK: &str = super::AGENT_REQUEST_NAME;
}
