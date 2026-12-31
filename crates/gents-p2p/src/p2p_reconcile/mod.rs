mod collection_resolution;
pub mod collections;
pub mod embedded_impl;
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
pub mod enrollment_store;
pub mod intervals;
pub mod peer_admission;
pub mod peer_replicator;
pub mod trait_def;

#[cfg(test)]
mod native_replication_tests;

pub use collection_resolution::{
    resolve_embedded_collection_id, resolve_embedded_collection_name, CollectionNameCache,
};
pub use collections::{
    combine_filters, equality_filter, filter_conditions, live_filter_predicate,
    read_client_replicated_schema, read_replicated_schema, to_replication_filters, FilterPredicate,
    PairingFilters, CLIENT_PROFILE,
};
pub use embedded_impl::EmbeddedRemoteP2pAdmin;
pub use enrollment_exchange::consume_renewal_offer;
pub use enrollment_member_renewal::run_client_member_renewals;
pub use enrollment_network::ensure_enrollment_network;
pub use enrollment_offer::{EnrollmentOfferIssuer, EnrollmentOfferStatus};
pub use enrollment_operator::{
    authenticate_operator_candidate_request, authenticate_operator_command,
    authenticate_operator_query, consume_operator_nonce, decide_operator_command,
    operator_query_view, sign_operator_command,
};
pub use enrollment_reconcile::{
    enrollment_authority_channel, run_enrollment_reconciler, EnrollmentAuthorityHandle,
    EnrollmentAuthorityOwner, PeerAdmissionAuthority,
};
pub use enrollment_store::{
    ActiveEnrollment, DeniedEnrollment, EnrollmentDecisionOutcome, EnrollmentDecisionRefusal,
    EnrollmentProjection, ExpiredEnrollment, GraphqlEnrollmentStore, PendingEnrollment,
};
pub use peer_admission::run_peer_admission;
pub use peer_replicator::{HeldPeerReplicator, PeerReplicators};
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
