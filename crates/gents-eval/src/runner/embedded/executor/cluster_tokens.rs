use gents_documents::{cluster_token, cluster_token_nodes, ClusterTokenKind};
use serde_json::Value;

use crate::runner::cluster::EvalCluster;

/// `text` with each cluster token (`gents_documents::cluster_token`) replaced
/// by what it names of its node: the DID, the PINC peer ID or the first PINC
/// listen address; a node without P2P leaves the last two empty.
pub(super) fn expand_cluster_tokens(text: &str, cluster: &EvalCluster) -> String {
    if cluster_token_nodes(text).is_empty() {
        return text.to_owned();
    }
    cluster
        .nodes()
        .iter()
        .enumerate()
        .fold(text.to_owned(), |text, (index, node)| {
            ClusterTokenKind::ALL.iter().fold(text, |text, kind| {
                let bound = match kind {
                    ClusterTokenKind::Did => node.did().to_owned(),
                    ClusterTokenKind::PeerId => node.p2p_peer_id().unwrap_or_default(),
                    ClusterTokenKind::P2pAddr => node
                        .p2p_listen_addresses()
                        .into_iter()
                        .next()
                        .unwrap_or_default(),
                };
                text.replace(&cluster_token(index, *kind), &bound)
            })
        })
}

/// `value` with the cluster tokens of every string value expanded; keys stay
/// literal.
pub(super) fn expand_cluster_tokens_in(value: &Value, cluster: &EvalCluster) -> Value {
    match value {
        Value::String(text) => Value::String(expand_cluster_tokens(text, cluster)),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| expand_cluster_tokens_in(item, cluster))
                .collect(),
        ),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, nested)| (key.clone(), expand_cluster_tokens_in(nested, cluster)))
                .collect(),
        ),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::runner::cluster::{NodeHandle, Scope};
    use crate::test_support::doubles::StaticNodeControl;
    use gents_store::config_client::GraphqlEndpoint;

    fn cluster() -> EvalCluster {
        let node = |did: &str, peer: Option<&str>, addresses: &[&str]| {
            let control = StaticNodeControl {
                node_did: did.to_owned(),
                p2p_peer_id: peer.map(str::to_owned),
                p2p_listen_addresses: addresses
                    .iter()
                    .map(|address| (*address).to_owned())
                    .collect(),
                ..Default::default()
            };
            NodeHandle::new(GraphqlEndpoint::anonymous(""), Box::new(control))
        };
        EvalCluster::new(
            vec![
                node(
                    "did:key:zero",
                    Some("peer-0"),
                    &["peer-0@127.0.0.1:50000", "peer-0@10.0.0.1:50000"],
                ),
                node("did:key:one", Some("peer-1"), &["peer-1@127.0.0.1:50001"]),
                node("did:key:two", None, &[]),
            ],
            Scope::Dedicated,
        )
        .unwrap()
    }

    #[test]
    fn each_nodes_did_peer_id_and_first_address_replace_their_tokens() {
        let cluster = cluster();
        assert_eq!(
            expand_cluster_tokens(
                "$node_0_did $node_1_did | $node_0_peer_id $node_1_peer_id | $node_0_p2p_addr $node_1_p2p_addr",
                &cluster
            ),
            "did:key:zero did:key:one | peer-0 peer-1 | peer-0@127.0.0.1:50000 peer-1@127.0.0.1:50001"
        );
    }

    #[test]
    fn a_node_without_p2p_expands_to_nothing_and_other_text_is_untouched() {
        let cluster = cluster();
        assert_eq!(
            expand_cluster_tokens("[$node_2_peer_id][$node_2_p2p_addr]", &cluster),
            "[][]"
        );
        for untouched in ["$trial $session", "$node_3_did", "plain"] {
            assert_eq!(expand_cluster_tokens(untouched, &cluster), untouched);
        }
    }

    #[test]
    fn only_string_values_of_a_document_are_expanded() {
        assert_eq!(
            expand_cluster_tokens_in(
                &json!({"$node_0_did": ["$node_1_did", 7, {"peer": {"_eq": "$node_1_peer_id"}}]}),
                &cluster()
            ),
            json!({"$node_0_did": ["did:key:one", 7, {"peer": {"_eq": "peer-1"}}]})
        );
    }
}
