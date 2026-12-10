use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, Context as _};
use gents_fs_runner::protocol::{NativeFsRunnerRequest, NativeFsRunnerResponse};

use super::shared::{ToolContext, ToolError};
use gents_loop::tool_call_lifecycle::FailureClass;
use gents_session::exec::{run_managed_exec, ManagedExecOutcome, ManagedExecRequest};

const MAX_NATIVE_RUNNER_OUTPUT_BYTES: usize = 2 * 1024 * 1024;
// The runner truncates its own results; an oversized response fails to decode.
const _: () =
    assert!(gents_fs_runner::MAX_RESPONSE_BYTES + 64 * 1024 < MAX_NATIVE_RUNNER_OUTPUT_BYTES);
/// Per-call cap on the filesystem runner, applied under the request deadline. It stops a stuck or pathological walk; the model narrows the path or pattern rather than raising it.
const MAX_FS_RUNNER_SECONDS: i64 = 120;

/// The executables native tools start, named where the process starts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NativeExecutables {
    /// This process's executable, which serves the hidden
    /// `__native-fs-runner` and `__plugin-build` commands.
    pub host: Option<PathBuf>,
    /// A standalone `gents-fs-runner` that serves the filesystem tools in
    /// place of `host`.
    pub fs_runner: Option<PathBuf>,
    /// The built page `ux preview` renders in, for a build that carries
    /// none beside it.
    pub ux_preview_assets: Option<PathBuf>,
}

fn effective_deadline(
    request_deadline: Option<chrono::DateTime<chrono::Utc>>,
    now: chrono::DateTime<chrono::Utc>,
) -> chrono::DateTime<chrono::Utc> {
    let cap = now + chrono::Duration::seconds(MAX_FS_RUNNER_SECONDS);
    request_deadline.map_or(cap, |deadline| deadline.min(cap))
}

/// When the request deadline expired, the dispatcher's envelope resolves to
/// `ToolOutcome::TimedOut` before this text is model-facing; a per-call cap
/// expiry is an ordinary model-actionable tool result.
fn fs_runner_timed_out_result(
    tool_name: &str,
    request_deadline: Option<chrono::DateTime<chrono::Utc>>,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    if request_deadline.is_some_and(|deadline| now >= deadline) {
        return format!(
            "native filesystem runner for {tool_name} was stopped at the request deadline"
        );
    }
    format!(
        "native filesystem runner for {tool_name} exceeded the {MAX_FS_RUNNER_SECONDS}s per-call cap and was stopped before completing. Narrow the path or pattern (a more specific anchor prunes the walk), or split the search into smaller calls."
    )
}

fn fs_runner_timed_out_error(
    tool_name: &str,
    request_deadline: Option<chrono::DateTime<chrono::Utc>>,
    now: chrono::DateTime<chrono::Utc>,
) -> ToolError {
    ToolError::reported_failure(
        FailureClass::External,
        fs_runner_timed_out_result(tool_name, request_deadline, now),
    )
}

#[derive(Clone)]
pub(crate) struct NativeFsRunner {
    root: PathBuf,
    base: PathBuf,
    executables: Arc<NativeExecutables>,
    #[cfg(test)]
    blocker: Option<std::sync::Arc<gents_fs_runner::TraversalBlocker>>,
}

impl NativeFsRunner {
    pub(crate) fn new(context: &ToolContext) -> Self {
        Self {
            root: context.root(),
            base: context.base(),
            executables: context.native_executables(),
            #[cfg(test)]
            blocker: context.runner_blocker(),
        }
    }

    pub(crate) async fn glob_paths(
        &self,
        call: &gents_loop::tool::ToolCallEnvelope,
        pattern: &str,
        max_matches: usize,
    ) -> Result<Vec<PathBuf>, ToolError> {
        let base = self.effective_base(call);
        let raw = self
            .run(
                call,
                NativeFsRunnerRequest::Glob(gents_fs_runner::protocol::GlobArgs {
                    pattern: pattern.to_string(),
                    path: None,
                    max_matches,
                    raw_json: true,
                    max_entries_visited: None,
                    max_wall_ms: None,
                }),
                "lsp",
            )
            .await?;
        Ok(parse_glob_match_paths(&raw, &base))
    }

    pub(super) async fn run(
        &self,
        call: &gents_loop::tool::ToolCallEnvelope,
        request: NativeFsRunnerRequest,
        tool_name: &'static str,
    ) -> Result<String, ToolError> {
        let runner = resolve_runner_command(
            &self.executables,
            &self.effective_root(call),
            &self.effective_base(call),
        )?;
        #[cfg(test)]
        let runner = self.with_blocker_args(runner);
        self.run_resolved(call, request, tool_name, runner).await
    }

    #[cfg(test)]
    fn with_blocker_args(&self, mut runner: RunnerCommand) -> RunnerCommand {
        if let Some(blocker) = &self.blocker {
            runner.argv.extend(blocker.to_args());
        }
        runner
    }

    async fn run_resolved(
        &self,
        call: &gents_loop::tool::ToolCallEnvelope,
        request: NativeFsRunnerRequest,
        tool_name: &'static str,
        runner: RunnerCommand,
    ) -> Result<String, ToolError> {
        let runtime = crate::runtime_context::tool_runtime_context(call);
        let request_deadline = runtime.as_ref().and_then(|runtime| runtime.deadline_at);
        let deadline_at = Some(effective_deadline(request_deadline, chrono::Utc::now()));
        let cancellation_token = runtime
            .as_ref()
            .map(|runtime| runtime.cancellation_token.clone())
            .unwrap_or_default();
        let root = self.effective_root(call);
        let (argv, environment, linux_sandbox) = if runtime
            .as_ref()
            .is_some_and(|scope| scope.workspace_artifact.is_some())
        {
            // Artifact scope must use the shared grant validation, sandbox and
            // derived environment; never an unsandboxed fallback.
            let constraints = super::CommandConstraints {
                allowed_argv_prefixes: Vec::new(),
                forbidden_argv_prefixes: Vec::new(),
                network_mode: super::CommandNetworkMode::Disabled,
                execution_mode: super::CommandExecutionMode::ArtifactWrite,
                sandbox: super::CommandExecutionMode::ArtifactWrite,
                deny_all_argv: false,
                deny_git_metadata_writes: true,
            };
            let command = super::prepare_managed_command(
                call,
                &root,
                &runner.argv[0],
                &runner.argv[1..],
                &constraints,
            )
            .await?;
            let mut argv = vec![command.program.to_string_lossy().into_owned()];
            argv.extend(command.args);
            (argv, Some(command.environment), command.linux_sandbox)
        } else {
            (runner.argv, None, None)
        };
        let stdin = serde_json::to_vec(&request)
            .with_context(|| format!("serializing native filesystem request for {tool_name}"))?;
        if stdin.len() > gents_fs_runner::MAX_REQUEST_BYTES {
            return Err(ToolError::reported_failure(
                FailureClass::ArgumentInvalid,
                format!(
                    "{tool_name} arguments exceed the filesystem runner's {}-byte request limit",
                    gents_fs_runner::MAX_REQUEST_BYTES
                ),
            ));
        }

        match run_managed_exec(ManagedExecRequest {
            argv,
            cwd: runner.cwd,
            deadline_at,
            cancellation_token,
            max_output_bytes: MAX_NATIVE_RUNNER_OUTPUT_BYTES,
            stdin,
            environment,
            tool_name: Some(tool_name.to_string()),
            live_output: None,
            process_recorder: gents_session::exec::ownership::process_recorder(call),
            linux_sandbox,
        })
        .await
        {
            ManagedExecOutcome::Exited {
                code,
                stdout,
                stderr,
                stdout_truncated,
                stderr_truncated,
            } => handle_exited(
                tool_name,
                code,
                stdout,
                stderr,
                stdout_truncated,
                stderr_truncated,
            ),
            ManagedExecOutcome::TimedOut { .. } => Err(fs_runner_timed_out_error(
                tool_name,
                request_deadline,
                chrono::Utc::now(),
            )),
            // The dispatcher's envelope polls its (fired) cancellation branch
            // first, so this never becomes model-facing.
            ManagedExecOutcome::Cancelled { .. } => Ok(format!(
                "native filesystem runner for {tool_name} was cancelled"
            )),
            ManagedExecOutcome::SpawnFailed { error } => Err(anyhow!(
                "native filesystem runner for {tool_name} failed to spawn: {error}"
            )
            .into()),
        }
    }

    fn effective_root(&self, call: &gents_loop::tool::ToolCallEnvelope) -> PathBuf {
        crate::runtime_context::tool_runtime_context(call)
            .and_then(|runtime| runtime.workspace_root)
            .unwrap_or_else(|| self.root.clone())
    }

    fn effective_base(&self, call: &gents_loop::tool::ToolCallEnvelope) -> PathBuf {
        let root = self.effective_root(call);
        let runtime_base = crate::runtime_context::tool_runtime_context(call)
            .and_then(|runtime| runtime.workspace_cwd)
            .and_then(|base| resolve_base_dir(&root, &base).ok());
        runtime_base.unwrap_or_else(|| resolve_base_dir(&root, &self.base).unwrap_or(root))
    }
}

struct RunnerCommand {
    argv: Vec<String>,
    cwd: PathBuf,
}

fn resolve_runner_command(
    executables: &NativeExecutables,
    root: &Path,
    base: &Path,
) -> Result<RunnerCommand, ToolError> {
    if let Some(runner) = &executables.fs_runner {
        return Ok(RunnerCommand {
            argv: runner_argv(runner.to_string_lossy().into_owned(), root, base),
            cwd: base.to_path_buf(),
        });
    }

    if let Some(host) = &executables.host {
        return Ok(RunnerCommand {
            argv: self_runner_argv(host.to_string_lossy().into_owned(), root, base),
            cwd: base.to_path_buf(),
        });
    }

    if let Some(candidate) = adjacent_runner_binary() {
        return Ok(RunnerCommand {
            argv: runner_argv(candidate.to_string_lossy().into_owned(), root, base),
            cwd: base.to_path_buf(),
        });
    }

    Err(anyhow!(
        "native filesystem runner binary not found; serve with --fs-runner, install gents-fs-runner next to the gents binary, or run a gents binary with the built-in native filesystem runner"
    )
    .into())
}

fn runner_argv(program: String, root: &Path, base: &Path) -> Vec<String> {
    let mut argv = vec![
        program,
        "--root".to_string(),
        root.to_string_lossy().into_owned(),
    ];
    if base != root {
        argv.push("--base".to_string());
        argv.push(base.to_string_lossy().into_owned());
    }
    argv
}

fn self_runner_argv(program: String, root: &Path, base: &Path) -> Vec<String> {
    let mut argv = vec![
        program,
        "__native-fs-runner".to_string(),
        "--root".to_string(),
        root.to_string_lossy().into_owned(),
    ];
    if base != root {
        argv.push("--base".to_string());
        argv.push(base.to_string_lossy().into_owned());
    }
    argv
}

fn resolve_base_dir(root: &Path, base: &Path) -> Result<PathBuf, ToolError> {
    let canonical =
        std::fs::canonicalize(base).context("resolving native filesystem base directory")?;
    if canonical.is_dir() && canonical.starts_with(root) {
        Ok(canonical)
    } else {
        Err(
            anyhow!("native filesystem base is outside workspace/root or is not a directory")
                .into(),
        )
    }
}

pub(super) fn cargo_profile_dir(executable: &Path) -> Option<&Path> {
    let parent = executable.parent()?;
    if parent.file_name().and_then(|name| name.to_str()) == Some("deps") {
        return parent.parent();
    }
    if parent.file_name().and_then(|name| name.to_str()) == Some("out") {
        let build_dir = parent.parent()?.parent()?.parent()?;
        if build_dir.file_name().and_then(|name| name.to_str()) == Some("build") {
            return build_dir.parent();
        }
    }
    None
}

pub(super) fn adjacent_runner_binary() -> Option<PathBuf> {
    let exe_name = if cfg!(windows) {
        "gents-fs-runner.exe"
    } else {
        "gents-fs-runner"
    };

    let current = std::env::current_exe().ok()?;
    let mut dirs = Vec::new();
    if let Some(parent) = current.parent() {
        dirs.push(parent.to_path_buf());
        if let Some(profile_dir) = cargo_profile_dir(&current) {
            dirs.push(profile_dir.to_path_buf());
        }
        if let Some(grandparent) = parent.parent() {
            dirs.push(grandparent.to_path_buf());
        }
    }

    dirs.into_iter()
        .map(|dir| dir.join(exe_name))
        .find(|candidate| candidate.is_file())
}

fn handle_exited(
    tool_name: &'static str,
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    stdout_truncated: bool,
    stderr_truncated: bool,
) -> Result<String, ToolError> {
    let response = decode_runner_response(&stdout);
    if code == Some(0) {
        let response = response?;
        if response.ok {
            return response.output.ok_or_else(|| {
                anyhow!("native filesystem runner for {tool_name} returned no output").into()
            });
        }
        return Err(anyhow!(
            "native filesystem runner for {tool_name} returned an error: {}",
            response
                .error
                .unwrap_or_else(|| "unknown error".to_string())
        )
        .into());
    }

    let exit_label = code
        .map(|value| format!("code {value}"))
        .unwrap_or_else(|| "signal".to_string());
    if let Ok(response) = response {
        if let Some(error) = response.error {
            return Err(anyhow!(
                "native filesystem runner for {tool_name} exited with {exit_label}: {error}"
            )
            .into());
        }
    }

    let stderr = String::from_utf8_lossy(&stderr);
    let stdout_preview = String::from_utf8_lossy(&stdout);
    let stderr_suffix = if stderr_truncated { " (truncated)" } else { "" };
    let stdout_suffix = if stdout_truncated { " (truncated)" } else { "" };
    Err(anyhow!(
        "native filesystem runner for {tool_name} exited with {exit_label}; stderr={}{stderr_suffix}; stdout={}{stdout_suffix}",
        truncate_error_preview(&stderr),
        truncate_error_preview(&stdout_preview)
    )
    .into())
}

fn decode_runner_response(stdout: &[u8]) -> Result<NativeFsRunnerResponse, ToolError> {
    serde_json::from_slice(stdout)
        .context("decoding native filesystem runner response")
        .map_err(Into::into)
}

pub(crate) fn parse_glob_match_paths(raw: &str, base: &Path) -> Vec<PathBuf> {
    let value: serde_json::Value = serde_json::from_str(raw).unwrap_or(serde_json::Value::Null);
    value
        .get("matches")
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("path").and_then(serde_json::Value::as_str))
                .map(|rel| {
                    let candidate = PathBuf::from(rel);
                    if candidate.is_absolute() {
                        candidate
                    } else {
                        base.join(rel)
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

fn truncate_error_preview(text: &str) -> String {
    const MAX_ERROR_PREVIEW_CHARS: usize = 1_000;
    if text.chars().count() <= MAX_ERROR_PREVIEW_CHARS {
        return text.to_string();
    }
    format!(
        "{}... [truncated]",
        text.chars()
            .take(MAX_ERROR_PREVIEW_CHARS)
            .collect::<String>()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration as ChronoDuration, Utc};

    #[cfg(target_os = "macos")]
    #[nuclei::test]
    async fn artifact_native_runner_uses_shared_sandbox_and_rejects_stale_grant() {
        let mut fixture = gents_session::workspace::artifact_test_fixture(&[]).await;
        let source = fixture.grant.source_root().to_path_buf();
        let original = std::fs::read(source.join("README.md")).unwrap();
        let context = ToolContext::new(source.clone(), false).unwrap();
        let runner = NativeFsRunner::new(&context);
        let scope = crate::runtime_context::ToolWorkspaceScope {
            runtime_home: None,
            workspace_cwd: Some(source.clone()),
            workspace_root: Some(source.clone()),
            workspace_authority: Some(crate::native::WorkspaceAuthority::ReadOnly),
            workspace_artifact: Some(fixture.grant.clone()),
        };
        let request = || {
            NativeFsRunnerRequest::ListFiles(gents_fs_runner::protocol::ListFilesArgs {
                path: None,
                recursive: false,
                max_entries: 10,
                raw_json: false,
                max_entries_visited: None,
                max_wall_ms: None,
            })
        };
        let command = || RunnerCommand {
            argv: vec![
                "/bin/sh".into(),
                "-c".into(),
                r#"cat README.md > "$CARGO_TARGET_DIR/native-readback" || exit 31
if printf changed > README.md; then exit 32; fi
printf '{"ok":true,"output":"sandboxed read","error":null}'"#
                    .into(),
            ],
            cwd: source.clone(),
        };
        let scope_call = crate::runtime_context::entered_with_workspace_overlay(
            &gents_loop::tool::ToolCallEnvelope::default(),
            scope.clone(),
            gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
                None,
                nuclei::sync::CancellationToken::new(),
            ),
        );
        let output = runner
            .run_resolved(&scope_call, request(), "glob", command())
            .await
            .unwrap();
        assert_eq!(output, "sandboxed read");
        assert_eq!(std::fs::read(source.join("README.md")).unwrap(), original);
        assert_eq!(
            std::fs::read(fixture.grant.root().join("target/native-readback")).unwrap(),
            original
        );
        std::fs::remove_file(fixture.grant.root().join("target/native-readback")).unwrap();
        fixture
            .owner
            .terminalize_owned(
                gents_session::request::lifecycle::RequestTerminalOutcome::Failed,
                gents_protocol::output::TerminalOutput::NoMessage,
                Some("end reader incarnation"),
            )
            .await
            .unwrap();
        let scope_call = crate::runtime_context::entered_with_workspace_overlay(
            &gents_loop::tool::ToolCallEnvelope::default(),
            scope,
            gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
                None,
                nuclei::sync::CancellationToken::new(),
            ),
        );
        let error = runner
            .run_resolved(&scope_call, request(), "glob", command())
            .await
            .unwrap_err();
        assert!(!error.to_string().is_empty());
        assert!(!fixture.grant.root().join("target/native-readback").exists());
        assert_eq!(std::fs::read(source.join("README.md")).unwrap(), original);
    }

    #[test]
    fn cap_expiry_before_request_deadline_is_an_ordinary_tool_result() {
        let now = Utc::now();
        let result = fs_runner_timed_out_result("grep", Some(now + ChronoDuration::hours(12)), now);
        assert!(result.contains("per-call cap"), "{result}");
    }

    #[test]
    fn cap_expiry_without_request_deadline_is_an_ordinary_tool_result() {
        let now = Utc::now();
        let result = fs_runner_timed_out_result("grep", None, now);
        assert!(result.contains("per-call cap"), "{result}");
    }

    #[test]
    fn expired_request_deadline_yields_deadline_text() {
        let now = Utc::now();
        let deadline = now - ChronoDuration::seconds(1);
        let result = fs_runner_timed_out_result("grep", Some(deadline), now);
        assert!(result.contains("request deadline"), "{result}");
    }
}
