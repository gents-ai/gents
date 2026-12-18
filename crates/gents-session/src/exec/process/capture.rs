use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::FutureExt;
use nuclei::io::{AsyncRead, AsyncReadExt};
use nuclei::sync::Notify;

use gents_loop::live_output::{LiveOutputStream, LiveToolOutputWriter};

// After the direct child exits, drain the OS pipe but do not let an orphan
// descendant that inherited it write forever.
const POST_EXIT_DRAIN_READ_BUDGET: Duration = Duration::from_millis(100);
const POST_EXIT_DRAIN_BYTE_BUDGET: usize = 2 * 1024 * 1024;

#[derive(Clone, Debug)]
pub(super) struct OutputCapture {
    pub(super) bytes: Vec<u8>,
    pub(super) truncated: bool,
}

pub(super) struct CaptureTask {
    handle: nuclei::Task<()>,
    output: Arc<Mutex<OutputCapture>>,
    child_exited: Arc<std::sync::atomic::AtomicBool>,
    exit_notify: Arc<Notify>,
}

#[derive(Clone, Default)]
enum DrainClock {
    #[default]
    System,
    #[cfg(test)]
    Virtual(Arc<std::sync::atomic::AtomicU64>),
}

enum DrainMark {
    System(Instant),
    #[cfg(test)]
    Virtual(u64),
}

impl DrainClock {
    fn mark(&self) -> DrainMark {
        match self {
            Self::System => DrainMark::System(Instant::now()),
            #[cfg(test)]
            Self::Virtual(nanos) => {
                DrainMark::Virtual(nanos.load(std::sync::atomic::Ordering::Acquire))
            }
        }
    }

    fn elapsed(&self, mark: DrainMark) -> Duration {
        match (self, mark) {
            (Self::System, DrainMark::System(started)) => started.elapsed(),
            #[cfg(test)]
            (Self::Virtual(nanos), DrainMark::Virtual(started)) => Duration::from_nanos(
                nanos
                    .load(std::sync::atomic::Ordering::Acquire)
                    .saturating_sub(started),
            ),
            #[cfg(test)]
            _ => unreachable!("drain clock and mark must match"),
        }
    }
}

pub(super) fn spawn_optional_capped<R>(
    reader: Option<R>,
    max_bytes: usize,
    live_output: Option<(LiveToolOutputWriter, LiveOutputStream)>,
) -> CaptureTask
where
    R: AsyncRead + Unpin + Send + 'static,
{
    spawn_optional_capped_with_clock(reader, max_bytes, live_output, DrainClock::System)
}

fn spawn_optional_capped_with_clock<R>(
    reader: Option<R>,
    max_bytes: usize,
    live_output: Option<(LiveToolOutputWriter, LiveOutputStream)>,
    clock: DrainClock,
) -> CaptureTask
where
    R: AsyncRead + Unpin + Send + 'static,
{
    let output = Arc::new(Mutex::new(OutputCapture {
        bytes: Vec::new(),
        truncated: false,
    }));
    let task_output = Arc::clone(&output);
    let child_exited = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let exit_notify = Arc::new(Notify::new());
    let task_exited = Arc::clone(&child_exited);
    let task_notify = Arc::clone(&exit_notify);
    let handle = nuclei::spawn(async move {
        let Some(reader) = reader else {
            return;
        };
        read_capped(
            reader,
            max_bytes,
            live_output,
            task_output,
            task_exited,
            task_notify,
            clock,
        )
        .await;
    });
    CaptureTask {
        handle,
        output,
        child_exited,
        exit_notify,
    }
}

/// Tokio's cooperative budget can yield even when a pipe has data or EOF ready.
/// Post-exit probes bypass that budget; buffered output remains bounded by bytes.
async fn read_capped<R>(
    mut reader: R,
    max_bytes: usize,
    live_output: Option<(LiveToolOutputWriter, LiveOutputStream)>,
    output: Arc<Mutex<OutputCapture>>,
    child_exited: Arc<std::sync::atomic::AtomicBool>,
    exit_notify: Arc<Notify>,
    clock: DrainClock,
) where
    R: AsyncRead + Unpin,
{
    let mut buf = [0u8; 8192];
    let mut post_exit_read_time = Duration::ZERO;
    let mut post_exit_bytes = 0usize;
    loop {
        let exited_before_read = child_exited.load(std::sync::atomic::Ordering::Acquire);
        let read_started = clock.mark();
        let next = if exited_before_read {
            match nuclei::task::coop::unconstrained(read_retry_interrupted(&mut reader, &mut buf))
                .now_or_never()
            {
                Some(result) => result,
                None => {
                    let remaining = POST_EXIT_DRAIN_READ_BUDGET.saturating_sub(post_exit_read_time);
                    if remaining.is_zero() {
                        lock_output(&output).truncated = true;
                        break;
                    }
                    match nuclei::time::timeout(
                        remaining,
                        read_retry_interrupted(&mut reader, &mut buf),
                    )
                    .await
                    {
                        Ok(result) => result,
                        Err(_) => {
                            post_exit_read_time = POST_EXIT_DRAIN_READ_BUDGET;
                            match nuclei::task::coop::unconstrained(read_retry_interrupted(
                                &mut reader,
                                &mut buf,
                            ))
                            .now_or_never()
                            {
                                Some(result) => result,
                                None => {
                                    lock_output(&output).truncated = true;
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        } else {
            nuclei::select! {
                biased;
                _ = exit_notify.notified() => continue,
                result = read_retry_interrupted(&mut reader, &mut buf) => result,
            }
        };
        let read = match next {
            Ok(0) => break,
            Ok(read) => read,
            Err(_) => {
                lock_output(&output).truncated = true;
                break;
            }
        };
        if exited_before_read {
            post_exit_read_time = post_exit_read_time.saturating_add(clock.elapsed(read_started));
            post_exit_bytes = post_exit_bytes.saturating_add(read);
        }
        {
            let mut output = lock_output(&output);
            let remaining = max_bytes.saturating_sub(output.bytes.len());
            if remaining == 0 {
                output.truncated = true;
            } else {
                let take = remaining.min(read);
                output.bytes.extend_from_slice(&buf[..take]);
                if take < read {
                    output.truncated = true;
                }
            }
        }
        if let Some((writer, stream)) = &live_output {
            writer.append(*stream, &buf[..read]).await;
        }
        if post_exit_bytes >= POST_EXIT_DRAIN_BYTE_BUDGET {
            lock_output(&output).truncated = true;
            break;
        }
    }
}

/// Interrupted reads transfer no bytes and do not establish an I/O failure.
/// Yield between retries so cancellation and the existing drain deadline remain
/// observable even when a reader is repeatedly interrupted.
async fn read_retry_interrupted<R>(reader: &mut R, buf: &mut [u8]) -> std::io::Result<usize>
where
    R: AsyncRead + Unpin,
{
    loop {
        match reader.read(buf).await {
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                nuclei::task::yield_now().await;
            }
            result => return result,
        }
    }
}

fn lock_output(output: &Mutex<OutputCapture>) -> std::sync::MutexGuard<'_, OutputCapture> {
    output
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(super) async fn join_capture_after_child_exit(task: CaptureTask) -> OutputCapture {
    task.child_exited
        .store(true, std::sync::atomic::Ordering::Release);
    task.exit_notify.notify_one();
    let result = task.handle.join().await;
    let mut output = lock_output(&task.output).clone();
    if result.is_err() {
        output.truncated = true;
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::future::Future;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    struct ReadSteps(VecDeque<Result<&'static [u8], std::io::ErrorKind>>);

    impl AsyncRead for ReadSteps {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buf: &mut [u8],
        ) -> Poll<std::io::Result<usize>> {
            match self.0.pop_front().unwrap_or(Ok(b"")) {
                Ok(bytes) => {
                    let n = bytes.len().min(buf.len());
                    buf[..n].copy_from_slice(&bytes[..n]);
                    Poll::Ready(Ok(n))
                }
                Err(kind) => Poll::Ready(Err(kind.into())),
            }
        }
    }

    #[nuclei::test]
    async fn interrupted_pipe_reads_preserve_output_and_eof() {
        for exited in [false, true] {
            let output = Arc::new(Mutex::new(OutputCapture {
                bytes: Vec::new(),
                truncated: false,
            }));
            read_capped(
                ReadSteps(VecDeque::from([
                    Err(std::io::ErrorKind::Interrupted),
                    Ok(b"captured".as_slice()),
                    Err(std::io::ErrorKind::Interrupted),
                    Ok(b"".as_slice()),
                ])),
                1024,
                None,
                Arc::clone(&output),
                Arc::new(std::sync::atomic::AtomicBool::new(exited)),
                Arc::new(Notify::new()),
                DrainClock::System,
            )
            .await;
            let output = lock_output(&output);
            assert_eq!(output.bytes, b"captured", "child exited: {exited}");
            assert!(!output.truncated, "child exited: {exited}");
        }
    }

    struct InterruptedForever(Arc<std::sync::atomic::AtomicUsize>);

    impl AsyncRead for InterruptedForever {
        fn poll_read(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &mut [u8],
        ) -> Poll<std::io::Result<usize>> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Poll::Ready(Err(std::io::ErrorKind::Interrupted.into()))
        }
    }

    #[nuclei::test(start_paused = true)]
    async fn repeated_interruptions_do_not_extend_the_post_exit_deadline() {
        let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let task = spawn_optional_capped(Some(InterruptedForever(Arc::clone(&polls))), 1024, None);
        let output = nuclei::spawn(join_capture_after_child_exit(task));
        while polls.load(std::sync::atomic::Ordering::Relaxed) < 2 {
            assert!(
                !output.is_finished(),
                "capture stopped before retrying the interrupted read"
            );
            nuclei::task::yield_now().await;
        }
        nuclei::time::advance(POST_EXIT_DRAIN_READ_BUDGET).await;
        let output = output.join().await.unwrap();
        assert!(output.bytes.is_empty());
        assert!(output.truncated);
    }

    #[nuclei::test]
    async fn an_io_failure_after_output_keeps_the_capture_incomplete() {
        let task = spawn_optional_capped(
            Some(ReadSteps(VecDeque::from([
                Ok(b"captured".as_slice()),
                Err(std::io::ErrorKind::BrokenPipe),
            ]))),
            1024,
            None,
        );
        let output = join_capture_after_child_exit(task).await;
        assert_eq!(output.bytes, b"captured");
        assert!(output.truncated);
    }

    #[cfg(unix)]
    #[nuclei::test]
    async fn native_eof_is_visible_before_the_reactor_observes_exit() {
        use std::io::Write;
        let (reader, mut writer) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut reader = super::super::native_pipe::NativePipe::new(reader).unwrap();
        let mut bytes = [0; 64];
        let read = reader.read(&mut bytes).now_or_never();
        assert!(read.is_none(), "{read:?}");
        writer.write_all(b"captured").unwrap();
        writer.shutdown(std::net::Shutdown::Write).unwrap();
        let read = reader.read(&mut bytes).now_or_never();
        assert!(matches!(read, Some(Ok(8))), "{read:?}");
        assert_eq!(&bytes[..8], b"captured");
        let read = reader.read(&mut bytes).now_or_never();
        assert!(matches!(read, Some(Ok(0))), "{read:?}");
    }

    struct DelayedReadyRead {
        done: bool,
        clock_nanos: Arc<std::sync::atomic::AtomicU64>,
    }

    impl AsyncRead for DelayedReadyRead {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buf: &mut [u8],
        ) -> Poll<std::io::Result<usize>> {
            if !self.done {
                self.done = true;
                let overrun = u64::try_from((POST_EXIT_DRAIN_READ_BUDGET * 2).as_nanos())
                    .expect("drain budget fits in u64 nanos");
                self.clock_nanos
                    .fetch_add(overrun, std::sync::atomic::Ordering::AcqRel);
                buf[0] = b'x';
                return Poll::Ready(Ok(1));
            }
            Poll::Ready(Ok(0))
        }
    }

    #[nuclei::test]
    async fn ready_eof_after_a_scheduling_stall_is_complete() {
        let clock_nanos = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let task = spawn_optional_capped_with_clock(
            Some(DelayedReadyRead {
                done: false,
                clock_nanos: Arc::clone(&clock_nanos),
            }),
            65536,
            None,
            DrainClock::Virtual(clock_nanos),
        );
        let output = join_capture_after_child_exit(task).await;
        assert_eq!(output.bytes, b"x");
        assert!(!output.truncated);
    }

    struct CooperativeEof {
        done: bool,
        clock_nanos: Arc<std::sync::atomic::AtomicU64>,
    }

    impl AsyncRead for CooperativeEof {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut [u8],
        ) -> Poll<std::io::Result<usize>> {
            if !nuclei::task::coop::has_budget_remaining() {
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            if !self.done {
                self.done = true;
                for _ in 0..128 {
                    let mut consume = std::pin::pin!(nuclei::task::coop::consume_budget());
                    let _ = consume.as_mut().poll(cx);
                }
                let overrun = u64::try_from((POST_EXIT_DRAIN_READ_BUDGET * 2).as_nanos())
                    .expect("drain budget fits in u64 nanos");
                self.clock_nanos
                    .fetch_add(overrun, std::sync::atomic::Ordering::AcqRel);
                buf[0] = b'x';
                return Poll::Ready(Ok(1));
            }
            Poll::Ready(Ok(0))
        }
    }

    #[nuclei::test]
    async fn ready_eof_with_exhausted_cooperative_budget_is_complete() {
        let clock_nanos = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let task = spawn_optional_capped_with_clock(
            Some(CooperativeEof {
                done: false,
                clock_nanos: Arc::clone(&clock_nanos),
            }),
            1024,
            None,
            DrainClock::Virtual(clock_nanos),
        );
        let output = join_capture_after_child_exit(task).await;
        assert_eq!(output.bytes, b"x");
        assert!(!output.truncated);
    }

    #[nuclei::test(start_paused = true)]
    async fn a_descendant_held_pipe_without_eof_is_truncated() {
        let (reader, _writer) = nuclei::io::duplex(64);
        let task = spawn_optional_capped(Some(reader), 1024, None);
        let output = join_capture_after_child_exit(task).await;
        assert!(output.bytes.is_empty());
        assert!(output.truncated);
    }

    #[nuclei::test]
    async fn a_continuously_ready_pipe_still_has_a_bounded_drain() {
        let task = spawn_optional_capped(Some(nuclei::io::repeat(b'x')), 1024, None);
        let output = join_capture_after_child_exit(task).await;
        assert_eq!(output.bytes, vec![b'x'; 1024]);
        assert!(output.truncated);
    }

    struct EofAfterReadiness {
        polls: Arc<std::sync::atomic::AtomicUsize>,
        ready_at: nuclei::time::Instant,
        ready: bool,
        data: Option<&'static [u8]>,
    }

    impl AsyncRead for EofAfterReadiness {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut [u8],
        ) -> Poll<std::io::Result<usize>> {
            self.polls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            // Readiness arrives while the expiration poll checks the pipe:
            // that poll must return Pending, then wake the task so the next
            // nonblocking read observes EOF.
            if !self.ready && nuclei::time::Instant::now() >= self.ready_at {
                self.ready = true;
                while nuclei::task::coop::has_budget_remaining() {
                    let mut consume = std::pin::pin!(nuclei::task::coop::consume_budget());
                    if consume.as_mut().poll(cx).is_pending() {
                        break;
                    }
                }
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            if self.ready {
                if let Some(data) = self.data.take() {
                    let n = data.len().min(buf.len());
                    buf[..n].copy_from_slice(&data[..n]);
                    return Poll::Ready(Ok(n));
                }
                Poll::Ready(Ok(0))
            } else {
                Poll::Pending
            }
        }
    }

    #[nuclei::test(start_paused = true)]
    async fn delayed_capture_accepts_eof_ready_after_its_drain_deadline_expires() {
        let output = delayed_capture(None).await;
        assert!(output.bytes.is_empty());
        assert!(!output.truncated);
    }

    #[nuclei::test(start_paused = true)]
    async fn delayed_capture_drains_data_and_eof_ready_after_its_deadline() {
        let output = delayed_capture(Some(b"tree-hash\n")).await;
        assert_eq!(output.bytes, b"tree-hash\n");
        assert!(!output.truncated);
    }

    async fn delayed_capture(data: Option<&'static [u8]>) -> OutputCapture {
        let keepalive = nuclei::spawn(async {
            loop {
                nuclei::task::yield_now().await;
            }
        });
        let polls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let ready_at =
            nuclei::time::Instant::now() + POST_EXIT_DRAIN_READ_BUDGET + Duration::from_millis(1);
        let task = spawn_optional_capped(
            Some(EofAfterReadiness {
                polls: Arc::clone(&polls),
                ready_at,
                ready: false,
                data,
            }),
            1024,
            None,
        );
        task.child_exited
            .store(true, std::sync::atomic::Ordering::Release);
        task.exit_notify.notify_one();

        while polls.load(std::sync::atomic::Ordering::Relaxed) < 2 {
            nuclei::task::yield_now().await;
        }
        nuclei::time::advance(POST_EXIT_DRAIN_READ_BUDGET + Duration::from_millis(1)).await;

        let output = join_capture_after_child_exit(task).await;
        keepalive.abort();
        output
    }
}
