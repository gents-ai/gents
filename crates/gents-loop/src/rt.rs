#[cfg(not(target_arch = "wasm32"))]
pub(crate) use nuclei::{select, sync, task, time};

#[cfg(target_arch = "wasm32")]
pub(crate) use wasm::{sync, task, time};

#[cfg(target_arch = "wasm32")]
#[macro_export]
#[doc(hidden)]
macro_rules! __wasm_select {
    (biased; $p1:pat = $e1:expr => $b1:block $(,)? $p2:pat = $e2:expr => $b2:expr $(,)?) => {
        $crate::__wasm_select!(@two $p1 = $e1 => { $b1 }, $p2 = $e2 => { $b2 })
    };
    (biased; $p1:pat = $e1:expr => $b1:expr, $p2:pat = $e2:expr => $b2:expr $(,)?) => {
        $crate::__wasm_select!(@two $p1 = $e1 => { $b1 }, $p2 = $e2 => { $b2 })
    };
    (biased; $p1:pat = $e1:expr => $b1:block $(,)? $p2:pat = $e2:expr => $b2:block $(,)? $p3:pat = $e3:expr => $b3:expr $(,)?) => {
        $crate::__wasm_select!(@three $p1 = $e1 => { $b1 }, $p2 = $e2 => { $b2 }, $p3 = $e3 => { $b3 })
    };
    (biased; $p1:pat = $e1:expr => $b1:expr, $p2:pat = $e2:expr => $b2:expr, $p3:pat = $e3:expr => $b3:expr $(,)?) => {
        $crate::__wasm_select!(@three $p1 = $e1 => { $b1 }, $p2 = $e2 => { $b2 }, $p3 = $e3 => { $b3 })
    };
    ($p1:pat = $e1:expr => $b1:expr, Some($p2:ident) = $e2:expr => $b2:expr $(,)?) => {{
        let mut f1 = std::pin::pin!($e1);
        let mut f2 = std::pin::pin!($e2);
        let mut second_done = false;
        let outcome = std::future::poll_fn(|cx| {
            if let std::task::Poll::Ready(v) = std::future::Future::poll(f1.as_mut(), cx) {
                return std::task::Poll::Ready(futures::future::Either::Left(v));
            }
            if !second_done {
                if let std::task::Poll::Ready(v) = std::future::Future::poll(f2.as_mut(), cx) {
                    if let Some(v) = v {
                        return std::task::Poll::Ready(futures::future::Either::Right(v));
                    }
                    second_done = true;
                }
            }
            std::task::Poll::Pending
        })
        .await;
        match outcome {
            futures::future::Either::Left($p1) => $b1,
            futures::future::Either::Right($p2) => $b2,
        }
    }};
    (Some($p1:ident) = $e1:expr => $b1:expr, $p2:pat = $e2:expr => $b2:expr $(,)?) => {{
        let mut f1 = std::pin::pin!($e1);
        let mut f2 = std::pin::pin!($e2);
        let mut first_done = false;
        let outcome = std::future::poll_fn(|cx| {
            if !first_done {
                if let std::task::Poll::Ready(v) = std::future::Future::poll(f1.as_mut(), cx) {
                    if let Some(v) = v {
                        return std::task::Poll::Ready(futures::future::Either::Left(v));
                    }
                    first_done = true;
                }
            }
            if let std::task::Poll::Ready(v) = std::future::Future::poll(f2.as_mut(), cx) {
                return std::task::Poll::Ready(futures::future::Either::Right(v));
            }
            std::task::Poll::Pending
        })
        .await;
        match outcome {
            futures::future::Either::Left($p1) => $b1,
            futures::future::Either::Right($p2) => $b2,
        }
    }};
    ($p1:pat = $e1:expr => $b1:expr, $p2:pat = $e2:expr => $b2:expr $(,)?) => {
        $crate::__wasm_select!(@two $p1 = $e1 => { $b1 }, $p2 = $e2 => { $b2 })
    };
    (@two $p1:pat = $e1:expr => $b1:block, $p2:pat = $e2:expr => $b2:block) => {{
        let mut f1 = std::pin::pin!($e1);
        let mut f2 = std::pin::pin!($e2);
        let outcome = std::future::poll_fn(|cx| {
            if let std::task::Poll::Ready(v) = std::future::Future::poll(f1.as_mut(), cx) {
                return std::task::Poll::Ready(futures::future::Either::Left(v));
            }
            if let std::task::Poll::Ready(v) = std::future::Future::poll(f2.as_mut(), cx) {
                return std::task::Poll::Ready(futures::future::Either::Right(v));
            }
            std::task::Poll::Pending
        })
        .await;
        match outcome {
            futures::future::Either::Left($p1) => $b1,
            futures::future::Either::Right($p2) => $b2,
        }
    }};
    (@three $p1:pat = $e1:expr => $b1:block, $p2:pat = $e2:expr => $b2:block, $p3:pat = $e3:expr => $b3:block) => {{
        enum Three<A, B, C> {
            A(A),
            B(B),
            C(C),
        }
        let mut f1 = std::pin::pin!($e1);
        let mut f2 = std::pin::pin!($e2);
        let mut f3 = std::pin::pin!($e3);
        let outcome = std::future::poll_fn(|cx| {
            if let std::task::Poll::Ready(v) = std::future::Future::poll(f1.as_mut(), cx) {
                return std::task::Poll::Ready(Three::A(v));
            }
            if let std::task::Poll::Ready(v) = std::future::Future::poll(f2.as_mut(), cx) {
                return std::task::Poll::Ready(Three::B(v));
            }
            if let std::task::Poll::Ready(v) = std::future::Future::poll(f3.as_mut(), cx) {
                return std::task::Poll::Ready(Three::C(v));
            }
            std::task::Poll::Pending
        })
        .await;
        match outcome {
            Three::A($p1) => $b1,
            Three::B($p2) => $b2,
            Three::C($p3) => $b3,
        }
    }};
}

#[cfg(target_arch = "wasm32")]
pub(crate) use crate::__wasm_select as select;

#[cfg(target_arch = "wasm32")]
mod wasm {
    pub mod sync {
        pub use futures::lock::Mutex;

        pub mod oneshot {
            use std::future::Future;
            use std::pin::Pin;
            use std::task::{Context, Poll};

            pub use futures::channel::oneshot::Canceled as RecvError;

            #[derive(Debug)]
            pub struct Sender<T>(futures::channel::oneshot::Sender<T>);
            #[derive(Debug)]
            pub struct Receiver<T>(futures::channel::oneshot::Receiver<T>);

            pub fn channel<T>() -> (Sender<T>, Receiver<T>) {
                let (tx, rx) = futures::channel::oneshot::channel();
                (Sender(tx), Receiver(rx))
            }

            impl<T> Sender<T> {
                pub fn send(self, value: T) -> Result<(), T> {
                    self.0.send(value)
                }
            }

            #[derive(Debug)]
            pub enum TryRecvError {
                Empty,
                Closed,
            }

            impl<T> Receiver<T> {
                pub fn try_recv(&mut self) -> Result<T, TryRecvError> {
                    match self.0.try_recv() {
                        Ok(Some(value)) => Ok(value),
                        Ok(None) => Err(TryRecvError::Empty),
                        Err(_) => Err(TryRecvError::Closed),
                    }
                }
            }

            impl<T> Future for Receiver<T> {
                type Output = Result<T, RecvError>;

                fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
                    Pin::new(&mut self.0).poll(cx)
                }
            }
        }

        pub mod mpsc {
            use std::collections::VecDeque;
            use std::sync::{Arc, Mutex};
            use std::task::{Context, Poll, Waker};

            #[derive(Debug)]
            pub struct SendError<T>(pub T);

            #[derive(Debug)]
            pub enum TryRecvError {
                Empty,
                Disconnected,
            }

            struct BoundedState<T> {
                queue: VecDeque<T>,
                reserved: usize,
                capacity: usize,
                closed: bool,
                senders: usize,
                recv_waker: Option<Waker>,
                send_wakers: Vec<Waker>,
            }

            pub struct Sender<T>(Arc<Mutex<BoundedState<T>>>);

            impl<T> Clone for Sender<T> {
                fn clone(&self) -> Self {
                    self.0.lock().unwrap().senders += 1;
                    Self(Arc::clone(&self.0))
                }
            }

            impl<T> Drop for Sender<T> {
                fn drop(&mut self) {
                    let mut state = self.0.lock().unwrap();
                    state.senders = state.senders.saturating_sub(1);
                    if state.senders == 0 {
                        if let Some(waker) = state.recv_waker.take() {
                            waker.wake();
                        }
                    }
                }
            }

            pub struct Receiver<T>(Arc<Mutex<BoundedState<T>>>);

            impl<T> Drop for Receiver<T> {
                fn drop(&mut self) {
                    let mut state = self.0.lock().unwrap();
                    state.closed = true;
                    for waker in state.send_wakers.drain(..) {
                        waker.wake();
                    }
                }
            }

            pub struct Permit<'a, T> {
                state: &'a Arc<Mutex<BoundedState<T>>>,
                consumed: bool,
            }

            impl<T> Permit<'_, T> {
                pub fn send(mut self, value: T) {
                    self.consumed = true;
                    let mut state = self.state.lock().unwrap();
                    state.reserved = state.reserved.saturating_sub(1);
                    if !state.closed {
                        state.queue.push_back(value);
                        if let Some(waker) = state.recv_waker.take() {
                            waker.wake();
                        }
                    }
                }
            }

            impl<T> Drop for Permit<'_, T> {
                fn drop(&mut self) {
                    if !self.consumed {
                        let mut state = self.state.lock().unwrap();
                        state.reserved = state.reserved.saturating_sub(1);
                        for waker in state.send_wakers.drain(..) {
                            waker.wake();
                        }
                    }
                }
            }

            pub struct PermitIterator<'a, T> {
                state: &'a Arc<Mutex<BoundedState<T>>>,
                remaining: usize,
            }

            impl<'a, T> Iterator for PermitIterator<'a, T> {
                type Item = Permit<'a, T>;

                fn next(&mut self) -> Option<Self::Item> {
                    if self.remaining == 0 {
                        return None;
                    }
                    self.remaining -= 1;
                    Some(Permit {
                        state: self.state,
                        consumed: false,
                    })
                }
            }

            impl<T> Drop for PermitIterator<'_, T> {
                fn drop(&mut self) {
                    if self.remaining > 0 {
                        let mut state = self.state.lock().unwrap();
                        state.reserved = state.reserved.saturating_sub(self.remaining);
                        for waker in state.send_wakers.drain(..) {
                            waker.wake();
                        }
                    }
                }
            }

            pub fn channel<T>(capacity: usize) -> (Sender<T>, Receiver<T>) {
                let state = Arc::new(Mutex::new(BoundedState {
                    queue: VecDeque::new(),
                    reserved: 0,
                    capacity,
                    closed: false,
                    senders: 1,
                    recv_waker: None,
                    send_wakers: Vec::new(),
                }));
                (Sender(Arc::clone(&state)), Receiver(state))
            }

            impl<T> Sender<T> {
                pub async fn reserve_many(
                    &self,
                    n: usize,
                ) -> Result<PermitIterator<'_, T>, SendError<()>> {
                    futures::future::poll_fn(|cx| {
                        let mut state = self.0.lock().unwrap();
                        if state.closed {
                            return Poll::Ready(Err(SendError(())));
                        }
                        if state.queue.len() + state.reserved + n <= state.capacity {
                            state.reserved += n;
                            return Poll::Ready(Ok(PermitIterator {
                                state: &self.0,
                                remaining: n,
                            }));
                        }
                        state.send_wakers.push(cx.waker().clone());
                        Poll::Pending
                    })
                    .await
                }
            }

            impl<T> Receiver<T> {
                pub fn try_recv(&mut self) -> Result<T, TryRecvError> {
                    let mut state = self.0.lock().unwrap();
                    if let Some(value) = state.queue.pop_front() {
                        for waker in state.send_wakers.drain(..) {
                            waker.wake();
                        }
                        return Ok(value);
                    }
                    if state.senders == 0 {
                        Err(TryRecvError::Disconnected)
                    } else {
                        Err(TryRecvError::Empty)
                    }
                }

                pub fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<T>> {
                    let mut state = self.0.lock().unwrap();
                    if let Some(value) = state.queue.pop_front() {
                        for waker in state.send_wakers.drain(..) {
                            waker.wake();
                        }
                        return Poll::Ready(Some(value));
                    }
                    if state.senders == 0 {
                        Poll::Ready(None)
                    } else {
                        state.recv_waker = Some(cx.waker().clone());
                        Poll::Pending
                    }
                }
            }

            pub struct UnboundedSender<T>(futures::channel::mpsc::UnboundedSender<T>);
            pub struct UnboundedReceiver<T>(futures::channel::mpsc::UnboundedReceiver<T>);

            impl<T> Clone for UnboundedSender<T> {
                fn clone(&self) -> Self {
                    Self(self.0.clone())
                }
            }

            pub fn unbounded_channel<T>() -> (UnboundedSender<T>, UnboundedReceiver<T>) {
                let (tx, rx) = futures::channel::mpsc::unbounded();
                (UnboundedSender(tx), UnboundedReceiver(rx))
            }

            impl<T> UnboundedSender<T> {
                pub fn send(&self, value: T) -> Result<(), SendError<T>> {
                    self.0
                        .unbounded_send(value)
                        .map_err(|err| SendError(err.into_inner()))
                }
            }

            impl<T> UnboundedReceiver<T> {
                pub async fn recv(&mut self) -> Option<T> {
                    futures::StreamExt::next(&mut self.0).await
                }
            }
        }

        pub mod watch {
            use std::sync::{Arc, Mutex};
            use std::task::Waker;

            #[derive(Debug)]
            struct State<T> {
                value: T,
                version: u64,
                wakers: Vec<Waker>,
            }

            #[derive(Debug)]
            pub struct Sender<T>(Arc<Mutex<State<T>>>);

            #[derive(Debug, Clone)]
            pub struct Receiver<T> {
                state: Arc<Mutex<State<T>>>,
            }

            impl<T> Default for Sender<T>
            where
                T: Default,
            {
                fn default() -> Self {
                    Self(Arc::new(Mutex::new(State {
                        value: T::default(),
                        version: 0,
                        wakers: Vec::new(),
                    })))
                }
            }

            impl<T> Sender<T> {
                pub fn send_modify<F>(&self, mut modify: F)
                where
                    F: FnMut(&mut T),
                {
                    let mut state = self.0.lock().unwrap();
                    modify(&mut state.value);
                    state.version = state.version.wrapping_add(1);
                    for waker in state.wakers.drain(..) {
                        waker.wake();
                    }
                }

                pub fn subscribe(&self) -> Receiver<T> {
                    Receiver {
                        state: Arc::clone(&self.0),
                    }
                }
            }

            impl<T> Receiver<T>
            where
                T: Clone,
            {
                pub fn borrow(&self) -> T {
                    self.state.lock().unwrap().value.clone()
                }
            }
        }

        use std::future::Future;
        use std::sync::{Arc, Mutex as StdMutex};
        use std::task::{Poll, Waker};

        #[derive(Debug, Default)]
        struct CancelState {
            cancelled: bool,
            wakers: Vec<Waker>,
            children: Vec<Arc<StdMutex<CancelState>>>,
        }

        #[derive(Debug, Clone, Default)]
        pub struct CancellationToken(Arc<StdMutex<CancelState>>);

        impl CancellationToken {
            pub fn new() -> Self {
                Self::default()
            }

            pub fn child_token(&self) -> Self {
                let mut state = self.0.lock().unwrap();
                let child = Arc::new(StdMutex::new(CancelState {
                    cancelled: state.cancelled,
                    wakers: Vec::new(),
                    children: Vec::new(),
                }));
                if !state.cancelled {
                    state.children.push(Arc::clone(&child));
                }
                Self(child)
            }

            pub fn is_cancelled(&self) -> bool {
                self.0.lock().unwrap().cancelled
            }

            pub fn cancel(&self) {
                let children = {
                    let mut state = self.0.lock().unwrap();
                    if state.cancelled {
                        return;
                    }
                    state.cancelled = true;
                    for waker in state.wakers.drain(..) {
                        waker.wake();
                    }
                    std::mem::take(&mut state.children)
                };
                for child in children {
                    Self(child).cancel();
                }
            }

            pub fn cancelled(&self) -> impl Future<Output = ()> + '_ {
                futures::future::poll_fn(|cx| {
                    let mut state = self.0.lock().unwrap();
                    if state.cancelled {
                        Poll::Ready(())
                    } else {
                        state.wakers.push(cx.waker().clone());
                        Poll::Pending
                    }
                })
            }
        }
    }

    pub mod task {
        use std::future::Future;
        use std::pin::Pin;
        use std::task::{Context, Poll};

        pub async fn yield_now() {
            struct YieldNow(bool);
            impl Future for YieldNow {
                type Output = ();
                fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
                    if self.0 {
                        Poll::Ready(())
                    } else {
                        self.0 = true;
                        cx.waker().wake_by_ref();
                        Poll::Pending
                    }
                }
            }
            YieldNow(false).await;
        }
    }

    pub mod time {
        //! Minimal timer shim for `wasm32-wasip1` compile compatibility; wasm
        //! guests do not drive concurrent wall-clock timer waits here.
        use std::future::Future;
        use std::task::Poll;
        use std::time::Duration;

        pub use std::time::Instant;

        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub struct Elapsed;

        pub async fn sleep(duration: Duration) {
            sleep_until(Instant::now() + duration).await;
        }

        pub async fn sleep_until(deadline: Instant) {
            futures::future::poll_fn(|cx| {
                if Instant::now() >= deadline {
                    Poll::Ready(())
                } else {
                    cx.waker().wake_by_ref();
                    Poll::Pending
                }
            })
            .await;
        }

        pub async fn timeout<F>(duration: Duration, future: F) -> Result<F::Output, Elapsed>
        where
            F: Future,
        {
            let deadline = Instant::now() + duration;
            let mut future = std::pin::pin!(future);
            futures::future::poll_fn(|cx| {
                if let Poll::Ready(output) = future.as_mut().poll(cx) {
                    return Poll::Ready(Ok(output));
                }
                if Instant::now() >= deadline {
                    return Poll::Ready(Err(Elapsed));
                }
                cx.waker().wake_by_ref();
                Poll::Pending
            })
            .await
        }
    }
}
