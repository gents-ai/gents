//! One schema change at a time on a node (`tla/SchemaViewAdmission.tla`).

use std::sync::Arc;

use defra_node::Node as EmbeddedNode;
use nuclei::sync::{Mutex, OwnedMutexGuard};

use crate::config_client::ConfigAccess;

#[derive(Default)]
pub(in crate::config_client) struct SchemaChangeGate {
    gate: Arc<Mutex<()>>,
    #[cfg(test)]
    queued: nuclei::sync::Notify,
}

impl SchemaChangeGate {
    pub(in crate::config_client) fn for_node(node: &Arc<EmbeddedNode>) -> Arc<Self> {
        crate::node_extension::attached_or_default::<Self>(node)
    }

    async fn enter(&self) -> OwnedMutexGuard<()> {
        match Arc::clone(&self.gate).try_lock_owned() {
            Ok(held) => held,
            Err(_) => {
                #[cfg(test)]
                self.queued.notify_one();
                Arc::clone(&self.gate).lock_owned().await
            }
        }
    }

    /// Resolves once a caller has found the gate held and waits for it.
    #[cfg(test)]
    pub(super) async fn queued(&self) {
        self.queued.notified().await;
    }
}

/// A node's schema-change window: no other view creation, collection patch or
/// version activation of this owner is decided or published on the node while
/// one is held. The operation that publishes a change takes the window and
/// keeps it until DefraDB returns, so the window outlives a caller dropped
/// while that operation runs.
///
/// External premise (pinned DefraDB `add_view`): a materialized view's cache
/// and a downsample's windows are built before `add_view` returns, so a
/// window held across it covers the copy.
pub(in crate::config_client) struct SchemaChangeWindow {
    _held: Option<OwnedMutexGuard<()>>,
}

impl ConfigAccess {
    /// Enters the schema-change window of the node this access embeds. The
    /// gate is the node's, so an access over HTTP holds none: its decision
    /// and its publication are separate requests to DefraDB's own routes
    /// (`boundary.schema-view.native-view-handler`).
    pub(in crate::config_client) async fn schema_change_window(&self) -> SchemaChangeWindow {
        SchemaChangeWindow {
            _held: match self {
                Self::Local(local) => Some(SchemaChangeGate::for_node(local.node()).enter().await),
                Self::Graphql(_) => None,
            },
        }
    }
}
