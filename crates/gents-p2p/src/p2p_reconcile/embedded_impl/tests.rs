mod fixtures;
mod operations;
mod replication;

use std::net::SocketAddr;

use super::*;
use crate::p2p_reconcile::{combine_filters, equality_filter};
use defra_node::PincConfig;
use defra_p2p_adapter::P2pDocumentRequest;
use gents_store::graphql::escape_graphql_string;
use gents_store::identity::{KeyIdentity, NodeIdentity};
use gents_store::schema::ensure_runtime_schemas;

#[test]
fn native_unauthorized_error_stays_typed() {
    let error = map_p2p_error(
        "sync_branchable_collection",
        P2PError::Unauthorized("denied".into()),
    );
    assert!(matches!(error, RemoteP2pAdminError::RemoteUnauthorized));
}

#[nuclei::test]
async fn protocol_allowlist_rejects_local_data_before_transport() {
    let node = Arc::new(
        gents_store::test_support::node_builder()
            .build()
            .await
            .unwrap(),
    );
    let admin = EmbeddedRemoteP2pAdmin::new(node);
    let admitted = |name: &str| {
        admin
            .require_protocol_collections(&[name.to_owned()])
            .is_ok()
    };
    let cases = gents_lean_vocab::families::agent_identity_replication_admission::cases();
    for case in &cases {
        let name = case.input.collection.as_str();
        let replicates = admitted(name);
        if !replicates && gents_protocol::peer_schema::is_managed_collection(name) {
            let result = admin
                .add_replicator(&[], &[name.to_owned()], &PairingFilters::new())
                .await;
            assert!(
                matches!(result, Err(RemoteP2pAdminError::RuntimeLocalCollection(collection)) if collection == name)
            );
        }
        case.check(
            gents_lean_vocab::families::agent_identity_replication_admission::LocalityOutput {
                replicates,
            },
        );
    }
    for name in gents_protocol::schemas::ALL_COLLECTION_NAMES
        .iter()
        .copied()
    {
        if admitted(name) {
            assert!(
                cases.iter().any(|case| case.input.collection == name),
                "{name} is admitted without a modeled protocol collection"
            );
            continue;
        }
        let result = admin
            .add_replicator(&[], &[name.to_owned()], &PairingFilters::new())
            .await;
        assert!(
            matches!(result, Err(RemoteP2pAdminError::RuntimeLocalCollection(collection)) if collection == name)
        );
    }
}
