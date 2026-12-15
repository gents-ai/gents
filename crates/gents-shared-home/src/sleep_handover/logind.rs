//! systemd-logind's sleep announcements and delay locks on the system bus.

use std::time::Duration;

use futures::StreamExt as _;
use zbus::zvariant::OwnedFd;

use super::{SleepSignalError, SleepSignals};

#[zbus::proxy(
    interface = "org.freedesktop.login1.Manager",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1",
    gen_blocking = false
)]
trait Manager {
    fn inhibit(&self, what: &str, who: &str, why: &str, mode: &str) -> zbus::Result<OwnedFd>;

    #[zbus(signal)]
    fn prepare_for_sleep(&self, start: bool) -> zbus::Result<()>;

    #[zbus(property, name = "InhibitDelayMaxUSec")]
    fn inhibit_delay_max_usec(&self) -> zbus::Result<u64>;
}

pub(crate) struct LogindSleep {
    manager: ManagerProxy<'static>,
    announcements: PrepareForSleepStream,
    allowance: Duration,
}

impl LogindSleep {
    /// The login manager of this system, or why there is none to ask.
    ///
    /// External premise: logind sends `PrepareForSleep(true)` before it
    /// suspends and waits for every `delay` inhibitor's descriptor to close,
    /// at most `InhibitDelayMaxUSec`, and `PrepareForSleep(false)` on waking.
    pub(crate) async fn connect() -> zbus::Result<Self> {
        let connection = zbus::Connection::system().await?;
        let manager = ManagerProxy::new(&connection).await?;
        let announcements = manager.receive_prepare_for_sleep().await?;
        let allowance = Duration::from_micros(manager.inhibit_delay_max_usec().await?);
        Ok(Self {
            manager,
            announcements,
            allowance,
        })
    }
}

impl SleepSignals for LogindSleep {
    type Lock = OwnedFd;

    async fn inhibit(&mut self) -> Result<OwnedFd, SleepSignalError> {
        self.manager
            .inhibit(
                "sleep",
                "Gents",
                "Hand the shared home to another device",
                "delay",
            )
            .await
            .map_err(|error| SleepSignalError::Inhibit(error.to_string()))
    }

    async fn next(&mut self) -> Option<bool> {
        loop {
            let signal = self.announcements.next().await?;
            match signal.args() {
                Ok(args) => return Some(args.start),
                Err(error) => tracing::warn!(%error, "an unreadable sleep announcement"),
            }
        }
    }

    fn allowance(&self) -> Duration {
        self.allowance
    }
}
