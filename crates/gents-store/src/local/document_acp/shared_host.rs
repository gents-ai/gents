use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

use super::embedded_vera::{self, Keys, Place, Role};
use super::{node_dir, vera_dir, DocumentAcpError, VeraConnection};
use crate::drop_cleanup::DropCleanup;
use crate::identity::{IdentityError, KeyIdentity, NodeIdentity};
use crate::local::store_key::StoreKey;

#[derive(Debug, thiserror::Error)]
pub enum SharedHostError {
    #[error("creating the shared Vera host's directory")]
    Directory(#[source] std::io::Error),
    #[error(transparent)]
    Identity(#[from] IdentityError),
    #[error(transparent)]
    Vera(#[from] DocumentAcpError),
    #[error(transparent)]
    Node(#[from] defra_node::Error),
    #[error("the shared Vera host serves no JSON-RPC listener")]
    NoListener,
    #[error("the runtime stopped before the shared Vera host did")]
    RuntimeStopped,
}

/// One embedded Vera home, seeded as a home on one device is, whose node
/// serves its JSON-RPC methods on a loopback port the system picks. The
/// client homes of one owner verify against it (`VeraConnection::Client`).
/// Its identity, store key and directory live only as long as the host:
/// dropping it stops its node on the runtime it was started on, then gives
/// back its signing key and deletes its directory.
pub struct SharedEmbeddedVeraHost {
    running: Option<Running>,
    client: VeraConnection,
    cleanup: DropCleanup,
}

/// Dropped in field order once the node stopped: the node, its signing key,
/// then the directory its store lives in.
struct Running {
    node: Arc<defra_node::Node>,
    _signing: defra_core::signing::IdentityHold,
    _directory: tempfile::TempDir,
}

impl Running {
    async fn stop(self) -> Result<(), defra_node::Error> {
        self.node.shutdown().await
    }
}

impl SharedEmbeddedVeraHost {
    pub async fn start(edge: edge::Edge) -> Result<Self, SharedHostError> {
        let directory = tempfile::tempdir().map_err(SharedHostError::Directory)?;
        let data = directory.path().join("data");
        let (identity, signing) = KeyIdentity::generate_held()?;
        let identity: Arc<dyn NodeIdentity> = Arc::new(identity);
        let key = StoreKey::generate();
        let config = embedded_vera::config(
            &Place {
                node_dir: &node_dir(&data),
                root: &vera_dir(&data),
                listen: None,
                dialable: None,
                rpc_listen: Some(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))),
            },
            None,
            false,
            &key,
            &identity,
            Role::Active {
                keys: Keys::New(Box::new(embedded_vera::new_device()?)),
                record: None,
            },
            &[],
        )?;
        let node = Arc::new(
            defra_node::Node::builder()
                .with_edge(edge.clone())
                .data_path(&data)
                .with_node_identity_did(identity.did())
                .with_embedded_vera(config)
                .build()
                .await?,
        );
        let running = Running {
            node,
            _signing: signing,
            _directory: directory,
        };
        let Some(client) = embedded_vera::client_connection(&running.node) else {
            if let Err(error) = running.stop().await {
                tracing::warn!(
                    error = %gents_protocol::error_chain::ErrorChain(&error),
                    "a shared Vera host without a JSON-RPC listener did not stop cleanly"
                );
            }
            return Err(SharedHostError::NoListener);
        };
        Ok(Self {
            running: Some(running),
            client,
            cleanup: DropCleanup::on(edge),
        })
    }

    /// What a client home keeps of this host.
    pub fn client(&self) -> VeraConnection {
        self.client.clone()
    }

    #[cfg(test)]
    pub(crate) fn node(&self) -> &Arc<defra_node::Node> {
        &self
            .running
            .as_ref()
            .expect("a host that was not shut down")
            .node
    }

    /// Stops the node on the host's runtime and reports how it stopped. The
    /// stop runs to its end even when this future is dropped first.
    pub async fn shutdown(mut self) -> Result<(), SharedHostError> {
        let Some(running) = self.running.take() else {
            return Ok(());
        };
        let (stopped, stop) = nuclei::sync::oneshot::channel();
        self.cleanup.spawn(async move {
            let _ = stopped.send(running.stop().await);
        });
        stop.await
            .map_err(|_| SharedHostError::RuntimeStopped)?
            .map_err(SharedHostError::Node)
    }
}

impl Drop for SharedEmbeddedVeraHost {
    fn drop(&mut self) {
        let Some(running) = self.running.take() else {
            return;
        };
        self.cleanup.spawn(async move {
            if let Err(error) = running.stop().await {
                tracing::warn!(
                    error = %gents_protocol::error_chain::ErrorChain(&error),
                    "a dropped shared Vera host did not stop cleanly"
                );
            }
        });
    }
}
