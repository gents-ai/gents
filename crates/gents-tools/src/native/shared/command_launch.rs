use rapidhash::RapidHashMap;
use std::path::{Path, PathBuf};

#[cfg(target_os = "macos")]
use anyhow::Context;
use anyhow::Result;

use super::super::context::ToolError;
use super::command_args::read_only_launch_args;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use super::command_credentials;
use super::command_env::build_shell_env;
use super::command_host_executable::admit_host_executable;
use super::command_temp;
use super::command_validation::{executable_name_lookup_key, policy_denial};
use super::{CommandExecutionMode, CommandExecutionPolicy, CommandNetworkMode, WorkspaceAuthority};
use crate::native::DenialReason;
use gents_loop::tool_call_lifecycle::FailureClass;
#[cfg(target_os = "macos")]
use gents_session::workspace::sandbox::SANDBOX_EXEC;
use gents_session::workspace::sandbox::{
    host_sandbox_backend, workspace_write_sandbox_enforced, LinuxSandboxConfig, SandboxBackend,
};

pub(crate) const READ_ONLY_SEATBELT: &str = "macos_seatbelt_read_only";
pub(crate) const READ_ONLY_LANDLOCK: &str = "linux_landlock_read_only";

pub(crate) fn is_read_only_kernel_sandbox(sandbox: &str) -> bool {
    matches!(sandbox, READ_ONLY_SEATBELT | READ_ONLY_LANDLOCK)
}

pub(crate) fn select_sandbox(
    mode: CommandExecutionMode,
    backend: SandboxBackend,
) -> std::result::Result<&'static str, DenialReason> {
    match (mode, backend) {
        (CommandExecutionMode::ReadOnly, SandboxBackend::MacosSeatbelt) => Ok(READ_ONLY_SEATBELT),
        (CommandExecutionMode::ReadOnly, SandboxBackend::LinuxLandlock) => Ok(READ_ONLY_LANDLOCK),
        (CommandExecutionMode::ReadOnly, SandboxBackend::None) => Ok("policy_read_only"),
        (CommandExecutionMode::Unrestricted, _) => Ok("unsandboxed_unrestricted"),
        (
            CommandExecutionMode::WorkspaceWrite | CommandExecutionMode::ArtifactWrite,
            SandboxBackend::MacosSeatbelt,
        ) => Ok("macos_seatbelt"),
        (
            CommandExecutionMode::WorkspaceWrite | CommandExecutionMode::ArtifactWrite,
            SandboxBackend::LinuxLandlock,
        ) => Ok("linux_landlock"),
        (CommandExecutionMode::ArtifactWrite, SandboxBackend::None) => {
            Err(DenialReason::ArtifactWriteSandboxUnavailable)
        }
        (CommandExecutionMode::WorkspaceWrite, SandboxBackend::None) => {
            Err(DenialReason::WorkspaceWriteSandboxUnavailable)
        }
    }
}

pub(crate) fn read_only_reaches_network(command_key: &str) -> bool {
    matches!(command_key, "curl" | "tailscale")
}

pub(crate) fn kernel_network(
    mode: CommandExecutionMode,
    network_mode: CommandNetworkMode,
    reaches_network: bool,
) -> CommandNetworkMode {
    if mode == CommandExecutionMode::ReadOnly && !reaches_network {
        return CommandNetworkMode::Disabled;
    }
    match network_mode.for_execution(mode) {
        CommandNetworkMode::Inherit => CommandNetworkMode::Enabled,
        scope => scope,
    }
}

#[cfg(any(test, target_os = "macos", target_os = "linux"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SeatbeltWrites {
    Nothing,
    WritableRoot,
}

#[cfg(any(test, target_os = "macos", target_os = "linux"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SeatbeltProcessInfo {
    SameSandbox,
    All,
}

#[cfg(any(test, target_os = "macos", target_os = "linux"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SeatbeltProfile {
    pub(crate) writes: SeatbeltWrites,
    pub(crate) network: CommandNetworkMode,
    pub(crate) process_info: SeatbeltProcessInfo,
}

#[cfg(any(test, target_os = "macos", target_os = "linux"))]
fn write_capable_profile(network: CommandNetworkMode) -> SeatbeltProfile {
    SeatbeltProfile {
        writes: SeatbeltWrites::WritableRoot,
        network,
        process_info: SeatbeltProcessInfo::SameSandbox,
    }
}

#[cfg(any(test, target_os = "macos", target_os = "linux"))]
pub(crate) fn seatbelt_profile(
    sandbox: &str,
    network: CommandNetworkMode,
) -> Option<SeatbeltProfile> {
    match sandbox {
        "macos_seatbelt" | "linux_landlock" => Some(write_capable_profile(network)),
        READ_ONLY_SEATBELT | READ_ONLY_LANDLOCK => Some(SeatbeltProfile {
            writes: SeatbeltWrites::Nothing,
            network,
            process_info: SeatbeltProcessInfo::All,
        }),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
fn rendered_profile(sandbox: &str, network: CommandNetworkMode) -> Result<String> {
    seatbelt_profile(sandbox, network)
        .map(|profile| render_seatbelt_profile(&profile))
        .with_context(|| format!("sandbox {sandbox} has no seatbelt profile"))
}

struct ReadOnlyLaunch {
    program: String,
    args: Vec<String>,
    sandbox: &'static str,
    #[cfg_attr(not(any(target_os = "macos", target_os = "linux")), allow(dead_code))]
    network: CommandNetworkMode,
}

fn read_only_launch(
    root: &Path,
    command: &str,
    args: &[String],
    policy: &CommandExecutionPolicy,
) -> std::result::Result<ReadOnlyLaunch, ToolError> {
    let resolved = admit_host_executable(command, root)
        .ok()
        .map(|path| path.to_string_lossy().into_owned());
    let program = resolved.as_deref().unwrap_or(command);
    let sandbox = select_sandbox(policy.mode, host_sandbox_backend())
        .map_err(|reason| policy_denial(policy, reason))?;
    let key = executable_name_lookup_key(command).unwrap_or_else(|| command.to_owned());
    let contained = is_read_only_kernel_sandbox(sandbox);
    Ok(ReadOnlyLaunch {
        program: if contained { command } else { program }.to_owned(),
        args: read_only_launch_args(contained, &key, args),
        sandbox,
        network: kernel_network(
            policy.mode,
            policy.network_mode,
            read_only_reaches_network(&key),
        ),
    })
}

pub(super) fn artifact_policy_denial(message: impl Into<String>) -> ToolError {
    crate::native::command_observability::policy_denied();
    ToolError::reported_failure(FailureClass::PolicyDenied, message.into())
}

pub(super) struct CommandLaunch {
    pub(super) program: String,
    pub(super) args: Vec<String>,
    pub(super) environment: RapidHashMap<String, String>,
    pub(super) sandbox: &'static str,
    pub(super) linux_sandbox: Option<LinuxSandboxConfig>,
    pub(super) writable_root: Option<PathBuf>,
    pub(super) protection: Option<gents_documents::plugin_allowed::CommandProtection>,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub(super) credentials: Option<command_credentials::CredentialProtection>,
}

impl CommandLaunch {
    pub(super) async fn revalidate(&self, call: &gents_loop::tool::ToolCallEnvelope) -> Result<()> {
        if let Some(protection) = &self.protection {
            protection.revalidate()?;
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(credentials) = &self.credentials {
            credentials.revalidate(call).await?;
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let _ = call;
        Ok(())
    }
}

pub(super) async fn prepare_command_launch(
    call: &gents_loop::tool::ToolCallEnvelope,
    source_root: &Path,
    command: &str,
    args: &[String],
    policy: &CommandExecutionPolicy,
) -> std::result::Result<CommandLaunch, ToolError> {
    let mut environment = build_shell_env();
    let artifact = if policy.mode == CommandExecutionMode::ArtifactWrite {
        let scope = crate::runtime_context::tool_runtime_context(call).ok_or_else(|| {
            artifact_policy_denial("artifact_write requires a live sealed workspace request")
        })?;
        if scope.workspace_authority != Some(WorkspaceAuthority::ReadOnly) {
            return Err(artifact_policy_denial(
                "artifact_write requires a ReadOnly workspace binding",
            ));
        }
        let grant = scope.workspace_artifact.ok_or_else(|| {
            artifact_policy_denial("artifact_write requires a runtime-owned artifact grant")
        })?;
        let recorder = gents_session::exec::ownership::process_recorder(call);
        grant
            .validate_for_launch(recorder.as_ref())
            .await
            .map_err(|error| {
                artifact_policy_denial(format!("artifact execution grant rejected: {error:#}"))
            })?;
        let source_root = std::fs::canonicalize(source_root).map_err(|error| {
            artifact_policy_denial(format!("artifact source unavailable: {error}"))
        })?;
        if source_root != grant.source_root() {
            return Err(artifact_policy_denial(
                "artifact grant source does not match the command tool root",
            ));
        }
        environment.insert(
            "CARGO_TARGET_DIR".into(),
            grant.root().join("target").to_string_lossy().into_owned(),
        );
        for name in ["RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER"] {
            environment.insert(name.into(), String::new());
        }
        for name in ["TMPDIR", "TMP", "TEMP"] {
            environment.insert(
                name.into(),
                grant.root().join("tmp").to_string_lossy().into_owned(),
            );
        }
        Some(grant)
    } else {
        None
    };
    let workspace_root = crate::plugin::approval::workspace::command_writable_root(
        crate::runtime_context::host(call).approval.as_ref(),
        source_root,
        policy,
    )
    .map_err(command_guard_error)?;
    let writable_root = artifact
        .as_ref()
        .map(|grant| grant.root())
        .unwrap_or(&workspace_root);
    let launch_root = LaunchRoot::admit(writable_root).map_err(root_admission_error)?;
    if policy.mode == CommandExecutionMode::WorkspaceWrite {
        command_temp::prepare(writable_root, &mut environment).map_err(command_guard_error)?;
    }
    let protection = crate::plugin::approval::workspace::command_guard_home(
        crate::runtime_context::host(call).approval.as_ref(),
    )
    .map_err(command_guard_error)?
    .map(|home| {
        gents_documents::plugin_allowed::CommandProtection::capture(
            &home,
            workspace_write_sandbox_enforced(),
        )
    })
    .transpose()
    .map_err(command_guard_error)?;
    #[cfg(target_os = "macos")]
    let mut firmlinks = None;
    let (mut program, mut argv, sandbox, mut linux_sandbox) = match &protection {
        Some(protection) => {
            #[cfg(target_os = "macos")]
            let firmlinks = macos_firmlinks(&mut firmlinks).await?;
            protected_command_for_policy(
                &launch_root,
                command,
                args,
                policy,
                protection,
                #[cfg(target_os = "macos")]
                firmlinks,
            )
            .map_err(command_guard_error)?
        }
        None => sandboxed_command_for_policy(&launch_root, command, args, policy)?,
    };
    let extra_denied_paths = crate::runtime_context::host(call).sandbox_denied_paths;
    #[cfg(target_os = "macos")]
    let credentials = if policy.mode.protects_credentials()
        && seatbelt_profile(sandbox, policy.effective_network_mode()).is_some()
    {
        let firmlinks = macos_firmlinks(&mut firmlinks).await?.clone();
        let credentials = command_credentials::capture_with_firmlinks(call, firmlinks)
            .await
            .map_err(command_guard_error)?;
        credentials
            .protect_launch(&mut argv)
            .map_err(command_guard_error)?;
        Some(credentials)
    } else {
        None
    };
    #[cfg(target_os = "macos")]
    if !extra_denied_paths.is_empty() {
        let firmlinks = macos_firmlinks(&mut firmlinks).await?;
        apply_macos_denied_paths(&mut program, &mut argv, &extra_denied_paths, firmlinks)
            .map_err(command_guard_error)?;
    }
    #[cfg(target_os = "linux")]
    let credentials = if policy.mode.protects_credentials()
        && seatbelt_profile(sandbox, policy.effective_network_mode()).is_some()
    {
        let credentials = command_credentials::capture(call)
            .await
            .map_err(command_guard_error)?;
        if let Some(config) = linux_sandbox.as_mut() {
            config.denied_paths.extend(credentials.snapshot());
        }
        Some(credentials)
    } else {
        None
    };
    #[cfg(target_os = "linux")]
    apply_linux_denied_paths(&mut linux_sandbox, extra_denied_paths);
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let _ = (&mut program, &mut argv, extra_denied_paths);
    #[cfg(not(target_os = "linux"))]
    let _ = &mut linux_sandbox;
    #[cfg(target_os = "linux")]
    let _ = (&mut program, &mut argv);
    Ok(CommandLaunch {
        program,
        args: argv,
        environment,
        sandbox,
        linux_sandbox,
        writable_root: (policy.mode == CommandExecutionMode::WorkspaceWrite)
            .then(|| writable_root.to_owned()),
        protection,
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        credentials,
    })
}

#[cfg(target_os = "linux")]
fn apply_linux_denied_paths(
    linux_sandbox: &mut Option<LinuxSandboxConfig>,
    extra_denied_paths: Vec<PathBuf>,
) {
    if extra_denied_paths.is_empty() {
        return;
    }
    let needs_hard_link_seccomp =
        gents_session::workspace::sandbox::linux::landlock_abi_version() < Some(2);
    if let Some(config) = linux_sandbox.as_mut() {
        config.denied_paths.extend(extra_denied_paths);
        if needs_hard_link_seccomp {
            config.deny_hard_links = true;
        }
    } else if host_sandbox_backend() == SandboxBackend::LinuxLandlock {
        *linux_sandbox = Some(LinuxSandboxConfig {
            writable_root: None,
            network: CommandNetworkMode::Enabled,
            deny_hard_links: needs_hard_link_seccomp,
            denied_paths: extra_denied_paths,
            allow_writes_outside_denied: true,
        });
    }
}

#[cfg(target_os = "macos")]
async fn load_macos_firmlinks() -> Result<gents_session::workspace::sandbox::MacosFirmlinks> {
    nuclei::task::spawn_blocking(gents_session::workspace::sandbox::MacosFirmlinks::load)
        .join()
        .await
        .map_err(|error| anyhow::anyhow!("macOS firmlink table loader failed: {error}"))?
        .map_err(Into::into)
}

#[cfg(target_os = "macos")]
async fn macos_firmlinks(
    cached: &mut Option<gents_session::workspace::sandbox::MacosFirmlinks>,
) -> std::result::Result<&gents_session::workspace::sandbox::MacosFirmlinks, ToolError> {
    if cached.is_none() {
        *cached = Some(load_macos_firmlinks().await.map_err(command_guard_error)?);
    }
    Ok(cached.as_ref().expect("firmlinks initialized"))
}

#[cfg(target_os = "macos")]
fn apply_macos_denied_paths(
    program: &mut String,
    argv: &mut Vec<String>,
    extra_denied_paths: &[PathBuf],
    firmlinks: &gents_session::workspace::sandbox::MacosFirmlinks,
) -> Result<()> {
    if extra_denied_paths.is_empty() {
        return Ok(());
    }
    if program != SANDBOX_EXEC {
        if host_sandbox_backend() != SandboxBackend::MacosSeatbelt {
            return Ok(());
        }
        let original_program = std::mem::replace(program, SANDBOX_EXEC.to_owned());
        let original_args = std::mem::take(argv);
        argv.push("-p".to_owned());
        argv.push("(version 1)\n(allow default)\n".to_owned());
        argv.push("--".to_owned());
        argv.push(original_program);
        argv.extend(original_args);
    }
    let profile = argv
        .get_mut(1)
        .context("command sandbox profile is unavailable")?;
    let mut parameters = Vec::new();
    let expanded =
        gents_session::workspace::sandbox::expand_macos_denied_paths(extra_denied_paths, firmlinks);
    for (index, path) in expanded.iter().enumerate() {
        profile.push_str(&format!(
            "\n(deny file-read* file-write* file-link (subpath (param \"SANDBOX_DENIED_{index}\")))\n"
        ));
        parameters.push(format!(
            "-DSANDBOX_DENIED_{index}={}",
            path.to_str()
                .context("sandbox denied path is not valid UTF-8")?
        ));
    }
    let parents = command_credentials::denial_ancestors(&expanded);
    for (index, parent) in parents.iter().enumerate() {
        profile.push_str(&format!(
            "\n(deny file-write-unlink (literal (param \"SANDBOX_DENIED_PARENT_{index}\")))\n"
        ));
        parameters.push(format!(
            "-DSANDBOX_DENIED_PARENT_{index}={}",
            parent
                .to_str()
                .context("sandbox denied ancestor is not valid UTF-8")?
        ));
    }
    let boundary = argv
        .iter()
        .position(|arg| arg == "--")
        .context("command sandbox boundary is unavailable")?;
    argv.splice(boundary..boundary, parameters);
    Ok(())
}

pub(super) fn command_guard_error(error: anyhow::Error) -> ToolError {
    crate::native::command_observability::policy_denied();
    ToolError::reported_failure(FailureClass::PolicyDenied, format!("{error:#}"))
}

fn root_admission_error(error: RootAdmissionError) -> ToolError {
    command_guard_error(error.into())
}

pub(crate) struct PreparedDeclaredCli {
    pub(crate) argv: Vec<String>,
    pub(crate) linux_sandbox: Option<LinuxSandboxConfig>,
}

pub(crate) async fn prepare_declared_cli_command(
    call: &gents_loop::tool::ToolCallEnvelope,
    cwd: &Path,
    command: &str,
    args: &[String],
    allowed_prefixes: &[Vec<String>],
) -> std::result::Result<PreparedDeclaredCli, ToolError> {
    let policy = CommandExecutionPolicy::write_capable()
        .with_mode(CommandExecutionMode::Unrestricted)
        .with_allowed_argv_prefixes(
            allowed_prefixes
                .iter()
                .map(|prefix| {
                    std::iter::once(command.to_owned())
                        .chain(prefix.iter().cloned())
                        .collect()
                })
                .collect(),
        );
    let protection = crate::plugin::approval::workspace::command_guard_home(
        crate::runtime_context::host(call).approval.as_ref(),
    )
    .map_err(command_guard_error)?
    .map(|home| {
        gents_documents::plugin_allowed::CommandProtection::capture(
            &home,
            workspace_write_sandbox_enforced(),
        )
    })
    .transpose()
    .map_err(command_guard_error)?;
    let launch_root = LaunchRoot::admit(cwd).map_err(root_admission_error)?;
    let argv: Vec<_> = std::iter::once(command.to_owned())
        .chain(args.iter().cloned())
        .collect();
    crate::plugin::approval::workspace::authorize_command(call, &argv, cwd, cwd, None, &policy)
        .await
        .map_err(command_guard_error)?;
    let extra_denied_paths = crate::runtime_context::host(call).sandbox_denied_paths;
    #[cfg(target_os = "macos")]
    let mut firmlinks = None;
    let (mut program, mut launch_args, mut linux_sandbox) = match protection {
        Some(protection) => {
            protection.revalidate().map_err(command_guard_error)?;
            #[cfg(target_os = "macos")]
            let firmlinks = macos_firmlinks(&mut firmlinks).await?;
            let (program, args, _, linux_sandbox) = protected_command_for_policy(
                &launch_root,
                command,
                args,
                &policy,
                &protection,
                #[cfg(target_os = "macos")]
                firmlinks,
            )
            .map_err(command_guard_error)?;
            (program, args, linux_sandbox)
        }
        None => (command.to_owned(), args.to_vec(), None),
    };
    #[cfg(target_os = "macos")]
    if !extra_denied_paths.is_empty() {
        let firmlinks = macos_firmlinks(&mut firmlinks).await?;
        apply_macos_denied_paths(
            &mut program,
            &mut launch_args,
            &extra_denied_paths,
            firmlinks,
        )
        .map_err(command_guard_error)?;
    }
    #[cfg(target_os = "linux")]
    apply_linux_denied_paths(&mut linux_sandbox, extra_denied_paths);
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let _ = extra_denied_paths;
    #[cfg(not(target_os = "linux"))]
    let _ = &mut linux_sandbox;
    #[cfg(not(target_os = "macos"))]
    let _ = (&mut program, &mut launch_args);
    Ok(PreparedDeclaredCli {
        argv: std::iter::once(program).chain(launch_args).collect(),
        linux_sandbox,
    })
}

type BuiltCommand = (
    String,
    Vec<String>,
    &'static str,
    Option<LinuxSandboxConfig>,
);

#[derive(Debug, thiserror::Error)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
enum RootAdmissionError {
    #[error("command root {} does not resolve", .path.display())]
    Unresolved {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("command root {} is not a directory", .0.display())]
    NotDirectory(PathBuf),
    #[error("command root {} changed after admission", .0.display())]
    Changed(PathBuf),
    #[error("command root {} is not valid UTF-8", .0.display())]
    NotUtf8(PathBuf),
}

/// The root a command launch is built for, fixed when the root is admitted.
/// Seatbelt matches `subpath` against the resolved path a process writes, so
/// on macOS the root is held as its canonical path (`/tmp` is `/private/tmp`)
/// with an open handle on the directory it named; `WRITABLE_ROOT` is rendered
/// only while that path still resolves to that directory.
#[derive(Debug, PartialEq)]
struct LaunchRoot {
    path: PathBuf,
    #[cfg(target_os = "macos")]
    directory: same_file::Handle,
}

impl LaunchRoot {
    #[cfg(target_os = "macos")]
    fn admit(root: &Path) -> std::result::Result<Self, RootAdmissionError> {
        let unresolved = |source: std::io::Error| RootAdmissionError::Unresolved {
            path: root.to_owned(),
            source,
        };
        let path = std::fs::canonicalize(root).map_err(unresolved)?;
        let directory = same_file::Handle::from_path(&path).map_err(unresolved)?;
        if !directory.as_file().metadata().map_err(unresolved)?.is_dir() {
            return Err(RootAdmissionError::NotDirectory(path));
        }
        Ok(Self { path, directory })
    }

    #[cfg(not(target_os = "macos"))]
    fn admit(root: &Path) -> std::result::Result<Self, RootAdmissionError> {
        Ok(Self {
            path: root.to_owned(),
        })
    }

    fn path(&self) -> &Path {
        &self.path
    }

    #[cfg(target_os = "macos")]
    fn seatbelt_writable_root(&self) -> std::result::Result<String, RootAdmissionError> {
        if Self::admit(&self.path)? != *self {
            return Err(RootAdmissionError::Changed(self.path.clone()));
        }
        let path = self
            .path
            .to_str()
            .ok_or_else(|| RootAdmissionError::NotUtf8(self.path.clone()))?;
        Ok(format!("-DWRITABLE_ROOT={path}"))
    }
}

#[cfg(target_os = "macos")]
fn protected_command_for_policy(
    root: &LaunchRoot,
    command: &str,
    args: &[String],
    policy: &CommandExecutionPolicy,
    protection: &gents_documents::plugin_allowed::CommandProtection,
    firmlinks: &gents_session::workspace::sandbox::MacosFirmlinks,
) -> Result<BuiltCommand> {
    let bounded = matches!(
        policy.mode,
        CommandExecutionMode::WorkspaceWrite | CommandExecutionMode::ArtifactWrite
    );
    let read_only = (policy.mode == CommandExecutionMode::ReadOnly)
        .then(|| read_only_launch(root.path(), command, args, policy))
        .transpose()
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let (mut profile, sandbox, command, args) = match &read_only {
        Some(launch) if launch.sandbox == READ_ONLY_SEATBELT => (
            rendered_profile(launch.sandbox, launch.network)?,
            READ_ONLY_SEATBELT,
            launch.program.as_str(),
            launch.args.as_slice(),
        ),
        Some(launch) => (
            "(version 1)\n(allow default)\n".to_owned(),
            "macos_operator_state_guard",
            launch.program.as_str(),
            launch.args.as_slice(),
        ),
        None if bounded => (
            macos_workspace_write_policy(policy.effective_network_mode()),
            "macos_seatbelt",
            command,
            args,
        ),
        None => (
            "(version 1)\n(allow default)\n".to_owned(),
            "macos_operator_state_guard",
            command,
            args,
        ),
    };
    if policy.mode == CommandExecutionMode::ArtifactWrite {
        profile.push_str("\n(deny file-link)\n");
    }
    let mut parameters = vec![root.seatbelt_writable_root()?];
    let mut operator_paths = std::collections::BTreeSet::new();
    for path in protection.paths() {
        operator_paths.extend(firmlinks.aliases(path));
        operator_paths.insert(path.clone());
    }
    for (index, path) in operator_paths.iter().enumerate() {
        profile.push_str(&format!(
            "\n(deny file-read* file-write* (subpath (param \"OPERATOR_{index}\")))\n"
        ));
        parameters.push(format!(
            "-DOPERATOR_{index}={}",
            path.to_str()
                .context("permission path is not valid UTF-8")?
        ));
    }
    let operator_parents = command_credentials::denial_ancestors(&operator_paths);
    for (index, path) in operator_parents.iter().enumerate() {
        profile.push_str(&format!(
            "\n(deny file-write-unlink (literal (param \"OPERATOR_PARENT_{index}\")))\n"
        ));
        parameters.push(format!(
            "-DOPERATOR_PARENT_{index}={}",
            path.to_str()
                .context("permission parent is not valid UTF-8")?
        ));
    }
    let argv = std::iter::once("-p".to_owned())
        .chain(std::iter::once(profile))
        .chain(parameters)
        .chain(["--".to_owned(), command.to_owned()])
        .chain(args.iter().cloned())
        .collect();
    Ok((SANDBOX_EXEC.to_owned(), argv, sandbox, None))
}

#[cfg(target_os = "linux")]
fn protected_command_for_policy(
    root: &LaunchRoot,
    command: &str,
    args: &[String],
    policy: &CommandExecutionPolicy,
    protection: &gents_documents::plugin_allowed::CommandProtection,
) -> Result<BuiltCommand> {
    let bounded = matches!(
        policy.mode,
        CommandExecutionMode::WorkspaceWrite | CommandExecutionMode::ArtifactWrite
    );
    let read_only = (policy.mode == CommandExecutionMode::ReadOnly)
        .then(|| read_only_launch(root.path(), command, args, policy))
        .transpose()
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let (sandbox, program, argv, writable_root, network, allow_writes_outside_denied) =
        match read_only {
            Some(launch) if launch.sandbox == READ_ONLY_LANDLOCK => (
                READ_ONLY_LANDLOCK,
                launch.program,
                launch.args,
                None,
                launch.network,
                false,
            ),
            Some(launch) => (
                "linux_operator_state_guard",
                launch.program,
                launch.args,
                None,
                CommandNetworkMode::Enabled,
                true,
            ),
            None if bounded => (
                "linux_landlock",
                command.to_owned(),
                args.to_vec(),
                Some(root.path().to_path_buf()),
                policy.effective_network_mode(),
                false,
            ),
            None => (
                "linux_operator_state_guard",
                command.to_owned(),
                args.to_vec(),
                None,
                CommandNetworkMode::Enabled,
                true,
            ),
        };
    Ok((
        program,
        argv,
        sandbox,
        Some(LinuxSandboxConfig {
            writable_root,
            network,
            deny_hard_links: policy.mode == CommandExecutionMode::ArtifactWrite,
            denied_paths: protection.paths().to_vec(),
            allow_writes_outside_denied,
        }),
    ))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn protected_command_for_policy(
    _root: &LaunchRoot,
    _command: &str,
    _args: &[String],
    _policy: &CommandExecutionPolicy,
    _protection: &gents_documents::plugin_allowed::CommandProtection,
) -> Result<BuiltCommand> {
    anyhow::bail!("Command isolation for runtime permissions is unavailable on this platform.")
}

fn sandboxed_command_for_policy(
    root: &LaunchRoot,
    command_name: &str,
    args: &[String],
    policy: &CommandExecutionPolicy,
) -> std::result::Result<BuiltCommand, ToolError> {
    if policy.mode == CommandExecutionMode::ReadOnly {
        let launch = read_only_launch(root.path(), command_name, args, policy)?;
        if is_read_only_kernel_sandbox(launch.sandbox) {
            return read_only_kernel_command(launch).map_err(Into::into);
        }
        return Ok((launch.program, launch.args, launch.sandbox, None));
    }
    let sandbox = select_sandbox_for_execution(policy)?;
    match policy.mode {
        CommandExecutionMode::ReadOnly | CommandExecutionMode::Unrestricted => {
            Ok((command_name.to_string(), args.to_vec(), sandbox, None))
        }
        CommandExecutionMode::WorkspaceWrite | CommandExecutionMode::ArtifactWrite => {
            sandboxed_workspace_write_command(
                root,
                command_name,
                args,
                policy.effective_network_mode(),
                sandbox,
                policy.mode == CommandExecutionMode::ArtifactWrite,
            )
            .map_err(Into::into)
        }
    }
}

fn select_sandbox_for_execution(
    policy: &CommandExecutionPolicy,
) -> std::result::Result<&'static str, ToolError> {
    select_sandbox(policy.mode, host_sandbox_backend())
        .map_err(|reason| policy_denial(policy, reason))
}

#[cfg(target_os = "macos")]
fn sandboxed_workspace_write_command(
    root: &LaunchRoot,
    command_name: &str,
    args: &[String],
    network_mode: CommandNetworkMode,
    sandbox: &'static str,
    artifact_only: bool,
) -> Result<BuiltCommand> {
    let mut policy = macos_workspace_write_policy(network_mode);
    if artifact_only {
        policy.push_str("\n(deny file-link)\n");
    }
    let mut sandbox_args = vec![
        "-p".to_string(),
        policy,
        root.seatbelt_writable_root()?,
        "--".to_string(),
        command_name.to_string(),
    ];
    sandbox_args.extend(args.iter().cloned());
    Ok((SANDBOX_EXEC.to_string(), sandbox_args, sandbox, None))
}

#[cfg(target_os = "linux")]
fn sandboxed_workspace_write_command(
    root: &LaunchRoot,
    command_name: &str,
    args: &[String],
    network_mode: CommandNetworkMode,
    sandbox: &'static str,
    artifact_only: bool,
) -> Result<BuiltCommand> {
    Ok((
        command_name.to_string(),
        args.to_vec(),
        sandbox,
        Some(LinuxSandboxConfig {
            writable_root: Some(root.path().to_path_buf()),
            network: network_mode,
            deny_hard_links: artifact_only,
            denied_paths: Vec::new(),
            allow_writes_outside_denied: false,
        }),
    ))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn sandboxed_workspace_write_command(
    _root: &LaunchRoot,
    _command_name: &str,
    _args: &[String],
    _network_mode: CommandNetworkMode,
    _sandbox: &'static str,
    _artifact_only: bool,
) -> Result<BuiltCommand> {
    anyhow::bail!("workspace_write bash requires a kernel sandbox on this build")
}

#[cfg(target_os = "macos")]
fn read_only_kernel_command(launch: ReadOnlyLaunch) -> Result<BuiltCommand> {
    let profile = rendered_profile(launch.sandbox, launch.network)?;
    let argv = ["-p".to_owned(), profile, "--".to_owned(), launch.program]
        .into_iter()
        .chain(launch.args)
        .collect();
    Ok((SANDBOX_EXEC.to_owned(), argv, launch.sandbox, None))
}

#[cfg(target_os = "linux")]
fn read_only_kernel_command(launch: ReadOnlyLaunch) -> Result<BuiltCommand> {
    Ok((
        launch.program,
        launch.args,
        launch.sandbox,
        Some(LinuxSandboxConfig {
            writable_root: None,
            network: launch.network,
            deny_hard_links: false,
            denied_paths: Vec::new(),
            allow_writes_outside_denied: false,
        }),
    ))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn read_only_kernel_command(_launch: ReadOnlyLaunch) -> Result<BuiltCommand> {
    anyhow::bail!("the read-only command sandbox requires a kernel sandbox on this build")
}

#[cfg(target_os = "macos")]
pub(super) fn macos_workspace_write_policy(network_mode: CommandNetworkMode) -> String {
    render_seatbelt_profile(&write_capable_profile(network_mode))
}

/// A read-only profile opens no file for writing except `/dev/null`, so it
/// also refuses creating, renaming, linking, unlinking and changing the mode,
/// owner or times of any file. Processes it starts inherit it.
///
/// Chromium registers its parent/child rendezvous before opening a page. These
/// bootstrap names include its bundle ID and PID; a writable profile permits
/// only the rendezvous namespaces, not unrelated global services or additional
/// filesystem access.
/// See [Chromium's rendezvous owner](https://chromium.googlesource.com/chromium/src/+/main/base/apple/mach_port_rendezvous_mac.cc).
#[cfg(target_os = "macos")]
pub(super) fn render_seatbelt_profile(profile: &SeatbeltProfile) -> String {
    let writable = profile.writes == SeatbeltWrites::WritableRoot;
    let process_info = match profile.process_info {
        SeatbeltProcessInfo::SameSandbox => "(allow process-info* (target same-sandbox))",
        SeatbeltProcessInfo::All => "(allow process-info*)",
    };
    let writable_rules = if writable {
        r#"(allow mach-register
    (global-name-prefix "org.chromium.Chromium.MachPortRendezvousServer.")
    (global-name-prefix "com.google.chrome.for.testing.MachPortRendezvousServer."))
(allow ipc-posix-shm-write*)
(allow file-write* (subpath (param "WRITABLE_ROOT")))
"#
    } else {
        ""
    };
    let network_rules = match (profile.network, writable) {
        (CommandNetworkMode::Disabled | CommandNetworkMode::Inherit, _) => "",
        (CommandNetworkMode::Loopback, _) => {
            r#"(allow network-bind (local ip "localhost:*"))
(allow network-inbound (local ip "localhost:*"))
(allow network-outbound (remote ip "localhost:*"))
"#
        }
        (CommandNetworkMode::Enabled, true) => {
            "(allow network-outbound)\n(allow network-inbound)\n"
        }
        (CommandNetworkMode::Enabled, false) => "(allow network-outbound)\n",
    };
    format!(
        r#"(version 1)
(deny default)
(allow process-exec)
(allow process-fork)
(allow signal (target same-sandbox))
{process_info}
(allow sysctl-read)
(allow mach-lookup)
(allow ipc-posix-sem)
(allow ipc-posix-shm-read*)
(allow file-read*)
(allow file-write-data (literal "/dev/null"))
{writable_rules}{network_rules}"#
    )
}

#[cfg(all(test, target_os = "macos"))]
mod launch_root_tests {
    use super::*;

    fn workspace_write_argv(root: &LaunchRoot) -> Result<Vec<String>> {
        sandboxed_workspace_write_command(
            root,
            "/usr/bin/true",
            &[],
            CommandNetworkMode::Disabled,
            "macos_seatbelt",
            false,
        )
        .map(|(_, argv, _, _)| argv)
    }

    #[test]
    fn symlinked_root_is_admitted_as_its_canonical_directory() {
        let folder = tempfile::tempdir().unwrap();
        let real = folder.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let alias = folder.path().join("alias");
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        let canonical = real.canonicalize().unwrap();
        assert_ne!(alias, canonical);

        let root = LaunchRoot::admit(&alias).unwrap();
        assert_eq!(root.path(), canonical.as_path());
        let parameter = format!("-DWRITABLE_ROOT={}", canonical.display());
        assert!(workspace_write_argv(&root).unwrap().contains(&parameter));
    }

    #[test]
    fn root_replaced_after_admission_is_refused() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("root");
        std::fs::create_dir(&path).unwrap();
        let root = LaunchRoot::admit(&path).unwrap();
        std::fs::rename(&path, folder.path().join("admitted")).unwrap();
        std::fs::create_dir(&path).unwrap();

        assert!(matches!(
            root.seatbelt_writable_root(),
            Err(RootAdmissionError::Changed(_))
        ));
        assert!(workspace_write_argv(&root).is_err());
    }

    #[test]
    fn root_that_no_longer_resolves_is_refused() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("root");
        std::fs::create_dir(&path).unwrap();
        let root = LaunchRoot::admit(&path).unwrap();
        std::fs::rename(&path, folder.path().join("admitted")).unwrap();

        assert!(matches!(
            root.seatbelt_writable_root(),
            Err(RootAdmissionError::Unresolved { .. })
        ));
        assert!(workspace_write_argv(&root).is_err());
        assert!(matches!(
            LaunchRoot::admit(&path),
            Err(RootAdmissionError::Unresolved { .. })
        ));
    }

    #[test]
    fn firmlink_table_errors_fail_closed_as_policy_denied() {
        use gents_session::workspace::sandbox::FirmlinkTableError;

        let missing = FirmlinkTableError::Read {
            path: PathBuf::from("/usr/share/firmlinks"),
            source: std::io::Error::new(std::io::ErrorKind::NotFound, "missing"),
        };
        let error = command_guard_error(missing.into());
        assert!(matches!(
            error,
            ToolError::ReportedFailure {
                class: FailureClass::PolicyDenied,
                ref text,
            } if text.contains("reading macOS firmlink table /usr/share/firmlinks")
        ));

        let missing_users = FirmlinkTableError::MissingRequiredRoot {
            path: PathBuf::from("/usr/share/firmlinks"),
            root: "/Users",
        };
        let error = command_guard_error(missing_users.into());
        assert!(matches!(
            error,
            ToolError::ReportedFailure {
                class: FailureClass::PolicyDenied,
                ref text,
            } if text.contains("missing required mapping for /Users")
        ));
    }
}
