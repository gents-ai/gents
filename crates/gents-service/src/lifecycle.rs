//! The native service lifecycle every client calls. A direct action is
//! admitted here before it reaches the service manager; a managed update is
//! `service_update`'s operation and has its own gates.
use gents_protocol::operations::service::{
    decide, ServiceLifecycleAction, ServiceLifecycleCallerObservation, ServiceLifecycleDecision,
    ServiceLifecycleRefusal,
};

use crate::args::ServiceAction;
use crate::native_service::{CommandRunner, NativeServiceManager, NativeServiceStatus};
use crate::network_settings::NetworkSettings;

mod ancestry;

/// A refusal, or the service manager's own failure unchanged: callers that
/// classify a native failure (a pending background approval) still find it.
#[derive(Debug)]
pub enum ServiceLifecycleError {
    Refused(ServiceLifecycleRefusal),
    Native(anyhow::Error),
}

impl From<anyhow::Error> for ServiceLifecycleError {
    fn from(error: anyhow::Error) -> Self {
        Self::Native(error)
    }
}

impl From<ServiceLifecycleError> for anyhow::Error {
    fn from(error: ServiceLifecycleError) -> Self {
        match error {
            ServiceLifecycleError::Refused(refusal) => refusal.into(),
            ServiceLifecycleError::Native(error) => error,
        }
    }
}

pub enum ServiceLifecycleReceipt {
    Done,
    Installed(NetworkSettings),
    Status {
        service: NativeServiceStatus,
        network: NetworkSettings,
    },
    /// `removed` is false when no definition was installed at `definition`.
    Uninstalled {
        definition: std::path::PathBuf,
        removed: bool,
    },
}

impl ServiceAction {
    pub fn lifecycle(&self) -> ServiceLifecycleAction {
        match self {
            Self::Install { .. } => ServiceLifecycleAction::Install,
            Self::Start { .. } => ServiceLifecycleAction::Start,
            Self::Stop { .. } => ServiceLifecycleAction::Stop,
            Self::Restart => ServiceLifecycleAction::Restart,
            Self::Enable => ServiceLifecycleAction::Enable,
            Self::Disable => ServiceLifecycleAction::Disable,
            Self::Status => ServiceLifecycleAction::Status,
            Self::Uninstall => ServiceLifecycleAction::Uninstall,
        }
    }
}

/// What this process observes about the service manager's running job. A
/// service manager that cannot be asked fails the action, as it would fail
/// the action itself.
fn observe_caller<R>(
    manager: &NativeServiceManager<R>,
) -> anyhow::Result<ServiceLifecycleCallerObservation>
where
    R: CommandRunner,
{
    Ok(match manager.job_pid()? {
        None => ServiceLifecycleCallerObservation::NoRuntime,
        Some(job) => match ancestry::is_ancestor(job) {
            Some(true) => ServiceLifecycleCallerObservation::Ancestor,
            Some(false) => ServiceLifecycleCallerObservation::NotAncestor,
            None => ServiceLifecycleCallerObservation::Unobservable,
        },
    })
}

/// Whether `action` on this manager's home may run now, for a caller that
/// must know before it prepares the action.
pub fn admit<R>(
    manager: &NativeServiceManager<R>,
    action: ServiceLifecycleAction,
) -> Result<(), ServiceLifecycleError>
where
    R: CommandRunner,
{
    let home = manager.home();
    let caller_runs_on_target =
        action.disrupts() && observe_caller(manager)?.caller_runs_on_target();
    let pending = if action.contends_with_update() {
        manager.pending_update()?
    } else {
        None
    };
    let named_home = || home.display().to_string();
    match decide(action, caller_runs_on_target, pending.is_some()) {
        ServiceLifecycleDecision::Admitted => Ok(()),
        ServiceLifecycleDecision::WouldDisruptCaller => Err(ServiceLifecycleError::Refused(
            ServiceLifecycleRefusal::WouldDisruptCaller {
                action,
                home: named_home(),
            },
        )),
        ServiceLifecycleDecision::UpdateInProgress => Err(ServiceLifecycleError::Refused(
            ServiceLifecycleRefusal::UpdateInProgress {
                action,
                home: named_home(),
                operation_id: pending.map(|id| id.to_string()).unwrap_or_default(),
            },
        )),
    }
}

/// Refuses the managed update's helper when it runs under the job it
/// restarts.
pub fn refuse_update_from_its_runtime<R>(
    manager: &NativeServiceManager<R>,
) -> Result<(), ServiceLifecycleError>
where
    R: CommandRunner,
{
    if observe_caller(manager)?.caller_runs_on_target() {
        return Err(ServiceLifecycleError::Refused(
            ServiceLifecycleRefusal::WouldDisruptCaller {
                action: ServiceLifecycleAction::Restart,
                home: manager.home().display().to_string(),
            },
        ));
    }
    Ok(())
}

pub fn check_command_launch<R>(
    manager: &NativeServiceManager<R>,
    action: ServiceLifecycleAction,
    current: &std::path::Path,
) -> anyhow::Result<bool>
where
    R: CommandRunner,
{
    if !action.requires_compatible_home() {
        return Ok(false);
    }
    let same = if action == ServiceLifecycleAction::Install {
        manager.config().executable == current
    } else {
        manager.installed_executable_matches(current)?
    };
    let running = same && !action.disrupts() && manager.job_pid()?.is_some();
    Ok(action.check_launch(same, running))
}

pub async fn check_launch(
    home: &std::path::Path,
    action: ServiceLifecycleAction,
) -> anyhow::Result<()> {
    if !action.requires_compatible_home() {
        return Ok(());
    }
    let Some(refusal) = crate::repair::home::store_check(home).await else {
        return Ok(());
    };
    tracing::error!(%refusal, "service launch refused before opening the store");
    let home = home.to_path_buf();
    let stopped = nuclei::task::spawn_blocking(move || -> anyhow::Result<()> {
        let config =
            crate::native_service::NativeServiceConfig::new(home, std::env::current_exe()?)?;
        let manager = NativeServiceManager::new(config)?;
        stop_refused_job(&manager)
    })
    .await;
    if let Err(error) = stopped {
        return Err(anyhow::Error::new(refusal)
            .context(format!("could not unload the refused runtime: {error:#}")));
    }
    Err(refusal.into())
}

fn unload_refused(
    installed_here: bool,
    same_executable: bool,
    may_change: bool,
    other_running: bool,
) -> bool {
    installed_here && same_executable && may_change && !other_running
}

pub(crate) fn stop_refused_job<R>(manager: &NativeServiceManager<R>) -> anyhow::Result<()>
where
    R: CommandRunner,
{
    let Some(installed) = manager.installed_home()? else {
        return Ok(());
    };
    let here = installed == manager.home();
    let job = manager.job_pid()?;
    if !unload_refused(
        here,
        here && !manager.installed_executable_differs()?,
        manager.holder()?.may_change(),
        job.is_some_and(|pid| pid != std::process::id()),
    ) {
        return Ok(());
    }
    let keep_enabled = manager.pending_update()?.is_some();
    if job == Some(std::process::id()) {
        if !keep_enabled {
            manager.set_enabled(false)?;
        }
        manager.stop(false)?;
    } else {
        perform(manager, &ServiceAction::Stop { keep_enabled })?;
    }
    Ok(())
}

/// Admits `action` and runs it on the service manager. Blocking: it runs
/// the platform's service commands.
pub fn perform<R>(
    manager: &NativeServiceManager<R>,
    action: &ServiceAction,
) -> Result<ServiceLifecycleReceipt, ServiceLifecycleError>
where
    R: CommandRunner,
{
    admit(manager, action.lifecycle())?;
    match action {
        ServiceAction::Install {
            network,
            environment_file,
        } => {
            let environment = environment_file
                .as_deref()
                .map(crate::native_service::read_environment_file)
                .transpose()?;
            let settings = crate::network_settings::install_service(
                manager,
                manager.home(),
                network,
                environment.as_ref(),
            )?;
            return Ok(ServiceLifecycleReceipt::Installed(settings));
        }
        ServiceAction::Start { enable } => manager.start(*enable)?,
        ServiceAction::Stop { keep_enabled } => manager.stop(!keep_enabled)?,
        ServiceAction::Restart => manager.restart()?,
        ServiceAction::Enable => manager.set_enabled(true)?,
        ServiceAction::Disable => manager.set_enabled(false)?,
        ServiceAction::Status => {
            return Ok(ServiceLifecycleReceipt::Status {
                service: manager.status()?,
                network: NetworkSettings::read(manager.home())?,
            })
        }
        ServiceAction::Uninstall => {
            let definition = manager.definition_path();
            let removed = definition.exists();
            manager.uninstall()?;
            return Ok(ServiceLifecycleReceipt::Uninstalled {
                definition,
                removed,
            });
        }
    }
    Ok(ServiceLifecycleReceipt::Done)
}

#[cfg(test)]
mod tests {
    use gents_lean_vocab::families;
    use gents_protocol::operations::service::{
        decide, ServiceLifecycleAction, ServiceLifecycleCallerObservation,
    };

    #[test]
    fn lifecycle_admission_matches_lean() {
        families::service_lifecycle_unload_refused::replay(|i| {
            super::unload_refused(
                i.installed_here,
                i.same_executable,
                i.may_change,
                i.other_running,
            )
        });
        families::service_lifecycle_action_check_launch::replay(|i| {
            ServiceLifecycleAction::check_launch(i.action, i.same_executable, i.running)
        });
        families::service_lifecycle_action_requires_compatible_home::replay(|i| {
            ServiceLifecycleAction::requires_compatible_home(i.action)
        });
        families::service_lifecycle_action_disrupts::replay(|i| {
            ServiceLifecycleAction::disrupts(i.action)
        });
        families::service_lifecycle_action_contends_with_update::replay(|i| {
            ServiceLifecycleAction::contends_with_update(i.action)
        });
        families::service_lifecycle_caller_observation_caller_runs_on_target::replay(|i| {
            ServiceLifecycleCallerObservation::caller_runs_on_target(i.caller_observation)
        });
        families::service_lifecycle_admission::replay(|i| {
            decide(i.action, i.caller_runs_on_target, i.update_pending)
        });
    }
}
