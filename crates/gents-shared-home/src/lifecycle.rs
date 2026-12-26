use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use futures::FutureExt as _;
use gents_store::identity::NodeIdentity;
use gents_store::local::document_acp::{
    Deployment, DocumentAcpError, ListenAsk, SharedHomeLifecycle, VeraConnection,
};
use gents_store::local::store_key::StoreKey;

type Result<T> = std::result::Result<T, DocumentAcpError>;

struct SharedHomeDriver<F>(F);

/// The production [`SharedHomeLifecycle`] implementation for opening shared
/// embedded-Vera homes through `gents-store`.
pub fn lifecycle() -> Arc<dyn SharedHomeLifecycle> {
    observing_moves(|_| {})
}

pub(crate) fn observing_moves<F>(kept: F) -> Arc<dyn SharedHomeLifecycle>
where
    F: Fn(SocketAddr) + Clone + Send + Sync + 'static,
{
    Arc::new(SharedHomeDriver(kept))
}

impl<F> SharedHomeLifecycle for SharedHomeDriver<F>
where
    F: Fn(SocketAddr) + Clone + Send + Sync + 'static,
{
    fn starting_connection(&self, deployment: &Deployment) -> VeraConnection {
        crate::role::starting(deployment)
    }

    fn listen_address(
        &self,
        deployment: &Deployment,
        own_node: &str,
        ask: ListenAsk,
    ) -> Option<SocketAddr> {
        let _ = own_node;
        #[cfg(feature = "vera")]
        {
            Some(crate::reach::listener(
                deployment.listen,
                deployment.interface,
                ask,
            ))
        }
        #[cfg(not(feature = "vera"))]
        {
            let _ = ask;
            deployment.listen
        }
    }

    fn restarts_fresh<'a>(
        &'a self,
        data: &'a Path,
        own_node: &'a str,
    ) -> futures::future::BoxFuture<'a, Result<bool>> {
        let (data, own_node) = (data.to_owned(), own_node.to_owned());
        nuclei::task::spawn_blocking(move || {
            crate::reach::restarts_fresh_after_refusal(&data, &own_node)
        })
        .boxed()
    }

    fn await_port<'a>(
        &'a self,
        data: &'a Path,
        own_node: &'a str,
    ) -> futures::future::BoxFuture<'a, Result<()>> {
        #[cfg(feature = "vera")]
        {
            crate::reach::await_port(data, own_node).boxed()
        }
        #[cfg(not(feature = "vera"))]
        {
            let _ = (data, own_node);
            async { Ok(()) }.boxed()
        }
    }

    fn on_node_started<'a>(
        &'a self,
        data: &'a Path,
        node: &'a Arc<defra_node::Node>,
    ) -> futures::future::BoxFuture<'a, Result<()>> {
        #[cfg(feature = "vera")]
        {
            async move {
                crate::reach::keep_bound(data, node).await?;
                crate::reach::keep_moved_active(node, self.0.clone());
                Ok(())
            }
            .boxed()
        }
        #[cfg(not(feature = "vera"))]
        {
            let _ = (data, node);
            async { Ok(()) }.boxed()
        }
    }

    fn settle_refused<'a>(
        &'a self,
        data: &'a Path,
        key: &'a StoreKey,
        node: &'a Arc<dyn NodeIdentity>,
        error: &'a defra_node::Error,
    ) -> futures::future::BoxFuture<'a, Result<bool>> {
        #[cfg(feature = "vera")]
        {
            crate::role::settle_refused(data, key, node, error).boxed()
        }
        #[cfg(not(feature = "vera"))]
        {
            let _ = (data, key, node, error);
            async { Ok(false) }.boxed()
        }
    }

    fn settle_started<'a>(&'a self, data: &'a Path) -> futures::future::BoxFuture<'a, Result<()>> {
        #[cfg(feature = "vera")]
        {
            crate::switch::run_blocking_record(data, crate::role::settle_started).boxed()
        }
        #[cfg(not(feature = "vera"))]
        {
            let _ = data;
            async { Ok(()) }.boxed()
        }
    }

    fn settle_learned_holder<'a>(
        &'a self,
        data: &'a Path,
        key: &'a StoreKey,
        node: &'a Arc<dyn NodeIdentity>,
    ) -> futures::future::BoxFuture<'a, Result<bool>> {
        #[cfg(feature = "vera")]
        {
            crate::role::settle_learned_holder(data, key, node).boxed()
        }
        #[cfg(not(feature = "vera"))]
        {
            let _ = (data, key, node);
            async { Ok(false) }.boxed()
        }
    }
}
