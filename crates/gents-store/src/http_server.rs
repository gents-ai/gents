//! Minimal HTTP router server built on `net::server::serve` and `nuclei`.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::pin;

use axum::Router;
use nuclei::net::TcpListener;

/// Binds a `nuclei` TCP listener on `addr`.
pub async fn bind(addr: SocketAddr) -> io::Result<TcpListener> {
    TcpListener::bind(addr).await
}

/// Binds a `nuclei` TCP listener on an ephemeral IPv4 loopback port.
pub async fn bind_loopback() -> io::Result<(TcpListener, SocketAddr)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    Ok((listener, addr))
}

/// Serves `router` on `listener` via `net::server::serve` using `edge`.
pub async fn serve_router_on(
    listener: TcpListener,
    router: Router,
    edge: edge::Edge,
) -> net::Result<()> {
    let router = router.layer(axum::Extension(edge.clone()));
    net::server::serve(listener, None, router, edge).await
}

/// Serves `router` on `listener` via `net::server::serve`.
pub async fn serve_router(listener: TcpListener, router: Router) -> net::Result<()> {
    let edge = gents_protocol::graphql::process_edge()?;
    serve_router_on(listener, router, edge).await
}

/// Serves `router` on `listener` until `shutdown` resolves, then stops
/// accepting and drains in-flight connections through an isolated `edge::Scope`.
pub async fn serve_router_with_shutdown_on<F>(
    listener: TcpListener,
    router: Router,
    edge: edge::Edge,
    shutdown: F,
) -> net::Result<()>
where
    F: Future<Output = ()> + Send,
{
    let scope = edge.scope();
    let edge = scope.edge().clone();
    let mut serve = pin!(net::server::serve(listener, None, router, edge));
    let mut shutdown = pin!(shutdown);
    nuclei::select! {
        result = serve.as_mut() => return result,
        () = shutdown.as_mut() => {
            scope.close();
        }
    }
    serve.await
}

/// Serves `router` on `listener` until `shutdown` resolves, then stops
/// accepting and drains in-flight connections through an isolated `edge::Scope`.
pub async fn serve_router_with_shutdown<F>(
    listener: TcpListener,
    router: Router,
    shutdown: F,
) -> net::Result<()>
where
    F: Future<Output = ()> + Send,
{
    let edge = gents_protocol::graphql::process_edge()?;
    serve_router_with_shutdown_on(listener, router, edge, shutdown).await
}
