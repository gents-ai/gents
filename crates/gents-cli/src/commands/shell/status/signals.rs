use std::future::Future;

#[cfg(unix)]
use crate::commands::chat::signal::signal_is_ignored;

/// Resolves with the signal about to end the shell: its terminal hanging up, or a request to
/// terminate. It listens from the call on.
#[cfg(unix)]
pub(super) fn ending_signal() -> impl Future<Output = i32> {
    use nuclei::signal::unix::{signal, Signal, SignalKind};

    let listen = |number: i32, kind: SignalKind| {
        let heeded = !signal_is_ignored(number);
        let listening = heeded.then(|| signal(kind).ok()).flatten();
        (number, listening)
    };
    let hangup = listen(libc::SIGHUP, SignalKind::hangup());
    let terminate = listen(libc::SIGTERM, SignalKind::terminate());
    async fn received((number, listening): (i32, Option<Signal>)) -> i32 {
        if let Some(mut listening) = listening {
            if listening.recv().await.is_some() {
                return number;
            }
        }
        std::future::pending().await
    }
    async move {
        nuclei::select! {
            number = received(hangup) => number,
            number = received(terminate) => number,
        }
    }
}

#[cfg(not(unix))]
pub(super) fn ending_signal() -> impl Future<Output = i32> {
    std::future::pending()
}

/// Gives the ending signals their defaults back. nuclei's handler for a signal stays installed
/// for the life of the process and, with nobody listening, would swallow it.
pub(super) fn stop_heeding() {
    #[cfg(unix)]
    for signal in [libc::SIGHUP, libc::SIGTERM] {
        if !signal_is_ignored(signal) {
            restore_default(signal);
        }
    }
}

#[cfg(unix)]
pub(super) fn restore_default(signal: i32) {
    // SAFETY: restoring a signal's default reads no memory.
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
    }
}

/// Ends the shell as `signal` would have, had nothing listened for it.
pub(super) fn end_by(signal: i32) {
    #[cfg(unix)]
    {
        restore_default(signal);
        // SAFETY: raising a signal reads no memory.
        unsafe {
            libc::raise(signal);
        }
    }
    #[cfg(not(unix))]
    let _ = signal;
}
