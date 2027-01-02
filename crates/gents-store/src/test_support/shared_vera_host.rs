use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

use crate::identity::{KeyIdentity, NodeIdentity};
use crate::local::document_acp::embedded_vera::{self, Keys, Place, Role};
use crate::local::document_acp::{node_dir, vera_dir, VeraConnection};
use crate::local::store_key::StoreKey;

/// One embedded Vera home, seeded as a home on one device is, whose node
/// serves its JSON-RPC methods on a loopback port the system picks. The
/// client homes of a scenario verify against it (`VeraConnection::Client`).
pub struct SharedEmbeddedVeraHost {
    node: Arc<defra_node::Node>,
    client: VeraConnection,
    _directory: tempfile::TempDir,
}

impl SharedEmbeddedVeraHost {
    pub async fn start() -> anyhow::Result<Self> {
        let directory = tempfile::tempdir()?;
        let data = directory.path().join("data");
        let identity: Arc<dyn NodeIdentity> = Arc::new(KeyIdentity::generate()?);
        let key = StoreKey::from_host(&[53; 32])?;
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
                .with_edge(super::test_edge())
                .data_path(&data)
                .with_node_identity_did(identity.did())
                .with_embedded_vera(config)
                .build()
                .await?,
        );
        let client = embedded_vera::client_connection(&node)
            .ok_or_else(|| anyhow::anyhow!("the host serves no JSON-RPC listener"))?;
        Ok(Self {
            node,
            client,
            _directory: directory,
        })
    }

    /// What a client home keeps of this host.
    pub fn client(&self) -> VeraConnection {
        self.client.clone()
    }

    pub fn node(&self) -> &Arc<defra_node::Node> {
        &self.node
    }

    pub async fn shutdown(self) -> anyhow::Result<()> {
        self.node.shutdown().await?;
        Ok(())
    }
}
