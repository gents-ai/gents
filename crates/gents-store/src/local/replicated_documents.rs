use db::replication_filter::{FieldValues, ReplicationFilter};
use gents_protocol::peer_schema::is_managed_collection;
use gents_protocol::schemas::is_replicated_protocol_collection;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(serde::Deserialize), serde(rename_all = "snake_case"))]
enum Collection {
    Protocol,
    Managed,
    Application,
}

impl Collection {
    fn named(name: &str) -> Self {
        if is_replicated_protocol_collection(name) {
            Self::Protocol
        } else if is_managed_collection(name) {
            Self::Managed
        } else {
            Self::Application
        }
    }

    /// Lean `Identity.ReplicatedDocument.keeps`.
    fn keeps(self) -> bool {
        match self {
            Self::Protocol | Self::Application => true,
            Self::Managed => false,
        }
    }
}

/// Refuses a document another peer sends into a collection Gents owns and
/// does not replicate.
pub(super) struct ReplicatedDocuments;

impl ReplicationFilter for ReplicatedDocuments {
    fn allow_replication(
        &self,
        _collection_id: &str,
        collection_name: &str,
        _doc_id: &str,
        _fields: &FieldValues,
    ) -> bool {
        Collection::named(collection_name).keeps()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_collections_match_the_lean_model() {
        gents_lean_vocab::families::identity_replicated_document_keeps::replay::<Collection>(
            |input| input.collection.keeps(),
        );
    }

    #[test]
    fn every_session_collection_is_created_only_locally() {
        for (name, resource) in gents_protocol::schemas::IDENTITY_POLICY_BINDINGS {
            if matches!(*resource, "children" | "sessions" | "delivered_requests") {
                assert_eq!(Collection::named(name), Collection::Managed, "{name}");
            }
        }
    }
}
