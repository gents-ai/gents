use std::sync::{Arc, RwLock};

use defra_node::Node as EmbeddedNode;
use rapidhash::RapidHashMap;

use super::{RemoteP2pAdminError, RemoteP2pAdminResult};

/// Per-admin memoization of DefraDB `collection_id -> collection_name`.
/// DefraDB preserves `collection_id` across schema patches, and unknown IDs
/// are not negative-cached so newly added collections remain discoverable.
#[derive(Clone, Default)]
pub struct CollectionNameCache {
    by_id: Arc<RwLock<RapidHashMap<String, String>>>,
}

impl CollectionNameCache {
    pub fn resolve_name(
        &self,
        node: &EmbeddedNode,
        token: &str,
    ) -> RemoteP2pAdminResult<Option<String>> {
        if let Some(name) = self
            .by_id
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(token)
            .cloned()
        {
            return Ok(Some(name));
        }

        match node.get_collection(token) {
            Ok(Some(definition)) => {
                self.by_id
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(definition.collection_id, definition.name.clone());
                return Ok(Some(definition.name));
            }
            Ok(None) => {}
            Err(error) => {
                return Err(RemoteP2pAdminError::LocalError(format!(
                    "resolve_collection_name({token}) as name: {error}"
                )));
            }
        }

        let names = node.list_collections().map_err(|error| {
            RemoteP2pAdminError::LocalError(format!("list_collections for id {token}: {error}"))
        })?;
        let mut discovered = Vec::with_capacity(names.len());
        let mut matched = None;
        for name in names {
            match node.get_collection(&name) {
                Ok(Some(definition)) => {
                    if definition.collection_id == token {
                        matched = Some(definition.name.clone());
                    }
                    discovered.push((definition.collection_id, definition.name));
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(
                        collection_name = %name,
                        %error,
                        "resolve_collection_name failed to fetch a collection definition"
                    );
                }
            }
        }
        if !discovered.is_empty() {
            let mut cache = self
                .by_id
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for (id, name) in discovered {
                cache.insert(id, name);
            }
        }
        Ok(matched)
    }

    #[cfg(test)]
    pub(crate) fn contains_id(&self, id: &str) -> bool {
        self.by_id
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains_key(id)
    }
}

pub fn resolve_embedded_collection_id(
    node: &EmbeddedNode,
    name: &str,
) -> RemoteP2pAdminResult<Option<String>> {
    match node.get_collection(name) {
        Ok(Some(definition)) => Ok(Some(definition.collection_id)),
        Ok(None) => Ok(None),
        Err(error) => Err(RemoteP2pAdminError::LocalError(format!(
            "resolve_collection_id({name}): {error}"
        ))),
    }
}

pub fn resolve_embedded_collection_name(
    node: &EmbeddedNode,
    token: &str,
) -> RemoteP2pAdminResult<Option<String>> {
    CollectionNameCache::default().resolve_name(node, token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[nuclei::test]
    async fn collection_name_cache_populates_and_discovers_new_collections() {
        let node = gents_store::test_support::node_builder()
            .build()
            .await
            .unwrap();
        node.add_collection("type AlphaCache { name: String } type BetaCache { name: String }")
            .await
            .unwrap();
        let alpha = node.get_collection("AlphaCache").unwrap().unwrap();
        let beta = node.get_collection("BetaCache").unwrap().unwrap();

        let cache = CollectionNameCache::default();
        assert!(!cache.contains_id(&alpha.collection_id));
        assert_eq!(
            cache.resolve_name(&node, "missing-id").unwrap(),
            None,
            "missing collection id must not fail or negative-cache"
        );
        assert!(cache.contains_id(&alpha.collection_id));
        assert!(cache.contains_id(&beta.collection_id));

        assert_eq!(
            cache.resolve_name(&node, &alpha.collection_id).unwrap(),
            Some("AlphaCache".to_string())
        );
        assert_eq!(
            cache.resolve_name(&node, &beta.collection_id).unwrap(),
            Some("BetaCache".to_string())
        );

        node.add_collection("type GammaCache { name: String }")
            .await
            .unwrap();
        let gamma = node.get_collection("GammaCache").unwrap().unwrap();
        assert!(!cache.contains_id(&gamma.collection_id));
        assert_eq!(
            cache.resolve_name(&node, &gamma.collection_id).unwrap(),
            Some("GammaCache".to_string())
        );
        assert!(cache.contains_id(&gamma.collection_id));

        node.shutdown().await.unwrap();
    }
}
