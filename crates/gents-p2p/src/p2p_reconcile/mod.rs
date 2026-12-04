mod collection_resolution;
pub mod diff;
pub mod embedded_impl;
pub mod endpoint;
pub mod engine;
pub mod enrollment;
pub mod enrollment_candidate;
mod enrollment_exchange;
pub mod enrollment_member_authority;
mod enrollment_member_renewal;
pub mod enrollment_network;
pub mod enrollment_offer;
pub mod enrollment_operator;
pub mod enrollment_projection;
pub mod enrollment_reconcile;
mod enrollment_renewal;
pub mod enrollment_rows;
#[cfg(all(feature = "vera", feature = "test-fixtures"))]
pub(crate) use enrollment_store::sign_enrollment_decision;
pub mod enrollment_store;
pub mod error_class;
mod graphql_helpers;
pub mod intervals;
pub mod overlay_binding;
#[cfg(feature = "vera")]
pub mod pairing_stream;
pub mod policy;
pub mod profiles;
pub mod registry;
pub mod templates;
pub mod trait_def;

pub use collection_resolution::{
    resolve_embedded_collection_id, resolve_embedded_collection_name, CollectionNameCache,
};
pub use diff::{
    compute_owned_pairing_diff, compute_pairing_diff, owned_pairing_live_matches, DiffOp,
    PairingActual, PairingApplied, PairingDesired,
};
pub use embedded_impl::EmbeddedRemoteP2pAdmin;
pub use endpoint::{peer_registry_endpoint_upsert_mutation, run_endpoint_heartbeat};
pub use engine::{
    materialize_enrollment_desired_in_txn, merge_layered_desired,
    observe_owned_pairing_live_matches, reconcile_peer_tick, run_pairing_reconciler,
    teardown_owned_replicators_at_endpoint, update_applied_after_success, EnrollmentEndpointEntry,
    GraphqlPairingStateStore, LoadedPairingApplied, PairingStateStore, PairingTickOutcome,
    MAX_CONCURRENT_PEER_PREPARATIONS,
};
pub use enrollment_exchange::consume_renewal_offer;
pub use enrollment_member_renewal::run_client_member_renewals;
pub use enrollment_network::ensure_enrollment_network;
pub use enrollment_offer::{EnrollmentOfferIssuer, EnrollmentOfferStatus};
pub use enrollment_operator::{
    authenticate_operator_command, authenticate_operator_query, consume_operator_nonce,
    decide_operator_command, operator_query_view, sign_operator_command,
};
pub use enrollment_reconcile::{
    enrollment_authority_channel, run_enrollment_reconciler, EnrollmentAuthorityHandle,
    EnrollmentAuthorityOwner, EnrollmentAuthorizationFence, PeerAdmissionAuthority,
};
pub use enrollment_store::{
    ActiveEnrollment, DeniedEnrollment, EnrollmentDecisionOutcome, EnrollmentDecisionRefusal,
    EnrollmentProjection, GraphqlEnrollmentStore, PendingEnrollment,
};
pub use error_class::{classify_remote_admin_error, PairingErrorClass};
pub use policy::{
    client_route_collections, client_route_direction, client_route_id, desired_route_is_applied,
    resolve_template_filters, ClientRouteIdentity, PairingDirection, TransportEndpoint,
    CLIENT_TO_RUNTIME_SUFFIX, RUNTIME_TO_CLIENT_SUFFIX,
};
pub use profiles::{expand_p2p_collection_profile_ids, P2pCollectionProfile};
pub use registry::{
    heartbeat_is_fresh, registry_upsert_mutation, run_registry_heartbeat, RegistryEntry,
    UpsertKind, DEFAULT_NETWORK_ID, REGISTRY_STALE_AFTER,
};
pub use templates::{
    builtin_templates, combine_filters, decode_pairing_filters, equality_filter, filter_conditions,
    read_client_replicated_schema, read_replicated_schema, resolve_template, scope_filter,
    single_string_eq, to_replication_filters, Delivery, DidSource, FilterPredicate, PairingFilters,
    Scope, ScopeTemplate, CLIENT_COLLECTIONS, CLIENT_TEMPLATE, CLIENT_TO_RUNTIME_COLLECTIONS,
    NODE_DIRECTORY_COLLECTION,
};
pub use trait_def::{RemoteP2pAdmin, RemoteP2pAdminError, RemoteP2pAdminResult, RemoteReplicator};

/// Render the parent on the create arm only. Defra makes it immutable.
pub(crate) fn publisher_field(node: &defra_node::Node) -> anyhow::Result<String> {
    Ok(publisher_field_for_id(
        gents_store::local::document_acp::transport_publisher_node(node)?.as_deref(),
    ))
}

fn publisher_field_for_id(id: Option<&str>) -> String {
    id.map(|id| {
        format!(
            "{}: \"{}\",",
            gents_protocol::schemas::PUBLISHER_NODE_ID_FIELD,
            gents_store::graphql::escape_graphql_string(id)
        )
    })
    .unwrap_or_default()
}
