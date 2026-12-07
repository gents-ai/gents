use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use std::sync::{mpsc as blocking, Arc};
use std::time::{Duration, Instant};

use objc2_core_foundation::{
    kCFRunLoopDefaultMode, CFRetained, CFRunLoop, CFRunLoopSource, CFRunLoopSourceContext,
};
use objc2_io_kit::{
    io_connect_t, io_object_t, io_service_t, kIOMessageCanSystemSleep, kIOMessageSystemWillSleep,
    IOAllowPowerChange, IODeregisterForSystemPower, IONotificationPort, IONotificationPortRef,
    IORegisterForSystemPower, IOServiceClose,
};
use tokio::sync::{mpsc, oneshot, watch};

use super::{hand_over_on_leave_bounded, Moved};

// IOKit gives clients 30 seconds to acknowledge. Leave most of that budget to the OS.
const SLEEP_ALLOWANCE: Duration = Duration::from_secs(5);

pub(super) async fn watch(node: Arc<defra_node::Node>, mut shutdown: watch::Receiver<bool>) {
    let (requests, mut pending) = mpsc::channel(1);
    let (started, ready) = oneshot::channel();
    let closing = shutdown.clone();
    let listener = tokio::task::spawn_blocking(move || listen(requests, closing, started));
    if let Ok(stop) = ready.await {
        loop {
            let request = tokio::select! {
                biased;
                _ = shutdown.wait_for(|stopping| *stopping) => break,
                request = pending.recv() => request,
            };
            let Some(request) = request else { break };
            if Instant::now() >= request.deadline {
                continue;
            }
            let remaining = request.deadline.saturating_duration_since(Instant::now());
            let result = hand_over_on_leave_bounded(&node, remaining).await;
            let _ = request.finished.send(());
            match result {
                Ok(Moved::To(_)) => tracing::info!("handed the shared home over for sleep"),
                Ok(Moved::Stayed) => {}
                Err(error) => {
                    tracing::warn!(%error, "could not hand the shared home over for sleep")
                }
            }
        }
        drop(stop);
    }
    drop(pending);
    match listener.await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!(%error, "could not listen for macOS sleep"),
        Err(error) => tracing::warn!(%error, "the macOS sleep listener failed"),
    }
}

struct SleepRequest {
    deadline: Instant,
    finished: blocking::Sender<()>,
}

struct Callback {
    connection: io_connect_t,
    requests: mpsc::Sender<SleepRequest>,
    shutdown: watch::Receiver<bool>,
}

#[derive(Debug, thiserror::Error)]
enum ListenError {
    #[error("IOKit rejected the power notification registration")]
    Register,
    #[error("the Core Foundation run loop could not be set up")]
    RunLoop,
    #[error("IOKit did not provide a power notification source")]
    PowerSource,
}

fn listen(
    requests: mpsc::Sender<SleepRequest>,
    shutdown: watch::Receiver<bool>,
    started: oneshot::Sender<Stop>,
) -> Result<(), ListenError> {
    let run_loop = CFRunLoop::current().ok_or(ListenError::RunLoop)?;
    // SAFETY: Core Foundation supplies the static default-mode constant.
    let mode = unsafe { kCFRunLoopDefaultMode };
    let mut context = Callback {
        connection: 0,
        requests,
        shutdown,
    };
    let mut port = ptr::null_mut();
    let mut notifier = 0;
    // SAFETY: Out pointers are valid for the call. The callback state lives on this
    // thread's stack until its only run loop source is removed and the port is destroyed.
    let connection = unsafe {
        IORegisterForSystemPower(
            (&raw mut context).cast(),
            &mut port,
            Some(power_changed),
            &mut notifier,
        )
    };
    if connection == 0 {
        return Err(ListenError::Register);
    }
    context.connection = connection;
    let registration = Registration {
        connection,
        port,
        notifier,
    };
    // SAFETY: The successful registration owns this port for the lifetime of the source.
    let power = unsafe { IONotificationPort::run_loop_source(registration.port) }
        .ok_or(ListenError::PowerSource)?;
    let stop = stop_source().ok_or(ListenError::RunLoop)?;
    run_loop.add_source(Some(&power), mode);
    run_loop.add_source(Some(&stop), mode);
    if started
        .send(Stop {
            run_loop: run_loop.clone(),
            source: stop.clone(),
        })
        .is_ok()
    {
        CFRunLoop::run();
    }
    run_loop.remove_source(Some(&stop), mode);
    run_loop.remove_source(Some(&power), mode);
    Ok(())
}

struct Registration {
    connection: io_connect_t,
    port: IONotificationPortRef,
    notifier: io_object_t,
}

impl Drop for Registration {
    fn drop(&mut self) {
        // SAFETY: The notifier and port are owned by this successful registration.
        unsafe { IODeregisterForSystemPower(&mut self.notifier) };
        IOServiceClose(self.connection);
        unsafe { IONotificationPort::destroy(self.port) };
    }
}

unsafe extern "C-unwind" fn power_changed(
    context: *mut c_void,
    _service: io_service_t,
    message: u32,
    token: *mut c_void,
) {
    if message != kIOMessageCanSystemSleep && message != kIOMessageSystemWillSleep {
        return;
    }
    // SAFETY: The registration supplies a live Callback on this run loop's thread.
    let context = unsafe { &*context.cast::<Callback>() };
    let handover = catch_unwind(AssertUnwindSafe(|| {
        let wait_for_handover = message == kIOMessageSystemWillSleep && !*context.shutdown.borrow();
        if wait_for_handover {
            let (finished, wait) = blocking::channel();
            let deadline = Instant::now() + SLEEP_ALLOWANCE;
            if context
                .requests
                .try_send(SleepRequest { deadline, finished })
                .is_ok()
            {
                let _ = wait.recv_timeout(deadline.saturating_duration_since(Instant::now()));
            }
        }
    }));
    let status = IOAllowPowerChange(context.connection, token as isize);
    if status != 0 {
        tracing::warn!(status, "could not acknowledge a macOS sleep notification");
    }
    if handover.is_err() {
        tracing::warn!("could not dispatch a macOS sleep notification");
    }
}

struct Stop {
    run_loop: CFRetained<CFRunLoop>,
    source: CFRetained<CFRunLoopSource>,
}

// SAFETY: Core Foundation supports signaling a source and waking its run loop
// from another thread. The retained references keep both objects live.
unsafe impl Send for Stop {}

impl Drop for Stop {
    fn drop(&mut self) {
        self.source.signal();
        self.run_loop.wake_up();
    }
}

fn stop_source() -> Option<CFRetained<CFRunLoopSource>> {
    let mut context = CFRunLoopSourceContext {
        version: 0,
        info: ptr::null_mut(),
        retain: None,
        release: None,
        copyDescription: None,
        equal: None,
        hash: None,
        schedule: None,
        cancel: None,
        perform: Some(stop_current_loop),
    };
    // SAFETY: Core Foundation copies this initialized context, which holds no borrowed data.
    unsafe { CFRunLoopSource::new(None, 0, &mut context) }
}

unsafe extern "C-unwind" fn stop_current_loop(_info: *mut c_void) {
    if let Some(run_loop) = CFRunLoop::current() {
        run_loop.stop();
    }
}
