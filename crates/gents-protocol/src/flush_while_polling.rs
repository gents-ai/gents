use std::future::Future;
use std::task::Poll;

/// Keep a retained stream write-gate acquisition progressing while the
/// consumer flushes through the same gate; retain at most one produced item
/// until earlier output has been flushed.
pub async fn flush_while_polling<F, P>(flush: F, progress: P) -> (F::Output, Option<P::Output>)
where
    F: Future,
    P: Future,
{
    enum First<A, B> {
        Flush(A),
        Progress(B),
    }

    let mut flush = std::pin::pin!(flush);
    let first = {
        let mut progress = std::pin::pin!(progress);
        std::future::poll_fn(|cx| {
            if let Poll::Ready(result) = flush.as_mut().poll(cx) {
                return Poll::Ready(First::Flush(result));
            }
            if let Poll::Ready(item) = progress.as_mut().poll(cx) {
                return Poll::Ready(First::Progress(item));
            }
            Poll::Pending
        })
        .await
    };
    match first {
        First::Flush(result) => (result, None),
        First::Progress(item) => (flush.await, Some(item)),
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;
