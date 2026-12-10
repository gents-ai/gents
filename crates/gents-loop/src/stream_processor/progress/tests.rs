use std::future::Future;
use std::pin::Pin;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::task::{Context, Poll};

use futures::StreamExt;
use nuclei::sync::{oneshot, Semaphore};

use super::flush_while_polling as while_polling;

fn poll_once<F>(future: Pin<&mut F>) -> Poll<F::Output>
where
    F: Future,
{
    let waker = futures::task::noop_waker();
    let mut context = Context::from_waker(&waker);
    future.poll(&mut context)
}

#[nuclei::test]
async fn a_retained_generator_waiter_blocks_flush_until_the_generator_is_polled() {
    let gate = Arc::new(Semaphore::new(1));
    let first_guard = gate.acquire().await.expect("initial permit");
    let stream_gate = Arc::clone(&gate);
    let mut stream = Box::pin(async_stream::stream! {
        let guard = stream_gate.acquire().await.expect("stream permit");
        drop(guard);
        yield ();
    });

    let mut next = Box::pin(stream.next());
    assert!(poll_once(next.as_mut()).is_pending());
    drop(next);

    let mut flush = Box::pin(gate.acquire());
    assert!(poll_once(flush.as_mut()).is_pending());
    drop(first_guard);
    assert!(poll_once(flush.as_mut()).is_pending());

    let mut resumed_next = Box::pin(stream.next());
    assert_eq!(poll_once(resumed_next.as_mut()), Poll::Ready(Some(())));
    assert!(poll_once(flush.as_mut()).is_ready());
}

#[nuclei::test]
async fn while_polling_buffers_one_item_and_flushes_before_returning_it() {
    let gate = Arc::new(Semaphore::new(1));
    let first_guard = gate.acquire().await.expect("initial permit");
    let produced = Arc::new(AtomicUsize::new(0));
    let produced_by_stream = Arc::clone(&produced);
    let stream_gate = Arc::clone(&gate);
    let mut stream = Box::pin(async_stream::stream! {
        let guard = stream_gate.acquire().await.expect("stream permit");
        drop(guard);
        produced_by_stream.fetch_add(1, Ordering::SeqCst);
        yield 1;
        produced_by_stream.fetch_add(1, Ordering::SeqCst);
        yield 2;
    });

    let mut first_next = Box::pin(stream.next());
    assert!(poll_once(first_next.as_mut()).is_pending());
    drop(first_next);

    let (release_flush, wait_for_release) = oneshot::channel();
    let flush_gate = Arc::clone(&gate);
    let flush_acquired = Arc::new(AtomicUsize::new(0));
    let flush_acquired_by_future = Arc::clone(&flush_acquired);
    let mut flush = Box::pin(async move {
        let _guard = flush_gate.acquire().await.expect("flush permit");
        flush_acquired_by_future.store(1, Ordering::SeqCst);
        wait_for_release.await.expect("flush release");
        "flushed"
    });
    assert!(poll_once(flush.as_mut()).is_pending());
    drop(first_guard);

    let mut combined = Box::pin(while_polling(flush, stream.next()));
    assert!(poll_once(combined.as_mut()).is_pending());
    assert_eq!(produced.load(Ordering::SeqCst), 1);
    assert_eq!(flush_acquired.load(Ordering::SeqCst), 1);

    release_flush.send(()).expect("release the flush");
    let (flushed, item) = combined.await;
    assert_eq!(flushed, "flushed");
    assert_eq!(item, Some(Some(1)));
    assert_eq!(produced.load(Ordering::SeqCst), 1);

    assert_eq!(stream.next().await, Some(2));
    assert_eq!(produced.load(Ordering::SeqCst), 2);
}

#[nuclei::test]
async fn while_polling_preserves_end_of_stream_and_buffered_errors_after_flush() {
    let run = |item: Option<Result<(), &'static str>>| async move {
        let (release_flush, wait_for_release) = oneshot::channel();
        let flush = async move {
            wait_for_release.await.expect("flush release");
            "flushed"
        };
        let mut combined = Box::pin(while_polling(flush, futures::future::ready(item)));
        assert!(poll_once(combined.as_mut()).is_pending());
        release_flush.send(()).expect("release the flush");
        combined.await
    };
    assert_eq!(run(None).await, ("flushed", Some(None)));
    assert_eq!(
        run(Some(Err("provider failed"))).await,
        ("flushed", Some(Some(Err("provider failed"))))
    );
}

#[nuclei::test]
async fn dropping_the_generator_cancels_its_queued_gate_waiter() {
    let gate = Arc::new(Semaphore::new(1));
    let first_guard = gate.acquire().await.expect("initial permit");
    let stream_gate = Arc::clone(&gate);
    let mut stream = Box::pin(async_stream::stream! {
        let _guard = stream_gate.acquire().await.expect("stream permit");
        yield ();
    });

    let mut next = Box::pin(stream.next());
    assert!(poll_once(next.as_mut()).is_pending());
    drop(next);
    drop(stream);
    drop(first_guard);

    let mut flush = Box::pin(gate.acquire());
    assert!(poll_once(flush.as_mut()).is_ready());
}

#[nuclei::test]
async fn while_polling_retains_owned_item_when_flush_fails() {
    let produced = Arc::new(AtomicUsize::new(0));
    let produced_by_stream = Arc::clone(&produced);
    let mut stream = Box::pin(async_stream::stream! {
        produced_by_stream.fetch_add(1, Ordering::SeqCst);
        yield String::from("first");
        produced_by_stream.fetch_add(1, Ordering::SeqCst);
        yield String::from("second");
    });

    let (release_flush, wait_for_release) = oneshot::channel();
    let flush = async move {
        wait_for_release.await.expect("flush release");
        Err::<(), _>("flush failed")
    };
    let mut combined = Box::pin(while_polling(flush, stream.next()));

    assert!(poll_once(combined.as_mut()).is_pending());
    assert_eq!(produced.load(Ordering::SeqCst), 1);

    release_flush.send(()).expect("release the flush");
    let (flush_result, item) = combined.await;

    assert_eq!(flush_result, Err("flush failed"));
    assert_eq!(item, Some(Some(String::from("first"))));
    assert_eq!(produced.load(Ordering::SeqCst), 1);
    assert_eq!(stream.next().await, Some(String::from("second")));
    assert_eq!(produced.load(Ordering::SeqCst), 2);
}
