use rapidhash::RapidHashMap;
use std::ffi::OsStr;
use std::io;
use std::os::unix::process::CommandExt;
use std::path::Path;
#[cfg(not(target_os = "macos"))]
use std::path::PathBuf;
use std::process::Stdio;

use nuclei::process::{Child, Command};

use super::super::native_spawn::spawn_nuclei;
use super::native_pipe::OutputWriters;
use crate::workspace::sandbox::LinuxSandboxConfig;

#[cfg(test)]
mod tests;

/// Rust's supplied-PATH fallback forks on macOS, retaining unrelated writers
/// until exec. Resolve each native spawn attempt without that fallback, retaining
/// Darwin's execvP search errors and ENOEXEC shell handling. Without `output`,
/// stdout and stderr are the driver's pipes on the returned child.
pub(super) fn spawn_child(
    program: &str,
    args: &[String],
    cwd: &Path,
    environment: Option<&RapidHashMap<String, String>>,
    piped_stdin: bool,
    linux_sandbox: Option<&LinuxSandboxConfig>,
    output: Option<OutputWriters>,
) -> io::Result<Child> {
    #[cfg(target_os = "linux")]
    let prepared_sandbox = linux_sandbox
        .map(crate::workspace::sandbox::linux::PreparedLinuxSandbox::prepare)
        .transpose()?
        .map(std::sync::Arc::new);
    #[cfg(not(target_os = "linux"))]
    let _ = linux_sandbox;

    let spawn = |executable: &OsStr, script: Option<&OsStr>| {
        let (stdout, stderr) = match &output {
            Some(writers) => (
                Stdio::from(writers.stdout.try_clone()?),
                Stdio::from(writers.stderr.try_clone()?),
            ),
            None => (Stdio::piped(), Stdio::piped()),
        };
        let mut command = Command::new(executable);
        if let Some(script) = script {
            command.arg(script);
        }
        command
            .args(args)
            .current_dir(cwd)
            .stdin(if piped_stdin {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(stdout)
            .stderr(stderr)
            .kill_on_drop(true);
        command.as_std_mut().process_group(0);
        command.as_std_mut().arg0(program);
        if let Some(environment) = environment {
            command.env_clear().envs(environment);
        }
        #[cfg(target_os = "linux")]
        if let Some(sandbox) = prepared_sandbox.clone() {
            // SAFETY: apply_in_child performs only async-signal-safe raw
            // syscalls with buffers prepared before fork.
            unsafe {
                command
                    .as_std_mut()
                    .pre_exec(move || sandbox.apply_in_child());
            }
        }
        let result = spawn_nuclei(&mut command);
        #[cfg(target_os = "linux")]
        if linux_sandbox.is_some_and(|config| {
            config.network == gents_loop::tool_policy::CommandNetworkMode::Loopback
        }) {
            return result.map_err(|error| {
                if error.raw_os_error() != Some(crate::workspace::sandbox::linux::LOOPBACK_DENIED) {
                    return error;
                }
                io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "loopback sandbox denied. Linux must permit user and network namespaces and loopback setup",
                )
            });
        }
        result
    };
    #[cfg(target_os = "macos")]
    if let Some(result) = spawn_supplied_path(program, cwd, environment, &spawn) {
        return result;
    }
    #[cfg(not(target_os = "macos"))]
    if let Some(path) = spawn_path(program, cwd, environment) {
        if let Ok(child) = spawn(path.as_os_str(), None) {
            return Ok(child);
        }
    }
    spawn(OsStr::new(program), None)
}

/// Darwin execvP continues failed PATH candidates, remembers a reachable
/// EACCES, and invokes /bin/sh on ENOEXEC. Its rules are owned by libc:
/// https://github.com/apple-oss-distributions/Libc/blob/main/gen/FreeBSD/exec.c
#[cfg(target_os = "macos")]
fn spawn_supplied_path(
    program: &str,
    cwd: &Path,
    environment: Option<&RapidHashMap<String, String>>,
    mut spawn: impl FnMut(&OsStr, Option<&OsStr>) -> io::Result<Child>,
) -> Option<io::Result<Child>> {
    if program.is_empty() || program.contains('/') || cwd.as_os_str().is_empty() {
        return None;
    }
    let path = environment?.get("PATH")?;
    let absolute_cwd = match std::path::absolute(cwd) {
        Ok(cwd) => cwd,
        Err(error) => return Some(Err(error)),
    };
    if let Err(error) = std::fs::metadata(absolute_cwd.join(".")) {
        return Some(Err(error));
    }
    let mut denied = false;
    for directory in std::env::split_paths(path) {
        if directory
            .as_os_str()
            .len()
            .saturating_add(program.len())
            .saturating_add(2)
            > libc::PATH_MAX as usize
        {
            continue;
        }
        let relative = if directory.as_os_str().is_empty() {
            Path::new(".").join(program)
        } else {
            directory.join(program)
        };
        let candidate = absolute_cwd.join(&relative);
        let error = match spawn(candidate.as_os_str(), None) {
            Ok(child) => return Some(Ok(child)),
            Err(error) => error,
        };
        match error.raw_os_error() {
            None => return Some(Err(error)),
            Some(libc::ENOENT | libc::ENOTDIR | libc::ELOOP | libc::ENAMETOOLONG) => {}
            Some(libc::ENOEXEC) => {
                return Some(spawn(OsStr::new("/bin/sh"), Some(relative.as_os_str())))
            }
            Some(libc::E2BIG | libc::ENOMEM | libc::ETXTBSY) => return Some(Err(error)),
            Some(libc::EACCES) => denied |= std::fs::metadata(&candidate).is_ok(),
            _ if std::fs::metadata(&candidate).is_err() => {}
            _ => return Some(Err(error)),
        }
    }
    Some(Err(io::Error::from_raw_os_error(if denied {
        libc::EACCES
    } else {
        libc::ENOENT
    })))
}

#[cfg(not(target_os = "macos"))]
fn spawn_path(
    program: &str,
    cwd: &Path,
    environment: Option<&RapidHashMap<String, String>>,
) -> Option<PathBuf> {
    if program.is_empty() || program.contains('/') {
        return None;
    }
    let path = environment?.get("PATH")?;
    let cwd = std::path::absolute(cwd).ok()?;
    for directory in std::env::split_paths(path) {
        let candidate = cwd.join(directory).join(program);
        match std::fs::metadata(&candidate) {
            Ok(_) => return Some(candidate),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) => {}
            Err(_) => return None,
        }
    }
    None
}
