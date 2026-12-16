use std::future::Future;
use std::io::{self, PipeWriter, Read};
use std::os::fd::{AsRawFd, OwnedFd};
use std::pin::Pin;
use std::task::{ready, Context, Poll};

use nuclei::io::unix::AsyncFd;
use nuclei::io::{AsyncRead, Interest};

/// A child's output pipe, read by its own nonblocking `read(2)` with the
/// driver reporting only readiness. A nuclei pipe read completes through the
/// driver (an io_uring read on Linux), so data and EOF already in the pipe stay
/// invisible until the reactor runs; the post-exit drain must see them on its
/// first probe, before the reactor observes the exit.
pub(super) struct NativePipe(AsyncFd<std::fs::File>);

/// The write ends of a child's stdout and stderr pipes. The spawn hands copies
/// to the child and drops these, so the reader's EOF follows the child's exit.
pub(super) struct OutputWriters {
    pub(super) stdout: PipeWriter,
    pub(super) stderr: PipeWriter,
}

pub(super) fn output_pipes() -> io::Result<(NativePipe, NativePipe, OutputWriters)> {
    let (stdout, stdout_writer) = std::io::pipe()?;
    let (stderr, stderr_writer) = std::io::pipe()?;
    Ok((
        NativePipe::new(stdout)?,
        NativePipe::new(stderr)?,
        OutputWriters {
            stdout: stdout_writer,
            stderr: stderr_writer,
        },
    ))
}

impl NativePipe {
    pub(super) fn new(reader: impl Into<OwnedFd>) -> io::Result<Self> {
        let reader = std::fs::File::from(reader.into());
        set_nonblocking(&reader)?;
        AsyncFd::with_interest(reader, Interest::READABLE).map(Self)
    }

    fn poll_read_native(&self, cx: &mut Context<'_>, buf: &mut [u8]) -> Poll<io::Result<usize>> {
        match self.0.get_ref().read(buf) {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            result => return Poll::Ready(result),
        }
        loop {
            let mut guard = ready!(self.0.poll_read_ready(cx))?;
            if let Ok(result) = guard.try_io(|fd| fd.get_ref().read(buf)) {
                return Poll::Ready(result);
            }
        }
    }
}

impl AsyncRead for NativePipe {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let pipe = &*self;
        let mut read = nuclei::task::coop::cooperative(std::future::poll_fn(|cx| {
            pipe.poll_read_native(cx, buf)
        }));
        Pin::new(&mut read).poll(cx)
    }
}

fn set_nonblocking(reader: &std::fs::File) -> io::Result<()> {
    let fd = reader.as_raw_fd();
    // SAFETY: fcntl takes no pointers here, and `reader` owns the open descriptor.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: as above.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
