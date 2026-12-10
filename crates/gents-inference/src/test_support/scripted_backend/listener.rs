use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use futures_io::{AsyncRead, AsyncWrite};
use nuclei::net::{TcpListener, TcpStream};
use rapidhash::RapidHashMap;

/// The connections the backend holds open, by peer, so a scripted response
/// can end the one its request arrived on, and how many it has accepted.
#[derive(Clone, Default)]
pub(super) struct Connections(Arc<Tracked>);

#[derive(Default)]
struct Tracked {
    open: Mutex<RapidHashMap<SocketAddr, Arc<AtomicBool>>>,
    accepted: AtomicUsize,
}

impl Connections {
    /// Every later read or write on the peer's connection fails, so the
    /// server drops it without answering.
    pub(super) fn close(&self, peer: SocketAddr) {
        if let Some(closed) = self.lock().get(&peer) {
            closed.store(true, Ordering::SeqCst);
        }
    }

    pub(super) fn accepted(&self) -> usize {
        self.0.accepted.load(Ordering::SeqCst)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RapidHashMap<SocketAddr, Arc<AtomicBool>>> {
        self.0
            .open
            .lock()
            .expect("scripted backend connections mutex poisoned")
    }
}

pub(super) struct TrackedListener {
    inner: TcpListener,
    connections: Connections,
}

impl TrackedListener {
    pub(super) fn new(inner: TcpListener, connections: Connections) -> Self {
        Self { inner, connections }
    }

    pub(super) async fn accept(&self) -> io::Result<(TrackedStream, SocketAddr)> {
        let (stream, peer) = self.inner.accept().await?;
        let closed = Arc::new(AtomicBool::new(false));
        self.connections.lock().insert(peer, closed.clone());
        self.connections.0.accepted.fetch_add(1, Ordering::SeqCst);
        let stream = TrackedStream {
            inner: stream,
            peer,
            closed,
            connections: self.connections.clone(),
        };
        Ok((stream, peer))
    }
}

pub(super) struct TrackedStream {
    inner: TcpStream,
    peer: SocketAddr,
    closed: Arc<AtomicBool>,
    connections: Connections,
}

impl TrackedStream {
    fn check(&self) -> io::Result<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "scripted backend closed the connection",
            ));
        }
        Ok(())
    }
}

impl Drop for TrackedStream {
    fn drop(&mut self) {
        self.connections.lock().remove(&self.peer);
    }
}

impl AsyncRead for TrackedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        self.check()?;
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for TrackedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.check()?;
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.check()?;
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_close(cx)
    }
}

/// The peer a request arrived from.
#[derive(Clone, Copy, Debug)]
pub(super) struct PeerAddr(pub(super) SocketAddr);
