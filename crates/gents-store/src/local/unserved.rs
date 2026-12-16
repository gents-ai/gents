//! A store with no listener, no peer and no files: an in-memory node a
//! build opens to run cases that need a database, so nothing they write
//! reaches the home's node.

use std::sync::Arc;

use crate::config_client::{ConfigAccess, ConfigClientError};

pub struct UnservedStore {
    node: Arc<defra_node::Node>,
}

impl UnservedStore {
    pub async fn open() -> Result<Self, ConfigClientError> {
        Ok(Self {
            node: Arc::new(
                defra_node::Node::builder()
                    .with_query_timeout(
                        crate::config_client::EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT,
                    )
                    .build()
                    .await?,
            ),
        })
    }

    /// The store as its node, the only actor in it.
    pub fn access(&self) -> ConfigAccess {
        ConfigAccess::local(self.node.clone())
    }

    pub async fn close(self) -> Result<(), ConfigClientError> {
        Ok(self.node.shutdown().await?)
    }
}
