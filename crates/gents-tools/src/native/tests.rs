use gents_protocol::tool_names::{AGENT_TOOL_NAME, AGENT_TOOL_NAMES, PROCESS_TOOL_NAME};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

#[cfg(target_os = "macos")]
mod workspace_artifact_admission;
mod workspace_command_policy;
mod workspace_file_permissions;
#[cfg(unix)]
mod workspace_permissions;

use super::args::{
    BashArgs, EditArgs, EditFileArgs, GlobArgs, GrepArgs, ListFilesArgs, ReadFileArgs,
    ReadOnlyBashArgs, WriteFileArgs,
};
use super::bash_tools::{ReadOnlyBashTool, UnrestrictedBashTool};
use super::file_tools::edit_file::EditFileTool;
use super::file_tools::read_tools::{GlobTool, GrepTool, ListFilesTool, ReadFileTool};
use super::file_tools::write_file::WriteFileTool;
use super::shared::{
    build_shell_env_from_vars, validate_command_policy, CommandExecutionMode,
    CommandExecutionPolicy, CommandNetworkMode, ToolContext, ToolError, WorkspaceAuthority,
    FALLBACK_PATH,
};
use super::*;

#[nuclei::test]
async fn native_tool_definitions_include_model_facing_defaults_and_constraints() {
    let root = temp_root("gents-tool-definitions");
    let context = ToolContext::new(root.clone(), false).unwrap();

    let list_tool = ListFilesTool::new(context.clone(), DEFAULT_MAX_LIST_ENTRIES);
    let list_def = gents_loop::tool::Tool::definition(&list_tool, String::new()).await;
    assert!(list_def.parameters.get("required").is_none());
    assert_eq!(list_def.parameters["properties"]["path"]["default"], ".");
    assert_eq!(
        list_def.parameters["properties"]["recursive"]["default"],
        false
    );
    assert_eq!(
        list_def.parameters["properties"]["max_entries"]["maximum"],
        DEFAULT_MAX_LIST_ENTRIES
    );
    assert!(
        list_def.parameters["properties"]["max_entries"]["description"]
            .as_str()
            .unwrap()
            .contains("capped by the tool")
    );

    let read_tool = ReadFileTool::new(context.clone(), DEFAULT_MAX_FILE_CHARS);
    let read_def = gents_loop::tool::Tool::definition(&read_tool, String::new()).await;
    assert_eq!(read_def.parameters["required"], serde_json::json!(["path"]));
    assert_eq!(
        read_def.parameters["properties"]["start_line"]["default"],
        1
    );
    assert_eq!(
        read_def.parameters["properties"]["max_chars"]["maximum"],
        DEFAULT_MAX_FILE_CHARS
    );

    let write_tool = WriteFileTool::new(context.clone());
    let read_only = ReadOnlyBashTool::new(
        context.clone(),
        Duration::from_secs(DEFAULT_COMMAND_TIMEOUT_SECS),
        vec!["cmp".into(), "sha256sum".into()],
    );
    let read_only_def = gents_loop::tool::Tool::definition(&read_only, String::new()).await;
    let commands = read_only_def.parameters["properties"]["command"]["description"]
        .as_str()
        .unwrap();
    assert!(commands.contains("cmp, sha256sum"));
    assert!(
        !commands.contains("curl"),
        "advertise the configured policy, not a parallel catalog"
    );
    let write_def = gents_loop::tool::Tool::definition(&write_tool, String::new()).await;
    assert_eq!(
        write_def.parameters["required"],
        serde_json::json!(["path", "content"])
    );
    assert!(write_def.parameters["properties"]["content"]["description"]
        .as_str()
        .unwrap()
        .contains("Existing file contents are replaced"));
    assert!(write_def.parameters["properties"]["expected_content_hash"].is_object());
    assert_eq!(
        write_def.parameters["properties"]["overwrite"]["default"],
        false
    );

    let bash_tool = UnrestrictedBashTool::new(
        ToolContext::new(root, false).unwrap(),
        Duration::from_secs(DEFAULT_COMMAND_TIMEOUT_SECS),
    )
    .with_background_lifetime(Duration::from_secs(7_200));
    let bash_def = gents_loop::tool::Tool::definition(&bash_tool, String::new()).await;
    assert_eq!(
        bash_def.parameters["required"],
        serde_json::json!(["command"])
    );
    assert_eq!(
        bash_def.parameters["properties"]["args"]["default"],
        serde_json::json!([])
    );
    assert_eq!(
        bash_def.parameters["properties"]["timeout_secs"]["maximum"],
        DEFAULT_COMMAND_TIMEOUT_SECS
    );
    assert_eq!(
        bash_def.parameters["properties"]["timeout_secs"]["default"],
        DEFAULT_COMMAND_TIMEOUT_SECS
    );
    let timeout_description = bash_def.parameters["properties"]["timeout_secs"]["description"]
        .as_str()
        .unwrap();
    assert!(
        timeout_description.contains("7200"),
        "schema must state the configured background lifetime: {timeout_description}"
    );
}

#[nuclei::test]
async fn bash_schema_advertises_decoupled_default_and_max() {
    let root = temp_root("gents-decoupled-timeout");
    let tool = UnrestrictedBashTool::with_policy(
        ToolContext::new(root, false).unwrap(),
        Duration::from_secs(600),
        Duration::from_secs(3_600),
        DEFAULT_MAX_COMMAND_CHARS,
        CommandExecutionPolicy::write_capable(),
    );
    let def = gents_loop::tool::Tool::definition(&tool, String::new()).await;
    assert_eq!(def.parameters["properties"]["timeout_secs"]["default"], 600);
    assert_eq!(
        def.parameters["properties"]["timeout_secs"]["maximum"],
        3_600
    );
    let description = def.parameters["properties"]["timeout_secs"]["description"]
        .as_str()
        .unwrap();
    assert!(description.contains("600"), "{description}");
    assert!(description.contains("3600"), "{description}");
}

#[nuclei::test]
async fn workspace_write_bash_names_its_process_limits() {
    let root = temp_root("gents-workspace-process-limits");
    let tool = UnrestrictedBashTool::with_policy(
        ToolContext::new(root, false).unwrap(),
        Duration::from_secs(5),
        Duration::from_secs(5),
        DEFAULT_MAX_COMMAND_CHARS,
        CommandExecutionPolicy::write_capable().with_mode(CommandExecutionMode::WorkspaceWrite),
    );
    let description = gents_loop::tool::Tool::definition(&tool, String::new())
        .await
        .description;
    match gents_session::workspace::sandbox::host_sandbox_backend() {
        gents_session::workspace::sandbox::SandboxBackend::MacosSeatbelt => {
            assert!(
                description.contains(
                    "ps and kill cannot see or signal processes this command did not start"
                ),
                "{description}"
            );
        }
        gents_session::workspace::sandbox::SandboxBackend::LinuxLandlock => {
            assert!(
                description.contains("workspace_write policy (sandbox confines writes to root)"),
                "{description}"
            );
            assert!(
                !description.contains("ps and kill"),
                "Linux Landlock must not promise Seatbelt process isolation: {description}"
            );
        }
        gents_session::workspace::sandbox::SandboxBackend::None => {
            assert!(
                description.contains("requires a host kernel sandbox"),
                "{description}"
            );
        }
    }
    #[cfg(target_os = "macos")]
    {
        let output = gents_loop::tool::Tool::call(
            &tool,
            serde_json::from_value(serde_json::json!({"command":"ps -p 1 -o pid="})).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await;
        let text = match output {
            Ok(text) => text,
            Err(error) => error.to_string(),
        };
        assert!(text.contains("Operation not permitted"), "{text}");
    }
}

#[nuclei::test]
async fn session_message_tools_follow_enabled_and_agent_new_needs_a_target() {
    let disabled = AgentToolConfig {
        targets: agent_targets("worker"),
        enabled: false,
    };
    assert!(agent_tool_names(&disabled).is_empty());
    assert!(build_agent_tools(disabled).is_empty());

    let no_targets = AgentToolConfig {
        targets: Vec::new(),
        enabled: true,
    };
    assert_eq!(
        agent_tool_names(&no_targets),
        vec![AGENT_TOOL_NAME.to_string()]
    );
    let no_target_tools = build_agent_tools(no_targets);
    assert_eq!(
        no_target_tools
            .iter()
            .map(|tool| tool.name())
            .collect::<Vec<_>>(),
        [AGENT_TOOL_NAME]
    );
    let no_target_def = no_target_tools[0].definition(String::new()).await;
    assert!(
        !no_target_def.description.contains("new <agent>"),
        "{}",
        no_target_def.description
    );
    assert!(
        no_target_def.description.contains("message <session_id>"),
        "{}",
        no_target_def.description
    );

    let enabled = AgentToolConfig {
        targets: agent_targets("worker"),
        enabled: true,
    };
    assert_eq!(
        agent_tool_names(&enabled),
        AGENT_TOOL_NAMES
            .iter()
            .map(|name| name.to_string())
            .collect::<Vec<_>>()
    );
    let enabled_tools = build_agent_tools(enabled);
    let enabled_def = enabled_tools[0].definition(String::new()).await;
    assert!(
        enabled_def
            .description
            .contains("new <agent> (targets: worker)"),
        "{}",
        enabled_def.description
    );
}

#[test]
fn native_tool_backgroundable_capability_is_explicit() {
    let root = temp_root("gents-backgroundable-capability");
    let tools = ToolSet::readwrite(root);
    let backgroundable = tools.backgroundable_tool_names();

    assert!(backgroundable.contains(&"bash".to_string()));
    assert!(tools.is_backgroundable_tool_name("bash"));
    assert!(!tools.is_backgroundable_tool_name("read"));
    assert!(!tools.is_backgroundable_tool_name("glob"));
    assert!(!tools.is_backgroundable_tool_name("grep"));
}

#[test]
fn background_tool_names_are_gated_by_allowlist() {
    let disabled = BackgroundToolConfig {
        allowlist: Vec::new(),
        timeouts: Default::default(),
        limit: Default::default(),
    };
    assert!(background_tool_names(&disabled).is_empty());

    let enabled = BackgroundToolConfig {
        allowlist: vec!["bash".to_string()],
        timeouts: Default::default(),
        limit: Default::default(),
    };
    assert_eq!(
        background_tool_names(&enabled),
        vec![PROCESS_TOOL_NAME.to_string()]
    );
}

#[nuclei::test]
async fn process_tool_decodes_only_its_advertised_schema() {
    use gents_loop::tool::parse_tool_args;
    use gents_session::session::tool_output_rows::{ProcessCommand, ProcessToolParams};

    let tools = build_background_tools(BackgroundToolConfig {
        allowlist: vec!["bash".to_string()],
        timeouts: Default::default(),
        limit: Default::default(),
    });
    assert_eq!(tools.len(), 1);
    let process = tools[0].definition(String::new()).await;
    assert_eq!(process.name, PROCESS_TOOL_NAME);
    assert_eq!(process.parameters["required"], serde_json::json!(["argv"]));
    assert_eq!(process.parameters["properties"]["argv"]["type"], "array");
    assert_eq!(
        process.parameters["properties"]["options"]["type"],
        "object"
    );
    assert_eq!(process.parameters["additionalProperties"], false);
    assert!(
        process.description.contains("bash"),
        "{}",
        process.description
    );

    for rejected in [
        r#"{"tool_name":"bash","args":{}}"#,
        r#"{"argv":["spawn","bash"],"command":"true"}"#,
        r#"{"argv":["spawn","bash"],"options":{"arguments":[]}}"#,
        r#"{"argv":["spawn","bash"],"options":{"arguments":"{\"command\":\"true\"}"}}"#,
        r#"{"argv":["spawn","bash"],"options":{"command":"true"}}"#,
    ] {
        let parsed = parse_tool_args::<ProcessToolParams>(rejected)
            .ok()
            .and_then(|params| params.parse().ok());
        assert!(
            parsed.is_none(),
            "process decoded input its contract does not advertise: {rejected}"
        );
    }
    let accepted = parse_tool_args::<ProcessToolParams>(
        r#"{"argv":["spawn","bash"],"options":{"arguments":{"command":"true","args":[],"timeout_secs":25}}}"#,
    )
    .unwrap()
    .parse()
    .unwrap();
    let ProcessCommand::Spawn(spawn) = accepted else {
        panic!("expected ProcessCommand::Spawn, got {accepted:?}");
    };
    assert_eq!(spawn.tool_name, "bash");
    assert_eq!(spawn.args["command"], "true");
}

#[nuclei::test]
async fn session_message_tool_definitions_register_expected_surface() {
    let config = AgentToolConfig {
        targets: agent_targets("research"),
        enabled: true,
    };
    let tools = build_agent_tools(config);
    let names = tools.iter().map(|tool| tool.name()).collect::<Vec<_>>();
    assert_eq!(
        names,
        AGENT_TOOL_NAMES
            .iter()
            .map(|name| name.to_string())
            .collect::<Vec<_>>()
    );

    let agent = tools[0].definition(String::new()).await;
    assert_eq!(agent.name, AGENT_TOOL_NAME);
    assert_eq!(agent.parameters["required"], serde_json::json!(["argv"]));
    assert_eq!(agent.parameters["additionalProperties"], false);
    assert!(
        agent
            .description
            .contains("new <agent> (targets: research)"),
        "{}",
        agent.description
    );

    let envelope = gents_loop::tool::ToolCallEnvelope::default();
    let new_help: serde_json::Value = serde_json::from_str(
        &tools[0]
            .call(r#"{"argv":["help","new"]}"#.into(), &envelope)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(new_help["allowed_targets"][0]["name"], "research");
    for field in ["prompt", "task", "title"] {
        assert!(
            new_help["options"].get(field).is_some(),
            "agent new advertises {field}"
        );
    }
    for absent in ["await_mode", "workspace", "deadline"] {
        assert!(
            new_help["options"].get(absent).is_none(),
            "agent new has no {absent}: a started session is always background work"
        );
    }

    let message_help: serde_json::Value = serde_json::from_str(
        &tools[0]
            .call(r#"{"argv":["help","message"]}"#.into(), &envelope)
            .await
            .unwrap(),
    )
    .unwrap();
    for field in ["session_id", "message", "prompt", "task", "delivery"] {
        assert!(
            message_help["options"].get(field).is_some(),
            "agent message advertises {field}"
        );
    }

    let interrupt_help: serde_json::Value = serde_json::from_str(
        &tools[0]
            .call(r#"{"argv":["help","interrupt"]}"#.into(), &envelope)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(interrupt_help["options"].get("session_id").is_some());

    let list_help: serde_json::Value = serde_json::from_str(
        &tools[0]
            .call(r#"{"argv":["help","list"]}"#.into(), &envelope)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(list_help["options"], serde_json::json!({}));
}

fn agent_targets(name: &str) -> Vec<gents_documents::AgentTargetDocument> {
    vec![gents_documents::AgentTargetDocument {
        target_id: format!("{name}-target"),
        node_did: "did:key:zTest".to_string(),
        target_node_did: "did:key:zTest".to_string(),
        agent_did: name.to_string(),
        name: name.to_string(),
        description: None,
        tags: Vec::new(),
    }]
}

fn temp_root(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("{name}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn ensure_native_fs_runner_for_test() {
    static BUILT: OnceLock<()> = OnceLock::new();
    BUILT.get_or_init(|| {
        // A gate shard runs archived binaries with no Cargo build state; the
        // archive carries gents-fs-runner beside the test binaries.
        if std::env::var_os("GENTS_TEST_BINARIES_PREBUILT").is_some() {
            assert!(
                native_fs_runner_binary_for_current_test().is_some(),
                "GENTS_TEST_BINARIES_PREBUILT is set but no gents-fs-runner is adjacent to the test binary"
            );
            return;
        }
        let repo_root = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("runtime CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .expect("gents manifest should be under workspace crates/")
            .to_path_buf();
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
        let executable = std::env::current_exe().expect("current native test executable");
        let profile_dir = native_runner::cargo_profile_dir(&executable)
            .or_else(|| executable.parent().and_then(Path::parent))
            .expect("native test executable is under a Cargo profile directory");
        let profile = profile_dir
            .file_name()
            .and_then(|name| name.to_str())
            .expect("Cargo profile directory has a name");
        let profile = if profile == "debug" { "dev" } else { profile };
        let status = std::process::Command::new(cargo)
            .args(["build", "-p", "gents-fs-runner", "--features", "test-fixtures"])
            .args(["--profile", profile])
            .arg("--target-dir")
            .arg(profile_dir.parent().expect("Cargo target directory"))
            .current_dir(repo_root)
            .status()
            .expect("building gents-fs-runner test binary");
        assert!(
            status.success(),
            "gents-fs-runner test binary must build before native filesystem tool tests"
        );
        assert!(
            native_fs_runner_binary_for_current_test().is_some(),
            "gents-fs-runner test binary must be adjacent to test binary after build"
        );
    });
}

fn native_fs_runner_binary_for_current_test() -> Option<PathBuf> {
    native_runner::adjacent_runner_binary()
}

#[test]
fn cargo_profile_dir_handles_legacy_deps_and_cargo_1_100_build_dir() {
    assert_eq!(
        native_runner::cargo_profile_dir(Path::new("/tmp/target/ci-native/deps/gents_tools-abc")),
        Some(Path::new("/tmp/target/ci-native"))
    );
    assert_eq!(
        native_runner::cargo_profile_dir(Path::new(
            "/tmp/target/ci-native/build/gents-tools/5133b505daa46f29/out/gents_tools-abc"
        )),
        Some(Path::new("/tmp/target/ci-native"))
    );
}

fn compact_meta(output: &str) -> serde_json::Value {
    let first_line = output.lines().next().expect("metadata line");
    let raw = first_line
        .strip_prefix("gents_fs: ")
        .unwrap_or_else(|| panic!("missing gents_fs metadata line in output:\n{output}"));
    serde_json::from_str(raw).expect("metadata json")
}

fn compact_exec_meta(output: &str) -> serde_json::Value {
    let first_line = output.lines().next().expect("metadata line");
    let raw = first_line
        .strip_prefix("gents_exec: ")
        .unwrap_or_else(|| panic!("missing gents_exec metadata line in output:\n{output}"));
    serde_json::from_str(raw).expect("metadata json")
}

/// Failure bound only; no assertion passes because it elapsed.
const NATIVE_BLOCKER_HANG_BOUND: Duration = Duration::from_secs(120);

fn blocker_entered_at_nanos(marker: &std::path::Path) -> Option<i64> {
    let raw = match std::fs::read_to_string(marker) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => panic!("reading blocker entry marker {marker:?}: {error}"),
    };
    Some(
        raw.trim()
            .parse::<i64>()
            .unwrap_or_else(|error| panic!("blocker entry marker {raw:?}: {error}")),
    )
}

async fn await_native_blocker_path(path: &std::path::Path) {
    crate::test_support::wait_for_path(
        path,
        NATIVE_BLOCKER_HANG_BOUND,
        "native blocker never produced expected path",
    )
    .await;
}

fn tool_outcome_state(outcome: &gents_loop::tool_call_lifecycle::ToolOutcome) -> &'static str {
    match outcome {
        gents_loop::tool_call_lifecycle::ToolOutcome::Completed(_) => "completed",
        gents_loop::tool_call_lifecycle::ToolOutcome::Failed { .. } => "failed",
        gents_loop::tool_call_lifecycle::ToolOutcome::TimedOut { .. } => "timedOut",
        gents_loop::tool_call_lifecycle::ToolOutcome::Cancelled => "cancelled",
    }
}

#[nuclei::test]
async fn native_filesystem_deadline_preempts_single_poll_blocker_and_advances_queue() {
    ensure_native_fs_runner_for_test();
    let _env = FS_RUNNER_BLOCKERS.lock().await;
    for case in gents_lean_vocab::families::contracts_native_filesystem_boundary::cases() {
        let root = temp_root(&format!("gents-native-boundary-{}", case.input.tool_name));
        std::fs::write(root.join("first.txt"), "first request\n").unwrap();
        std::fs::write(root.join("second.txt"), "second request\n").unwrap();
        let context = ToolContext::new(root.clone(), false).unwrap();

        let blocking_tool = |entered: &Path,
                             gate: &Path,
                             released: &Path|
         -> (Box<dyn gents_loop::tool::ToolDyn>, &'static str) {
            let context = context
                .clone()
                .with_runner_blocker(gents_fs_runner::TraversalBlocker {
                    dir: context.root(),
                    entered: Some(entered.to_path_buf()),
                    gate: Some(gate.to_path_buf()),
                    pause: Duration::ZERO,
                    released: Some(released.to_path_buf()),
                });
            match case.input.tool_name.as_str() {
                "list_files" => (
                    Box::new(ListFilesTool::new(
                        context.clone(),
                        DEFAULT_MAX_LIST_ENTRIES,
                    )),
                    r#"{"recursive":true}"#,
                ),
                "glob" => (
                    Box::new(GlobTool::new(context.clone(), DEFAULT_MAX_MATCHES)),
                    r#"{"pattern":"*.txt"}"#,
                ),
                "grep" => (
                    Box::new(GrepTool::new(context.clone(), DEFAULT_MAX_MATCHES)),
                    r#"{"pattern":"request"}"#,
                ),
                other => panic!("no native filesystem tool named {other}"),
            }
        };
        let second_tool: Box<dyn gents_loop::tool::ToolDyn> =
            Box::new(ReadFileTool::new(context.clone(), DEFAULT_MAX_FILE_CHARS));

        let control_entered = root.join("control-entered");
        let control_gate = root.join("control-gate");
        let control_released = root.join("control-released");
        let control_outcome = {
            let (control_tool, blocking_args) =
                blocking_tool(&control_entered, &control_gate, &control_released);
            let envelope = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
                None,
                nuclei::sync::CancellationToken::new(),
            )
            .call();
            let call = crate::runtime_context::call_tool_managed(
                control_tool.as_ref(),
                blocking_args.to_string(),
                &envelope,
            );
            let open_gate = async {
                await_native_blocker_path(&control_entered).await;
                assert!(
                    !control_released.exists(),
                    "control blocker released before its gate opened"
                );
                std::fs::write(&control_gate, b"open").expect("opening control gate");
            };
            let (outcome, ()) = nuclei::time::timeout(NATIVE_BLOCKER_HANG_BOUND, async {
                nuclei::join!(call, open_gate)
            })
            .await
            .expect("control blocker should return once its gate opens");
            outcome
        };
        match &control_outcome {
            gents_loop::tool_call_lifecycle::ToolOutcome::Completed(text) => {
                assert!(text.contains("first.txt"), "control output: {text}");
            }
            other => panic!("control blocker should complete, got {other:?}"),
        }
        assert_eq!(
            std::fs::read(&control_released).expect("control release marker"),
            b"released",
            "an unpreempted blocker must write its release marker"
        );

        let gate = root.join("preempt-gate");
        let mut deadline_ms = i64::try_from(case.input.request_deadline_ms).unwrap();
        let mut attempt = 0;
        let (released, terminal) = loop {
            let entered = root.join(format!("preempt-entered-{attempt}"));
            let released = root.join(format!("preempt-released-{attempt}"));
            let (attempt_tool, blocking_args) = blocking_tool(&entered, &gate, &released);
            let deadline = chrono::Utc::now() + chrono::Duration::milliseconds(deadline_ms);
            let scope_call = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
                Some(deadline),
                nuclei::sync::CancellationToken::new(),
            )
            .call();
            let outcome = nuclei::time::timeout(
                NATIVE_BLOCKER_HANG_BOUND,
                crate::runtime_context::call_tool_managed(
                    attempt_tool.as_ref(),
                    blocking_args.to_string(),
                    &scope_call,
                ),
            )
            .await
            .expect("blocking native tool must terminalize at the request deadline");
            let deadline_nanos = deadline.timestamp_nanos_opt().expect("deadline in range");
            if blocker_entered_at_nanos(&entered).is_some_and(|at| at < deadline_nanos) {
                break (released, tool_outcome_state(&outcome));
            }
            attempt += 1;
            assert!(
                attempt < 12,
                "no attempt entered the blocker before its deadline; last deadline {deadline_ms}ms"
            );
            deadline_ms *= 2;
        };

        let second_deadline = chrono::Utc::now() + chrono::Duration::seconds(30);
        let scope_call = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
            Some(second_deadline),
            nuclei::sync::CancellationToken::new(),
        )
        .call();
        let second_outcome = crate::runtime_context::call_tool_managed(
            second_tool.as_ref(),
            r#"{"path":"second.txt"}"#.to_string(),
            &scope_call,
        )
        .await;
        let released_before_queue_advanced = released.exists();
        let gate_closed_while_queue_advanced = !gate.exists();
        let _ = std::fs::remove_dir_all(&root);

        match &second_outcome {
            gents_loop::tool_call_lifecycle::ToolOutcome::Completed(text) => {
                assert!(text.contains("second request"));
            }
            other => panic!("second read should complete, got {other:?}"),
        }
        case.check(
            gents_lean_vocab::families::contracts_native_filesystem_boundary::NativeFilesystemBoundaryOutput {
                terminal: terminal.to_owned(),
                queue_advances_before_blocker_returns: !released_before_queue_advanced
                    && gate_closed_while_queue_advanced,
            },
        );
    }
}

#[nuclei::test]
async fn read_file_uses_the_session_root_instead_of_a_nested_configured_base() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    let home = root.join("home");
    std::fs::create_dir(&home).unwrap();
    std::fs::write(home.join("notes.txt"), "wrong directory").unwrap();
    std::fs::write(root.join("notes.txt"), "session workspace").unwrap();
    let context = ToolContext::new_with_base(root.clone(), Some(home), false).unwrap();
    let call = crate::runtime_context::entered_with_workspace_overlay(
        &gents_loop::tool::ToolCallEnvelope::default(),
        crate::runtime_context::ToolWorkspaceScope {
            workspace_root: Some(root.clone()),
            workspace_authority: Some(WorkspaceAuthority::ReadWrite),
            ..Default::default()
        },
        gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
            None,
            nuclei::sync::CancellationToken::new(),
        ),
    );
    let tool = ReadFileTool::new(context, DEFAULT_MAX_FILE_CHARS);
    let definition = gents_loop::tool::Tool::definition_for(&tool, String::new(), &call).await;
    assert!(definition.description.contains(root.to_str().unwrap()));
    let args = |name: &str| serde_json::from_value(serde_json::json!({"path": name})).unwrap();
    let output = gents_loop::tool::Tool::call(&tool, args("notes.txt"), &call)
        .await
        .unwrap();
    assert!(output.contains("session workspace"), "{output}");
    let error = gents_loop::tool::Tool::call(&tool, args("missing.txt"), &call)
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains(root.to_str().unwrap()),
        "{error}"
    );
}

#[nuclei::test]
async fn read_file_returns_compact_numbered_contents() {
    let root = temp_root("gents-read-file");
    let file = root.join("notes.txt");
    std::fs::write(&file, "alpha\nbeta\ngamma\n").unwrap();
    let tool = ReadFileTool::new(
        ToolContext::new(root, false).unwrap(),
        DEFAULT_MAX_FILE_CHARS,
    );

    let output = gents_loop::tool::Tool::call(
        &tool,
        ReadFileArgs {
            path: "notes.txt".to_string(),
            start_line: Some(2),
            end_line: Some(3),
            max_chars: Some(DEFAULT_MAX_FILE_CHARS),
            raw_json: false,
        },
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();

    let meta = compact_meta(&output);
    assert_eq!(meta["ok"], true);
    assert_eq!(meta["status"], "success");
    assert_eq!(meta["tool"], "read");
    assert_eq!(meta["path"], "notes.txt");
    assert_eq!(meta["start_line"], 2);
    assert_eq!(meta["end_line"], 3);
    assert_eq!(meta["returned_count"], 2);
    assert_eq!(meta["total_count"], 3);
    assert!(output.contains("content:\nL2: beta\nL3: gamma"), "{output}");
}

#[nuclei::test]
async fn read_file_reports_truncation_in_compact_metadata() {
    let root = temp_root("gents-read-file-truncate");
    std::fs::write(root.join("notes.txt"), "alpha\nbeta\ngamma\n").unwrap();
    let tool = ReadFileTool::new(ToolContext::new(root, false).unwrap(), 12);

    let output = gents_loop::tool::Tool::call(
        &tool,
        ReadFileArgs {
            path: "notes.txt".to_string(),
            start_line: None,
            end_line: None,
            max_chars: Some(12),
            raw_json: false,
        },
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();

    let meta = compact_meta(&output);
    assert_eq!(meta["truncated"], true);
    assert_eq!(meta["returned_count"], 1);
    assert_eq!(meta["start_line"], 1);
    assert_eq!(meta["end_line"], 1);
    assert_eq!(meta["total_count"], 3);
    assert!(
        output.contains("[Showing lines 1-1 of 3 (28 bytes total)]"),
        "{output}"
    );
}

#[nuclei::test]
async fn read_file_rejects_binary_flags_lossy_utf8_and_reports_empty_truncated_range() {
    let root = temp_root("gents-read-file-binary");
    std::fs::write(
        root.join("image.png"),
        b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR",
    )
    .unwrap();
    std::fs::write(root.join("latin1.txt"), b"caf\xe9\n").unwrap();
    std::fs::write(root.join("multibyte.txt"), "界\nnext\n").unwrap();
    let tool = ReadFileTool::new(
        ToolContext::new(root, false).unwrap(),
        DEFAULT_MAX_FILE_CHARS,
    );

    let binary_err = gents_loop::tool::Tool::call(
        &tool,
        ReadFileArgs {
            path: "image.png".to_string(),
            start_line: None,
            end_line: None,
            max_chars: None,
            raw_json: false,
        },
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .expect_err("binary file with NUL bytes should be rejected");
    let binary_msg = binary_err.to_string();
    assert!(binary_msg.contains("binary file"), "{binary_msg}");
    assert!(binary_msg.contains("content_hash="), "{binary_msg}");

    let latin1_out = gents_loop::tool::Tool::call(
        &tool,
        ReadFileArgs {
            path: "latin1.txt".to_string(),
            start_line: None,
            end_line: None,
            max_chars: None,
            raw_json: false,
        },
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .expect("non-NUL Latin-1 text should remain readable with lossy flag");
    let latin1_meta = compact_meta(&latin1_out);
    assert_eq!(latin1_meta["lossy_utf8"], true, "{latin1_out}");

    let tiny_out = gents_loop::tool::Tool::call(
        &tool,
        ReadFileArgs {
            path: "multibyte.txt".to_string(),
            start_line: None,
            end_line: None,
            max_chars: Some(1),
            raw_json: true,
        },
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .expect("1-byte cap on multibyte char succeeds with empty range");
    let tiny_meta: serde_json::Value = serde_json::from_str(&tiny_out).unwrap();
    assert_eq!(tiny_meta["truncated"], true, "{tiny_out}");
    assert_eq!(tiny_meta["returned_count"], 0, "{tiny_out}");
    assert_eq!(tiny_meta["end_line"], 0, "{tiny_out}");
}

#[nuclei::test]
async fn read_file_rejects_paths_outside_root() {
    let root = temp_root("gents-read-file-rooted");
    std::fs::create_dir_all(root.join("workspace")).unwrap();
    std::fs::write(root.join("outside.txt"), "nope").unwrap();
    std::fs::write(root.join("workspace").join("notes.txt"), "alpha\n").unwrap();
    let tool = ReadFileTool::new(
        ToolContext::new(root.join("workspace"), false).unwrap(),
        DEFAULT_MAX_FILE_CHARS,
    );

    let error = gents_loop::tool::Tool::call(
        &tool,
        ReadFileArgs {
            path: "../outside.txt".to_string(),
            start_line: None,
            end_line: None,
            max_chars: Some(DEFAULT_MAX_FILE_CHARS),
            raw_json: false,
        },
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .expect_err("path escape should be rejected");

    assert!(
        error.to_string().contains("outside the allowed tool root"),
        "{error}"
    );
}

#[nuclei::test]
async fn write_and_edit_file_work_under_base_within_root() {
    let root = temp_root("gents-write-edit");
    let base = root.join("workspace");
    std::fs::create_dir_all(&base).unwrap();
    let context = ToolContext::new_with_base(root.clone(), Some(base.clone()), true).unwrap();
    let writer = WriteFileTool::new(context.clone());
    let editor = EditFileTool::new(context);

    let write_output = gents_loop::tool::Tool::call(
        &writer,
        WriteFileArgs {
            path: "nested/file.txt".to_string(),
            content: "hello world".to_string(),
            raw_json: false,
            expected_content_hash: None,
            overwrite: false,
        },
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();
    let write_meta = compact_meta(&write_output);
    assert_eq!(write_meta["tool"], "write");
    assert_eq!(write_meta["path"], "nested/file.txt");
    let resolved = base.join("nested/file.txt").canonicalize().unwrap();
    assert_eq!(
        write_meta["resolved_path"],
        resolved.to_string_lossy().as_ref()
    );
    assert_eq!(write_meta["bytes_written"], 11);
    assert_eq!(write_meta["created"], true);
    assert!(write_output.contains("write: wrote 11 bytes"));

    let edit_output = gents_loop::tool::Tool::call(
        &editor,
        EditFileArgs {
            path: "nested/file.txt".to_string(),
            edits: vec![EditArgs {
                old_text: "world".to_string(),
                new_text: "amy".to_string(),
                replace_all: false,
            }],
            raw_json: false,
            dry_run: false,
            match_mode: None,
            expected_content_hash: None,
        },
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();
    let edit_meta = compact_meta(&edit_output);
    assert_eq!(edit_meta["tool"], "edit");
    assert_eq!(edit_meta["path"], "nested/file.txt");
    assert_eq!(
        edit_meta["resolved_path"],
        resolved.to_string_lossy().as_ref()
    );
    assert_eq!(edit_meta["replacements_applied"], 1);
    assert_eq!(edit_meta["total_count"], 1);
    assert!(edit_output.contains("edit: edited nested/file.txt"));

    let content = std::fs::read_to_string(base.join("nested/file.txt")).unwrap();
    assert_eq!(content, "hello amy");
}

#[nuclei::test]
async fn read_only_workspace_authority_denies_file_writes() {
    let root = temp_root("gents-workspace-ro-write");
    std::fs::write(root.join("file.txt"), "hello").unwrap();
    let writer = WriteFileTool::new(ToolContext::new(root.clone(), true).unwrap());
    let scope_call = crate::runtime_context::entered_with_workspace_overlay(
        &gents_loop::tool::ToolCallEnvelope::default(),
        crate::runtime_context::ToolWorkspaceScope {
            runtime_home: None,
            workspace_cwd: Some(root.clone()),
            workspace_root: Some(std::fs::canonicalize(&root).unwrap()),
            workspace_authority: Some(WorkspaceAuthority::ReadOnly),
            workspace_artifact: None,
        },
        gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
            None,
            nuclei::sync::CancellationToken::new(),
        ),
    );
    let error = async {
        gents_loop::tool::Tool::call(
            &writer,
            WriteFileArgs {
                path: "file.txt".to_string(),
                content: "nope".to_string(),
                raw_json: false,
                expected_content_hash: None,
                overwrite: true,
            },
            &scope_call,
        )
        .await
    }
    .await
    .expect_err("ReadOnly workspace authority must deny write");
    assert!(
        error.to_string().contains("does not allow file writes"),
        "{error}"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("file.txt")).unwrap(),
        "hello"
    );
}

#[nuclei::test]
async fn command_definition_uses_the_current_workspace_policy() {
    let root = temp_root("gents-workspace-definition");
    let tool = UnrestrictedBashTool::with_policy(
        ToolContext::new(root.clone(), true).unwrap(),
        Duration::from_secs(5),
        Duration::from_secs(5),
        DEFAULT_MAX_COMMAND_CHARS,
        CommandExecutionPolicy::write_capable().with_mode(CommandExecutionMode::Unrestricted),
    );
    let outside = gents_loop::tool::ToolCallEnvelope::default();
    assert!(
        gents_loop::tool::Tool::definition_for(&tool, String::new(), &outside)
            .await
            .description
            .contains("unrestricted policy")
    );
    let scope_call = crate::runtime_context::entered_with_workspace_overlay(
        &gents_loop::tool::ToolCallEnvelope::default(),
        crate::runtime_context::ToolWorkspaceScope {
            runtime_home: None,
            workspace_cwd: Some(root.clone()),
            workspace_root: Some(std::fs::canonicalize(&root).unwrap()),
            workspace_authority: Some(WorkspaceAuthority::ReadWrite),
            workspace_artifact: None,
        },
        gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
            None,
            nuclei::sync::CancellationToken::new(),
        ),
    );
    let description = gents_loop::tool::Tool::definition_for(&tool, String::new(), &scope_call)
        .await
        .description;
    assert!(
        description.contains("workspace_write policy"),
        "{description}"
    );
    assert!(
        description.contains("network access is disabled"),
        "{description}"
    );
    assert!(
        description.contains("saved credentials are protected"),
        "{description}"
    );
    assert!(
        gents_loop::tool::Tool::definition_for(&tool, String::new(), &outside)
            .await
            .description
            .contains("unrestricted policy")
    );
}

#[nuclei::test]
async fn read_write_overlay_meets_unrestricted_bash_to_workspace_write() {
    let root = temp_root("gents-workspace-rw-bash");
    let policy =
        CommandExecutionPolicy::write_capable().with_mode(CommandExecutionMode::Unrestricted);
    let tool = UnrestrictedBashTool::with_policy(
        ToolContext::new(root.clone(), true).unwrap(),
        Duration::from_secs(5),
        Duration::from_secs(5),
        DEFAULT_MAX_COMMAND_CHARS,
        policy.clone(),
    );
    let scope_call = crate::runtime_context::entered_with_workspace_overlay(
        &gents_loop::tool::ToolCallEnvelope::default(),
        crate::runtime_context::ToolWorkspaceScope {
            runtime_home: None,
            workspace_cwd: Some(root.clone()),
            workspace_root: Some(std::fs::canonicalize(&root).unwrap()),
            workspace_authority: Some(WorkspaceAuthority::ReadWrite),
            workspace_artifact: None,
        },
        gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
            None,
            nuclei::sync::CancellationToken::new(),
        ),
    );
    let result = async {
        let met = crate::native::effective_command_policy(&scope_call, &policy);
        assert_eq!(met.mode, CommandExecutionMode::WorkspaceWrite);
        gents_loop::tool::Tool::call(
            &tool,
            BashArgs {
                command: "true".to_string(),
                args: Vec::new(),
                cwd: None,
                timeout_secs: None,
                raw_json: true,
            },
            &scope_call,
        )
        .await
    }
    .await;
    if gents_session::workspace::sandbox::workspace_write_sandbox_enforced() {
        let output = result.expect("WorkspaceWrite bash should run when Seatbelt is available");
        let value: serde_json::Value = serde_json::from_str(&output).unwrap_or_else(|_| {
            serde_json::from_str(output.lines().next().unwrap_or(&output))
                .unwrap_or(serde_json::json!({}))
        });
        let mode = value
            .pointer("/execution_mode")
            .or_else(|| value.get("execution_mode"))
            .and_then(|mode| mode.as_str())
            .unwrap_or_default();
        assert!(
            mode.contains("workspace_write") || output.contains("workspace_write"),
            "expected workspace_write metadata, got {output}"
        );
    } else {
        let error = result.expect_err(
            "ReadWrite overlay must refuse Unrestricted bash without WorkspaceWrite sandbox",
        );
        assert!(
            error
                .to_string()
                .contains("workspaceWriteSandboxUnavailable")
                || error.to_string().contains("workspace_write")
                || error.to_string().contains("seatbelt")
                || error.to_string().contains("sandbox"),
            "{error}"
        );
    }
}

#[nuclei::test]
async fn raw_json_escape_hatch_returns_structured_output() {
    ensure_native_fs_runner_for_test();
    let root = temp_root("gents-raw-json");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/lib.rs"), "pub fn hi() {}\n").unwrap();
    let tool = ListFilesTool::new(ToolContext::new(root.clone(), false).unwrap(), 100);

    let output = gents_loop::tool::Tool::call(
        &tool,
        ListFilesArgs {
            path: Some(".".to_string()),
            recursive: true,
            max_entries: Some(100),
            raw_json: true,
        },
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();

    assert!(output.starts_with("{\n  \"entries\":"));
    let value: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(value["ok"], true);
    assert_eq!(value["tool"], "list_files");
    assert_eq!(value["returned_count"], 2);
    assert_eq!(value["total_count"], 2);
    let entries = value["entries"].as_array().unwrap();
    assert!(
        entries.iter().any(|entry| entry["path"] == "src/lib.rs"),
        "{output}"
    );
}

#[cfg(unix)]
#[nuclei::test]
async fn list_files_skips_permission_denied_subtrees() {
    use std::os::unix::fs::PermissionsExt;

    ensure_native_fs_runner_for_test();
    let root = temp_root("gents-list-files-perms");
    std::fs::write(root.join("visible.txt"), "ok").unwrap();
    let restricted = root.join("restricted");
    std::fs::create_dir_all(restricted.join("nested")).unwrap();
    std::fs::write(restricted.join("nested/secret.txt"), "hidden").unwrap();
    std::fs::set_permissions(&restricted, std::fs::Permissions::from_mode(0o000)).unwrap();

    let tool = ListFilesTool::new(ToolContext::new(root.clone(), false).unwrap(), 100);
    let output = gents_loop::tool::Tool::call(
        &tool,
        ListFilesArgs {
            path: Some(".".to_string()),
            recursive: true,
            max_entries: Some(100),
            raw_json: true,
        },
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();

    let value: serde_json::Value = serde_json::from_str(&output).unwrap();
    let entries = value["entries"].as_array().unwrap();
    assert!(
        entries.iter().any(|entry| entry["path"] == "visible.txt"),
        "{output}"
    );

    std::fs::set_permissions(&restricted, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[nuclei::test]
async fn list_files_ignores_common_generated_directories_by_default() {
    ensure_native_fs_runner_for_test();
    let root = temp_root("gents-list-files-ignored");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("target/debug")).unwrap();
    std::fs::write(root.join("src/lib.rs"), "pub fn hi() {}\n").unwrap();
    std::fs::write(root.join("target/debug/app"), "compiled").unwrap();
    let tool = ListFilesTool::new(ToolContext::new(root.clone(), false).unwrap(), 100);

    let output = gents_loop::tool::Tool::call(
        &tool,
        ListFilesArgs {
            path: Some(".".to_string()),
            recursive: true,
            max_entries: Some(100),
            raw_json: false,
        },
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();

    let meta = compact_meta(&output);
    assert_eq!(meta["tool"], "list_files");
    assert_eq!(meta["returned_count"], 2);
    assert_eq!(meta["truncated"], false);
    assert!(output.contains("\ndirectory src"), "{output}");
    assert!(output.contains("\nfile src/lib.rs"), "{output}");
    assert!(!output.contains("\ndirectory target"), "{output}");
    assert!(!output.contains("target/debug/app"), "{output}");
}

#[nuclei::test]
async fn glob_returns_compact_matches() {
    ensure_native_fs_runner_for_test();
    let root = temp_root("gents-glob");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("target/debug")).unwrap();
    std::fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(root.join("target/debug/main.rs"), "generated\n").unwrap();
    let tool = GlobTool::new(ToolContext::new(root.clone(), false).unwrap(), 100);

    let output = gents_loop::tool::Tool::call(
        &tool,
        GlobArgs {
            pattern: "**/*.rs".to_string(),
            path: Some(".".to_string()),
            max_matches: Some(100),
            raw_json: false,
        },
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();

    let meta = compact_meta(&output);
    assert_eq!(meta["tool"], "glob");
    assert_eq!(meta["pattern"], "**/*.rs");
    assert_eq!(meta["returned_count"], 1);
    assert_eq!(meta["total_count"], 1);
    assert!(output.contains("\nfile src/main.rs"), "{output}");
    assert!(!output.contains("target/debug/main.rs"), "{output}");
}

#[nuclei::test]
async fn grep_returns_compact_line_numbered_matches() {
    ensure_native_fs_runner_for_test();
    let root = temp_root("gents-grep");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("src/main.rs"),
        "fn main() {\n    println!(\"hello\");\n}\n",
    )
    .unwrap();
    let tool = GrepTool::new(ToolContext::new(root.clone(), false).unwrap(), 100);

    let output = gents_loop::tool::Tool::call(
        &tool,
        GrepArgs {
            pattern: "println".to_string(),
            path: Some(".".to_string()),
            case_sensitive: true,
            max_matches: Some(100),
            raw_json: false,
        },
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();

    let meta = compact_meta(&output);
    assert_eq!(meta["tool"], "grep");
    assert_eq!(meta["files_with_matches"], 1);
    assert_eq!(meta["returned_count"], 1);
    assert!(
        output.contains("src/main.rs:L2:     println!(\"hello\");"),
        "{output}"
    );
}

#[test]
fn deny_all_argv_policy_rejects_every_command() {
    let policy = CommandExecutionPolicy::write_capable().with_deny_all_argv(true);
    assert!(policy.allowed_argv_prefixes.is_empty());
    assert!(validate_command_policy("ls", &[], &policy).is_err());
    assert!(validate_command_policy("git", &[String::from("status")], &policy).is_err());
    assert!(validate_command_policy("echo", &[String::from("hi")], &policy).is_err());
}

#[test]
fn generated_command_policy_cases_match_rust_validation() {
    gents_lean_vocab::families::contracts_command_policy_validation::replay::<
        CommandExecutionMode,
        CommandNetworkMode,
    >(|i| {
        if i.category == "read_only_argv_safety" {
            assert_eq!(
                i.read_only_allowlist,
                default_read_only_commands(),
                "Lean and runtime read-only defaults must agree"
            );
        }
        let lookup_command = Path::new(&i.command)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(&i.command);
        assert_eq!(
            lookup_command, i.lookup_command,
            "Lean command policy case {} must use Rust basename lookup",
            i.name
        );
        let policy = CommandExecutionPolicy::read_only(i.read_only_allowlist.clone())
            .with_mode(i.mode)
            .with_allowed_argv_prefixes(i.allowed_argv_prefixes.clone())
            .with_forbidden_argv_prefixes(i.forbidden_argv_prefixes.clone())
            .with_network_mode(i.network_mode);
        let denial = validate_command_policy(&i.command, &i.args, &policy)
            .err()
            .map(|error| {
                error.command_policy_denial().cloned().unwrap_or_else(|| {
                    panic!(
                        "Lean CommandPolicy case {} denied with unstructured Rust error: {error}",
                        i.name
                    )
                })
            });
        if let Some(denial) = &denial {
            assert_eq!(denial.policy_mode, i.mode.as_str());
            assert_eq!(denial.policy_network, i.network_mode.as_str());
        }
        let reason = denial.as_ref().map(|denial| &denial.reason);
        gents_lean_vocab::families::contracts_command_policy_validation::PolicyOutput {
            decision: if denial.is_some() { "deny" } else { "allow" }.into(),
            denial_reason: reason.map(|reason| reason.to_contract().to_owned()),
            matched_prefix: reason
                .and_then(|reason| reason.matched_prefix())
                .map(<[String]>::to_vec),
            denied_argv: reason
                .and_then(|reason| reason.denied_argv())
                .map(<[String]>::to_vec),
            denied_command: reason
                .and_then(|reason| reason.denied_command())
                .map(str::to_owned),
            denied_argument: reason
                .and_then(|reason| reason.denied_argument())
                .map(str::to_owned),
            denied_subcommand: reason
                .and_then(|reason| reason.denied_subcommand())
                .map(str::to_owned),
        }
    });
}

#[test]
fn generated_command_env_cases_match_rust_filtering() {
    gents_lean_vocab::families::contracts_command_env_filtering::replay::<String, String>(|i| {
        let vars = if i.input_present {
            vec![(i.input_name.clone(), i.input_value.clone())]
        } else {
            Vec::new()
        };
        let output_value = build_shell_env_from_vars(vars).remove(&i.output_name);
        let value_kind = output_value.as_deref().map(|value| {
            match value {
                value if i.input_present && value == i.input_value => "inherited",
                FALLBACK_PATH => "fallback_path",
                "cat" => "forced_cat",
                "1" => "forced_no_color",
                "0" => "forced_cli_color_off",
                "dumb" => "forced_dumb",
                other => panic!("{} produced an unclassified value {other:?}", i.name),
            }
            .to_owned()
        });
        gents_lean_vocab::families::contracts_command_env_filtering::EnvOutput {
            value_kind,
            output_value,
        }
    });
}

#[test]
fn managed_write_policy_spelling_is_workspace_write_alias() {
    assert_eq!(
        CommandExecutionMode::parse("managed_write").unwrap(),
        CommandExecutionMode::WorkspaceWrite
    );
}

#[cfg(unix)]
#[nuclei::test]
async fn unrestricted_bash_runs_shell_command_strings() {
    let root = temp_root("gents-unrestricted-shell");
    let tool = UnrestrictedBashTool::new(
        ToolContext::new(root, false).unwrap(),
        Duration::from_secs(DEFAULT_COMMAND_TIMEOUT_SECS),
    );

    let output = gents_loop::tool::Tool::call(
        &tool,
        BashArgs {
            command: "printf OK && printf ERR >&2".to_string(),
            args: Vec::new(),
            cwd: None,
            timeout_secs: Some(DEFAULT_COMMAND_TIMEOUT_SECS),
            raw_json: false,
        },
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();

    let meta = compact_exec_meta(&output);
    assert_eq!(meta["ok"], true);
    assert_eq!(meta["exit_code"], 0);
    assert!(meta.get("command").is_none(), "{output}");
    assert!(meta.get("argv").is_none(), "{output}");
    assert!(meta.get("timed_out").is_none(), "{output}");
    assert!(meta.get("duration_ms").is_none(), "{output}");
    assert!(meta.get("timeout_ms").is_none(), "{output}");
    assert!(meta.get("sandbox").is_none(), "{output}");
    assert!(meta.get("stdout_capture_incomplete").is_none(), "{output}");
    assert!(meta.get("stderr_capture_incomplete").is_none(), "{output}");
    assert!(meta.get("stdout_truncation").is_none(), "{output}");
    assert!(meta.get("stderr_truncation").is_none(), "{output}");
    assert!(output.contains("stdout:\nOK"));
    assert!(output.contains("stderr:\nERR"));

    let raw_output = gents_loop::tool::Tool::call(
        &tool,
        BashArgs {
            command: "printf OK && printf ERR >&2".to_string(),
            args: Vec::new(),
            cwd: None,
            timeout_secs: Some(DEFAULT_COMMAND_TIMEOUT_SECS),
            raw_json: true,
        },
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();
    let raw_meta: serde_json::Value = serde_json::from_str(&raw_output).unwrap();
    assert_eq!(raw_meta["ok"], true);
    assert_eq!(raw_meta["exit_code"], 0);
    assert_eq!(raw_meta["timed_out"], false);
    assert_eq!(raw_meta["stdout_capture_incomplete"], false);
    assert_eq!(raw_meta["stderr_capture_incomplete"], false);
    assert_eq!(
        raw_meta["argv"][0],
        super::bash_tools::resolve_default_unrestricted_shell()
    );
    assert_eq!(raw_meta["stdout_truncation"]["total_bytes"], 2);
    assert_eq!(raw_meta["stderr_truncation"]["total_bytes"], 3);
}

#[cfg(unix)]
#[nuclei::test]
async fn unrestricted_bash_supports_bash_syntax_when_bash_is_present() {
    if super::bash_tools::resolve_default_unrestricted_shell() != "/bin/bash" {
        return;
    }
    let root = temp_root("gents-unrestricted-bashism");
    let tool = UnrestrictedBashTool::new(
        ToolContext::new(root, false).unwrap(),
        Duration::from_secs(DEFAULT_COMMAND_TIMEOUT_SECS),
    );
    let output = gents_loop::tool::Tool::call(
        &tool,
        BashArgs {
            command: r#"[[ "hello" == h* ]] && cat <(printf bash-ok)"#.to_string(),
            args: Vec::new(),
            cwd: None,
            timeout_secs: Some(DEFAULT_COMMAND_TIMEOUT_SECS),
            raw_json: false,
        },
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();
    let meta = compact_exec_meta(&output);
    assert_eq!(meta["ok"], true, "{output}");
    assert!(output.contains("stdout:\nbash-ok"), "{output}");
}

#[nuclei::test]
async fn compact_exec_envelope_omits_command_echo_and_preserves_stream_split_safety() {
    let root = temp_root("gents-compact-exec-envelope");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    let tool = UnrestrictedBashTool::new(
        ToolContext::new(root, false).unwrap(),
        Duration::from_secs(DEFAULT_COMMAND_TIMEOUT_SECS),
    );

    let long_comment = "# ".to_string() + &"x".repeat(1200);
    let output = gents_loop::tool::Tool::call(
        &tool,
        BashArgs {
            command: format!("{long_comment}\nprintf done"),
            args: Vec::new(),
            cwd: None,
            timeout_secs: Some(DEFAULT_COMMAND_TIMEOUT_SECS),
            raw_json: false,
        },
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();
    let first_line = output.lines().next().unwrap();
    assert_eq!(first_line, r#"gents_exec: {"ok":true,"exit_code":0}"#);
    assert!(!output.contains("xxxxxxxx"), "{output}");

    let sub_output = gents_loop::tool::Tool::call(
        &tool,
        BashArgs {
            command: r#"printf 'line1\nstderr:\nfake' && printf real_err >&2"#.to_string(),
            args: Vec::new(),
            cwd: Some("sub".to_string()),
            timeout_secs: Some(DEFAULT_COMMAND_TIMEOUT_SECS),
            raw_json: false,
        },
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();
    let meta = compact_exec_meta(&sub_output);
    assert_eq!(meta["cwd"], "sub");
    assert_eq!(meta["stdout_truncation"]["returned_bytes"], 18);
    let body = sub_output
        .split_once('\n')
        .map(|(_, rest)| rest)
        .unwrap_or("");
    let streams = gents_protocol::rendering::command_streams(body, meta.as_object());
    assert_eq!(streams.stdout, "line1\nstderr:\nfake");
    assert_eq!(streams.stderr, "real_err");

    // Trailing `\nstderr:` (without trailing newline) also requires stream
    // lengths so the separator newline does not create a false boundary.
    let trailing_output = gents_loop::tool::Tool::call(
        &tool,
        BashArgs {
            command: r#"printf 'head\nstderr:' && printf tail_err >&2"#.to_string(),
            args: Vec::new(),
            cwd: None,
            timeout_secs: Some(DEFAULT_COMMAND_TIMEOUT_SECS),
            raw_json: false,
        },
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();
    let trailing_meta = compact_exec_meta(&trailing_output);
    let trailing_body = trailing_output
        .split_once('\n')
        .map(|(_, rest)| rest)
        .unwrap_or("");
    let trailing_streams =
        gents_protocol::rendering::command_streams(trailing_body, trailing_meta.as_object());
    assert_eq!(trailing_streams.stdout, "head\nstderr:");
    assert_eq!(trailing_streams.stderr, "tail_err");

    // Truncated stdout containing `\nstderr:\n` with untruncated stderr still
    // splits cleanly using stderr_truncation from the tail.
    let small_tool = UnrestrictedBashTool::with_policy(
        ToolContext::new(temp_root("gents-compact-exec-trunc-split"), false).unwrap(),
        Duration::from_secs(DEFAULT_COMMAND_TIMEOUT_SECS),
        Duration::from_secs(DEFAULT_COMMAND_TIMEOUT_SECS),
        64,
        CommandExecutionPolicy::write_capable(),
    );
    let trunc_output = gents_loop::tool::Tool::call(
        &small_tool,
        BashArgs {
            command: r#"printf 'prefix\nstderr:\n%080d' 0 && printf actual_err >&2"#.to_string(),
            args: Vec::new(),
            cwd: None,
            timeout_secs: Some(DEFAULT_COMMAND_TIMEOUT_SECS),
            raw_json: false,
        },
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();
    let trunc_meta = compact_exec_meta(&trunc_output);
    assert_eq!(trunc_meta["stdout_truncation"]["truncated"], true);
    assert_eq!(trunc_meta["stderr_truncation"]["returned_bytes"], 10);
    let trunc_body = trunc_output
        .split_once('\n')
        .map(|(_, rest)| rest)
        .unwrap_or("");
    let trunc_streams =
        gents_protocol::rendering::command_streams(trunc_body, trunc_meta.as_object());
    assert!(trunc_streams.stdout.starts_with("prefix\nstderr:\n"));
    assert_eq!(trunc_streams.stderr, "actual_err");
}

#[cfg(unix)]
#[nuclei::test]
async fn unrestricted_bash_reports_descendant_bounded_capture() {
    use std::io::Write;
    use std::os::unix::ffi::OsStrExt;

    struct ReleaseGate(std::fs::File);
    impl Drop for ReleaseGate {
        fn drop(&mut self) {
            let _ = self.0.write_all(b"\n");
        }
    }

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("release-gate");
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: path is a live, NUL-terminated string in this private directory.
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    let _release = ReleaseGate(
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(root.path().join("release-gate"))
            .unwrap(),
    );
    let tool = UnrestrictedBashTool::new(
        ToolContext::new(root.path().to_path_buf(), false).unwrap(),
        Duration::from_secs(DEFAULT_COMMAND_TIMEOUT_SECS),
    );

    let output = gents_loop::tool::Tool::call(
        &tool,
        BashArgs {
            command: "exec 3< release-gate; printf ERR >&2; (read release <&3) >/dev/null & exit 0"
                .to_string(),
            args: Vec::new(),
            cwd: None,
            timeout_secs: Some(DEFAULT_COMMAND_TIMEOUT_SECS),
            raw_json: false,
        },
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();

    let meta = compact_exec_meta(&output);
    assert_eq!(meta["ok"], true);
    assert_eq!(meta["exit_code"], 0);
    assert!(meta.get("stdout_capture_incomplete").is_none(), "{output}");
    assert_eq!(meta["stderr_capture_incomplete"], true);
    assert!(output.contains("stderr:\nERR"));
}

#[nuclei::test]
async fn command_policy_explicit_unrestricted_reports_unsandboxed_metadata() {
    let root = temp_root("gents-unrestricted-policy");
    let policy =
        CommandExecutionPolicy::write_capable().with_mode(CommandExecutionMode::Unrestricted);
    let tool = UnrestrictedBashTool::with_policy(
        ToolContext::new(root, false).unwrap(),
        Duration::from_secs(DEFAULT_COMMAND_TIMEOUT_SECS),
        Duration::from_secs(DEFAULT_COMMAND_TIMEOUT_SECS),
        DEFAULT_MAX_COMMAND_CHARS,
        policy,
    );

    let output = gents_loop::tool::Tool::call(
        &tool,
        BashArgs {
            command: "printf".to_string(),
            args: vec!["ok".to_string()],
            cwd: None,
            timeout_secs: Some(DEFAULT_COMMAND_TIMEOUT_SECS),
            raw_json: true,
        },
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();

    let meta: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(meta["ok"], true);
    assert_eq!(meta["execution_mode"], "unrestricted");
    assert_eq!(meta["sandbox"], "unsandboxed_unrestricted");
    assert_eq!(meta["stdout_truncation"]["total_bytes"], 2);
}

#[nuclei::test]
async fn bash_output_supports_raw_json_escape_hatch() {
    let root = temp_root("gents-bash-raw-json");
    let tool = ReadOnlyBashTool::new(
        ToolContext::new(root, false).unwrap(),
        Duration::from_secs(DEFAULT_COMMAND_TIMEOUT_SECS),
        vec!["printf".to_string()],
    );

    let output = gents_loop::tool::Tool::call(
        &tool,
        ReadOnlyBashArgs {
            command: "printf".to_string(),
            args: vec!["json".to_string()],
            cwd: None,
            timeout_secs: Some(DEFAULT_COMMAND_TIMEOUT_SECS),
            raw_json: true,
        },
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();

    assert!(output.starts_with("{\"stdout\":\"json\",\"stderr\":\"\","));
    let value: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(value["ok"], true);
    assert_eq!(value["command"], "printf json");
    assert_eq!(value["stdout"], "json");
    assert_eq!(value["stderr"], "");
}

#[nuclei::test]
async fn bash_nonzero_exit_is_a_typed_tool_failure_with_metadata() {
    let root = temp_root("gents-bash-nonzero");
    let tool = ReadOnlyBashTool::new(
        ToolContext::new(root, false).unwrap(),
        Duration::from_secs(DEFAULT_COMMAND_TIMEOUT_SECS),
        vec!["false".to_string()],
    );
    let boxed: Box<dyn gents_loop::tool::ToolDyn> = Box::new(tool);

    let outcome = crate::runtime_context::call_tool_managed(
        boxed.as_ref(),
        serde_json::json!({ "command": "false" }).to_string(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await;

    match outcome {
        gents_loop::tool_call_lifecycle::ToolOutcome::Failed { class, text, .. } => {
            assert_eq!(
                class,
                gents_loop::tool_call_lifecycle::FailureClass::ToolReturnedError
            );
            let meta = compact_exec_meta(&text);
            assert_eq!(meta["ok"], false);
            assert_eq!(meta["status"], "exit_nonzero");
            assert_ne!(meta["exit_code"], 0);
        }
        other => panic!("nonzero command must be a typed failure, got {other:?}"),
    }
}

#[nuclei::test]
async fn bash_per_call_timeout_is_a_recoverable_typed_failure_with_metadata() {
    let root = temp_root("gents-bash-timeout");
    let tool = ReadOnlyBashTool::new(
        ToolContext::new(root, false).unwrap(),
        Duration::from_secs(1),
        vec!["sleep".to_string()],
    );

    let boxed: Box<dyn gents_loop::tool::ToolDyn> = Box::new(tool);
    let outcome = crate::runtime_context::call_tool_managed(
        boxed.as_ref(),
        serde_json::json!({
            "command": "sleep",
            "args": ["2"],
            "timeout_secs": 1,
        })
        .to_string(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await;

    match outcome {
        gents_loop::tool_call_lifecycle::ToolOutcome::Failed { class, text, .. } => {
            assert_eq!(
                class,
                gents_loop::tool_call_lifecycle::FailureClass::External
            );
            let meta = compact_exec_meta(&text);
            assert_eq!(meta["ok"], false);
            assert_eq!(meta["status"], "timeout");
            assert_eq!(meta["timed_out"], true);
            assert!(meta["exit_code"].is_null());
        }
        other => panic!("per-call timeout must be a recoverable typed failure, got {other:?}"),
    }
}

#[cfg(unix)]
#[nuclei::test]
async fn bash_request_deadline_resolves_to_typed_timeout() {
    let root = temp_root("gents-bash-request-deadline");
    let tool = ReadOnlyBashTool::new(
        ToolContext::new(root, false).unwrap(),
        Duration::from_secs(5),
        vec!["sleep".to_string()],
    );
    let deadline = chrono::Utc::now() + chrono::Duration::milliseconds(100);

    let boxed: Box<dyn gents_loop::tool::ToolDyn> = Box::new(tool);
    let args = serde_json::to_string(&serde_json::json!({
        "command": "sleep",
        "args": ["2"],
        "timeout_secs": 5,
    }))
    .unwrap();
    let scope_call = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
        Some(deadline),
        nuclei::sync::CancellationToken::new(),
    )
    .call();
    let outcome =
        crate::runtime_context::call_tool_managed(boxed.as_ref(), args, &scope_call).await;

    assert!(
        matches!(
            outcome,
            gents_loop::tool_call_lifecycle::ToolOutcome::TimedOut { .. }
        ),
        "bash exceeding the request deadline must resolve to a typed timeout, got {outcome:?}"
    );
}

#[cfg(unix)]
#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn unrestricted_bash_timeout_kills_descendants_and_returns_promptly() {
    let root = temp_root("gents-bash-process-tree-timeout");
    let pid_file = root.join("descendant.pid");
    let tool = UnrestrictedBashTool::with_policy(
        ToolContext::new(root, false).unwrap(),
        Duration::from_secs(60),
        Duration::from_secs(60),
        DEFAULT_MAX_COMMAND_CHARS,
        CommandExecutionPolicy::write_capable().with_mode(CommandExecutionMode::Unrestricted),
    );
    let command = "sleep 2; trap '' TERM; while :; do sleep 1; done & child=$!; printf '%s' \"$child\" > descendant.pid; wait";

    let boxed: Box<dyn gents_loop::tool::ToolDyn> = Box::new(tool);
    let envelope = gents_loop::tool::ToolCallEnvelope::default();
    let mut call = std::pin::pin!(crate::runtime_context::call_tool_managed(
        boxed.as_ref(),
        serde_json::json!({
            "command": command,
            "timeout_secs": 60,
        })
        .to_string(),
        &envelope,
    ));
    let ready = crate::test_support::watch_path_until(
        &pid_file,
        Duration::from_secs(30),
        "bash fixture must start its descendant before testing timeout",
        |path| {
            std::fs::read_to_string(path)
                .ok()
                .and_then(|value| value.trim().parse::<i32>().ok())
        },
    );
    let descendant_pid = nuclei::select! {
        outcome = call.as_mut() => panic!("bash fixture exited before its descendant was ready: {outcome:?}"),
        ready = ready => ready,
    };
    nuclei::time::pause();
    nuclei::time::advance(Duration::from_secs(60)).await;
    nuclei::time::resume();
    let outcome = match nuclei::time::timeout(Duration::from_secs(4), call.as_mut()).await {
        Ok(outcome) => outcome,
        Err(_) => {
            if let Ok(pid) =
                std::fs::read_to_string(&pid_file).map(|value| value.trim().parse::<i32>().unwrap())
            {
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                }
            }
            panic!("bash timeout hung while a descendant held its output pipes open");
        }
    };
    let gents_loop::tool_call_lifecycle::ToolOutcome::Failed {
        class: gents_loop::tool_call_lifecycle::FailureClass::External,
        text: output,
        ..
    } = outcome
    else {
        panic!("background process-tree timeout must be typed failed, got {outcome:?}");
    };

    let meta = compact_exec_meta(&output);
    assert_eq!(meta["status"], "timeout");
    assert_eq!(meta["timed_out"], true);
    assert_unix_process_exited(descendant_pid).await;
}

#[cfg(unix)]
#[nuclei::test]
async fn unrestricted_bash_timeout_keeps_output_printed_before_the_timeout() {
    let root = temp_root("gents-bash-timeout-partial-output");
    let pid_file = root.join("shell.pid");
    let tool = UnrestrictedBashTool::with_policy(
        ToolContext::new(root, false).unwrap(),
        Duration::from_secs(1),
        Duration::from_secs(1),
        DEFAULT_MAX_COMMAND_CHARS,
        CommandExecutionPolicy::write_capable().with_mode(CommandExecutionMode::Unrestricted),
    );
    let command = "printf '%s' \"$$\" > shell.pid; echo compiled-pkg-one; echo compiled-pkg-two; echo warn-from-stderr >&2; sleep 30";

    let boxed: Box<dyn gents_loop::tool::ToolDyn> = Box::new(tool);
    let envelope = gents_loop::tool::ToolCallEnvelope::default();
    let call = crate::runtime_context::call_tool_managed(
        boxed.as_ref(),
        serde_json::json!({
            "command": command,
            "timeout_secs": 1,
        })
        .to_string(),
        &envelope,
    );
    let outcome = nuclei::time::timeout(Duration::from_secs(10), call)
        .await
        .expect("timed-out bash call must return promptly");
    let gents_loop::tool_call_lifecycle::ToolOutcome::Failed {
        class: gents_loop::tool_call_lifecycle::FailureClass::External,
        text: output,
        ..
    } = outcome
    else {
        panic!("per-call timeout must be a recoverable typed failure, got {outcome:?}");
    };

    let meta = compact_exec_meta(&output);
    assert_eq!(meta["status"], "timeout");
    assert_eq!(meta["timed_out"], true);
    assert!(meta["exit_code"].is_null());
    assert!(meta.get("duration_ms").is_none(), "{output}");
    assert!(
        output.contains("compiled-pkg-one\ncompiled-pkg-two"),
        "{output}"
    );
    assert!(output.contains("warn-from-stderr"), "{output}");
    let hint = meta["hint"]
        .as_str()
        .expect("timeout result carries a hint");
    assert!(hint.starts_with("timed out after "), "{hint}");
    assert!(
        hint.contains(gents_protocol::tool_names::GLOB_TOOL_NAME),
        "{hint}"
    );
    assert!(
        hint.contains(gents_protocol::tool_names::GREP_TOOL_NAME),
        "{hint}"
    );
    assert!(hint.contains(r#"process (argv: ["spawn""#), "{hint}");
    let shell_pid = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse::<i32>()
        .unwrap();
    assert_unix_process_exited(shell_pid).await;
}

#[cfg(target_os = "macos")]
async fn assert_unix_process_exited(pid: i32) {
    if unsafe { libc::kill(pid, 0) } == -1
        && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    {
        return;
    }
    nuclei::task::spawn_blocking(move || {
        let kq = unsafe { libc::kqueue() };
        assert!(
            kq >= 0,
            "kqueue failed: {}",
            std::io::Error::last_os_error()
        );
        let change = libc::kevent {
            ident: pid as usize,
            filter: libc::EVFILT_PROC,
            flags: libc::EV_ADD | libc::EV_ONESHOT,
            fflags: libc::NOTE_EXIT,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        let mut event = unsafe { std::mem::zeroed::<libc::kevent>() };
        let timeout = libc::timespec {
            tv_sec: 2,
            tv_nsec: 0,
        };
        let rc = unsafe { libc::kevent(kq, &change, 1, &mut event, 1, &timeout) };
        let err = std::io::Error::last_os_error();
        unsafe { libc::close(kq) };
        let exited = (rc == -1 && err.raw_os_error() == Some(libc::ESRCH))
            || (rc > 0
                && ((event.flags & libc::EV_ERROR != 0 && event.data as i32 == libc::ESRCH)
                    || (event.fflags & libc::NOTE_EXIT != 0)));
        if !exited {
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
            panic!("managed bash descendant process {pid} survived timeout (rc={rc}, err={err})");
        }
    })
    .await;
}

#[cfg(target_os = "linux")]
async fn assert_unix_process_exited(pid: i32) {
    if unsafe { libc::kill(pid, 0) } == -1
        && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    {
        return;
    }
    nuclei::task::spawn_blocking(move || {
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } as libc::c_int;
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ESRCH) {
                return;
            }
            panic!("pidfd_open({pid}) failed: {err}");
        }
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, 2000) };
        let err = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        if rc <= 0 {
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
            panic!("managed bash descendant process {pid} survived timeout (rc={rc}, err={err})");
        }
    })
    .await;
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[nuclei::test]
async fn workspace_write_bash_contains_writes_to_tool_root() {
    if !gents_session::workspace::sandbox::workspace_write_sandbox_enforced() {
        return;
    }

    let root = temp_root("gents-bash-seatbelt");
    let outside = std::env::temp_dir().join(format!(
        "gents-bash-seatbelt-outside-{}",
        uuid::Uuid::new_v4()
    ));
    let tool = UnrestrictedBashTool::new(
        ToolContext::new(root.clone(), false).unwrap(),
        Duration::from_secs(DEFAULT_COMMAND_TIMEOUT_SECS),
    );
    let shell = format!(
        "printf inside > inside.txt; printf outside > {}",
        outside.display()
    );

    let boxed: Box<dyn gents_loop::tool::ToolDyn> = Box::new(tool);
    let outcome = crate::runtime_context::call_tool_managed(
        boxed.as_ref(),
        serde_json::json!({
            "command": shell,
            "timeout_secs": DEFAULT_COMMAND_TIMEOUT_SECS,
            "raw_json": true,
        })
        .to_string(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await;
    let gents_loop::tool_call_lifecycle::ToolOutcome::Failed {
        class: gents_loop::tool_call_lifecycle::FailureClass::ToolReturnedError,
        text: output,
        ..
    } = outcome
    else {
        panic!("seatbelt denial must be typed failed, got {outcome:?}");
    };

    let meta: serde_json::Value = serde_json::from_str(&output).unwrap();
    let expected_sandbox = if cfg!(target_os = "macos") {
        "macos_seatbelt"
    } else {
        "linux_landlock"
    };
    assert_eq!(meta["sandbox"], expected_sandbox);
    assert_ne!(meta["exit_code"].as_i64(), Some(0));
    assert_eq!(
        std::fs::read_to_string(root.join("inside.txt")).unwrap(),
        "inside"
    );
    assert!(!outside.exists(), "sandbox should deny writes outside root");
}

#[cfg(target_os = "macos")]
#[nuclei::test]
async fn workspace_write_bash_cannot_signal_a_process_outside_its_sandbox() {
    if !std::path::Path::new("/usr/bin/sandbox-exec").exists() {
        return;
    }
    let mut outside = std::process::Command::new("/bin/sleep")
        .arg("600")
        .spawn()
        .unwrap();
    let root = temp_root("gents-bash-seatbelt-signal");
    let tool = UnrestrictedBashTool::new(
        ToolContext::new(root.clone(), false).unwrap(),
        Duration::from_secs(DEFAULT_COMMAND_TIMEOUT_SECS),
    );
    let shell = format!(
        "sleep 600 & own=$!; kill -TERM $own && printf own-signalled > own.txt; kill -TERM {}",
        outside.id()
    );
    let boxed: Box<dyn gents_loop::tool::ToolDyn> = Box::new(tool);
    let outcome = crate::runtime_context::call_tool_managed(
        boxed.as_ref(),
        serde_json::json!({
            "command": shell,
            "timeout_secs": DEFAULT_COMMAND_TIMEOUT_SECS,
            "raw_json": true,
        })
        .to_string(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await;
    let still_running = outside.try_wait().unwrap().is_none();
    let _ = outside.kill();
    let _ = outside.wait();
    let gents_loop::tool_call_lifecycle::ToolOutcome::Failed {
        class: gents_loop::tool_call_lifecycle::FailureClass::ToolReturnedError,
        text: output,
        ..
    } = outcome
    else {
        panic!("a refused signal must fail the command, got {outcome:?}");
    };
    let meta: serde_json::Value = serde_json::from_str(&output).unwrap();
    let expected_sandbox = if cfg!(target_os = "macos") {
        "macos_seatbelt"
    } else {
        "linux_landlock"
    };
    assert_eq!(meta["sandbox"], expected_sandbox);
    assert_ne!(meta["exit_code"].as_i64(), Some(0));
    assert!(
        root.join("own.txt").exists(),
        "the sandbox must let a command signal a process it started"
    );
    assert!(
        still_running,
        "the sandbox must refuse a signal to a process it did not start"
    );
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn read_only_bash(root: &Path, command: &str, args: &[&str]) -> String {
    read_only_bash_in(
        root,
        &gents_loop::tool::ToolCallEnvelope::default(),
        command,
        args,
    )
    .await
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn read_only_bash_in(
    root: &Path,
    call: &gents_loop::tool::ToolCallEnvelope,
    command: &str,
    args: &[&str],
) -> String {
    let tool = ReadOnlyBashTool::new(
        ToolContext::new(root.to_path_buf(), false).unwrap(),
        Duration::from_secs(DEFAULT_COMMAND_TIMEOUT_SECS),
        default_read_only_commands(),
    );
    let boxed: Box<dyn gents_loop::tool::ToolDyn> = Box::new(tool);
    match crate::runtime_context::call_tool_managed(
        boxed.as_ref(),
        serde_json::json!({ "command": command, "args": args, "raw_json": true }).to_string(),
        call,
    )
    .await
    {
        gents_loop::tool_call_lifecycle::ToolOutcome::Completed(text)
        | gents_loop::tool_call_lifecycle::ToolOutcome::Failed { text, .. } => text,
        other => panic!("{command} {args:?} did not run: {other:?}"),
    }
}

/// The read-only profile reads everywhere except the credential namespace,
/// which it excludes as the workspace profile does.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[nuclei::test]
async fn read_only_bash_cannot_read_a_protected_credential() {
    if !gents_session::workspace::sandbox::workspace_write_sandbox_enforced() {
        return;
    }
    let expected_sandbox = if cfg!(target_os = "macos") {
        "macos_seatbelt_read_only"
    } else {
        "linux_landlock_read_only"
    };
    let root = temp_root("gents-bash-read-only-credential")
        .canonicalize()
        .unwrap();
    let home = root.join("home");
    let keys = gents_store::local::home::keys_dir(&home);
    std::fs::create_dir_all(&keys).unwrap();
    std::fs::write(keys.join("identity"), "fixture credential").unwrap();
    std::fs::write(root.join("ordinary.txt"), "ordinary content").unwrap();
    let call = crate::runtime_context::entered_with_workspace_overlay(
        &gents_loop::tool::ToolCallEnvelope::default(),
        crate::runtime_context::ToolWorkspaceScope {
            runtime_home: Some(home.clone()),
            ..Default::default()
        },
        gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(None, Default::default()),
    );

    let ordinary = read_only_bash_in(&root, &call, "cat", &["ordinary.txt"]).await;
    let meta: serde_json::Value = serde_json::from_str(&ordinary).unwrap();
    assert_eq!(meta["sandbox"], expected_sandbox, "{ordinary}");
    assert_eq!(meta["exit_code"].as_i64(), Some(0), "{ordinary}");
    assert!(ordinary.contains("ordinary content"), "{ordinary}");

    let credential = keys.join("identity");
    let relative = credential.strip_prefix(&root).unwrap().to_str().unwrap();
    let output = read_only_bash_in(&root, &call, "cat", &[relative]).await;
    let meta: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(meta["sandbox"], expected_sandbox, "{output}");
    assert_ne!(meta["exit_code"].as_i64(), Some(0), "{output}");
    assert!(!output.contains("fixture credential"), "{output}");
}

/// A clean filter that `.gitattributes` names is a configured program no
/// launch option disables: `git diff` starts it, and the read-only profile
/// refuses its write.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[nuclei::test]
async fn read_only_bash_git_runs_under_the_read_only_profile() {
    if !gents_session::workspace::sandbox::workspace_write_sandbox_enforced() {
        return;
    }
    let expected_sandbox = if cfg!(target_os = "macos") {
        "macos_seatbelt_read_only"
    } else {
        "linux_landlock_read_only"
    };
    let root = temp_root("gents-bash-read-only-profile")
        .canonicalize()
        .unwrap();
    let marker =
        std::env::temp_dir().join(format!("gents-read-only-filter-{}", uuid::Uuid::new_v4()));
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(&root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    std::fs::write(root.join(".gitattributes"), "*.txt filter=marked\n").unwrap();
    std::fs::write(root.join("a.txt"), "hello\n").unwrap();
    git(&["add", "."]);
    git(&[
        "-c",
        "user.name=n",
        "-c",
        "user.email=n@example.com",
        "commit",
        "-qm",
        "init",
    ]);
    git(&[
        "config",
        "filter.marked.clean",
        &format!("sh -c 'echo ran > {}; cat'", marker.display()),
    ]);
    std::fs::write(root.join("a.txt"), "hello\nchanged\n").unwrap();

    let output = read_only_bash(&root, "git", &["diff"]).await;
    let meta: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(meta["sandbox"], expected_sandbox, "{output}");
    assert!(
        !marker.exists(),
        "a program git started wrote under the read-only profile"
    );
}

#[nuclei::test]
async fn read_only_bash_refuses_ps_sudo_and_launchctl_as_unlisted() {
    let tool = ReadOnlyBashTool::new(
        ToolContext::new(temp_root("gents-bash-read-only-unlisted"), false).unwrap(),
        Duration::from_secs(DEFAULT_COMMAND_TIMEOUT_SECS),
        default_read_only_commands(),
    );
    let definition = gents_loop::tool::Tool::definition(&tool, String::new()).await;
    let command_description = definition.parameters["properties"]["command"]["description"]
        .as_str()
        .unwrap()
        .to_owned();
    let boxed: Box<dyn gents_loop::tool::ToolDyn> = Box::new(tool);
    for (command, args) in [
        ("ps", vec!["-o", "pid=", "-p", "1"]),
        ("sudo", vec!["/bin/launchctl", "print", "system"]),
        ("/bin/launchctl", vec!["print", "system"]),
    ] {
        let name = command.rsplit('/').next().unwrap();
        assert!(
            !command_description
                .split([' ', ',', '.'])
                .any(|word| word == name),
            "{command_description}"
        );
        let outcome = crate::runtime_context::call_tool_managed(
            boxed.as_ref(),
            serde_json::json!({ "command": command, "args": args }).to_string(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await;
        let text = match outcome {
            gents_loop::tool_call_lifecycle::ToolOutcome::Failed { text, .. } => text,
            other => panic!("{command} was not refused: {other:?}"),
        };
        assert!(
            text.contains(&format!(
                "command is not allowed by the read-only bash tool: {name}"
            )),
            "{text}"
        );
    }
}

fn edit_args(path: &str, edits: &[(&str, &str)]) -> EditFileArgs {
    EditFileArgs {
        path: path.to_string(),
        edits: edits
            .iter()
            .map(|(old, new)| EditArgs {
                old_text: old.to_string(),
                new_text: new.to_string(),
                replace_all: false,
            })
            .collect(),
        raw_json: true,
        dry_run: false,
        match_mode: None,
        expected_content_hash: None,
    }
}

fn write_args(path: &str, content: &str) -> WriteFileArgs {
    WriteFileArgs {
        path: path.to_string(),
        content: content.to_string(),
        raw_json: true,
        expected_content_hash: None,
        overwrite: false,
    }
}

#[nuclei::test]
async fn write_file_guards_existing_content_by_hash_or_explicit_overwrite() {
    let root = temp_root("gents-write-guard");
    let file = root.join("notes.txt");
    let context = ToolContext::new(root, false).unwrap();
    let writer = WriteFileTool::new(context.clone());
    let reader = ReadFileTool::new(context, DEFAULT_MAX_FILE_CHARS);

    let created = gents_loop::tool::Tool::call(
        &writer,
        write_args("notes.txt", "one\n"),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .expect("creating a new file is unguarded");
    let created: serde_json::Value = serde_json::from_str(&created).unwrap();
    assert_eq!(created["created"], true);
    let written_hash = created["content_hash"].as_str().unwrap().to_string();

    let refused = gents_loop::tool::Tool::call(
        &writer,
        write_args("notes.txt", "blind\n"),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .expect_err("blind overwrite must be refused");
    let refused = refused.to_string();
    assert!(refused.contains("already exists"), "{refused}");
    assert!(
        !refused.contains(&written_hash),
        "the refusal must not disclose the current hash: {refused}"
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "one\n");

    let read = gents_loop::tool::Tool::call(
        &reader,
        ReadFileArgs {
            path: "notes.txt".to_string(),
            start_line: None,
            end_line: None,
            max_chars: Some(DEFAULT_MAX_FILE_CHARS),
            raw_json: true,
        },
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();
    let read: serde_json::Value = serde_json::from_str(&read).unwrap();
    let read_hash = read["content_hash"].as_str().unwrap().to_string();
    assert_eq!(read_hash, written_hash);

    std::fs::write(&file, "changed by operator\n").unwrap();
    let mut stale = write_args("notes.txt", "two\n");
    stale.expected_content_hash = Some(read_hash.clone());
    let stale = gents_loop::tool::Tool::call(
        &writer,
        stale,
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .expect_err("a stale hash must be refused");
    let stale = stale.to_string();
    assert!(stale.contains("has changed since it was read"), "{stale}");
    assert!(
        !stale.contains(&gents_protocol::file_changes::content_hash(
            b"changed by operator\n"
        )),
        "the stale refusal must not disclose the current hash: {stale}"
    );
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "changed by operator\n"
    );

    let mut current = write_args("notes.txt", "two\n");
    current.expected_content_hash = Some(gents_protocol::file_changes::content_hash(
        b"changed by operator\n",
    ));
    let current = gents_loop::tool::Tool::call(
        &writer,
        current,
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .expect("the current hash authorizes the replacement");
    let current: serde_json::Value = serde_json::from_str(&current).unwrap();
    assert_eq!(current["created"], false);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "two\n");

    let mut forced = write_args("notes.txt", "three\n");
    forced.overwrite = true;
    gents_loop::tool::Tool::call(
        &writer,
        forced,
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .expect("explicit overwrite replaces regardless of current content");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "three\n");

    let mut both = write_args("notes.txt", "four\n");
    both.expected_content_hash = Some(gents_protocol::file_changes::content_hash(b"three\n"));
    both.overwrite = true;
    let both = gents_loop::tool::Tool::call(
        &writer,
        both,
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .expect_err("a hash with overwrite=true is ambiguous");
    assert!(both.to_string().contains("conflict"), "{both}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "three\n");

    let mut vanished = write_args("gone.txt", "x");
    vanished.expected_content_hash = Some(read_hash);
    let vanished = gents_loop::tool::Tool::call(
        &writer,
        vanished,
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .expect_err("a hash for a missing file must be refused");
    assert!(
        vanished.to_string().contains("no longer exists"),
        "{vanished}"
    );
    assert!(!file.with_file_name("gone.txt").exists());
}

#[nuclei::test]
async fn read_file_reports_raw_content_hash() {
    let root = temp_root("gents-read-hash");
    std::fs::write(root.join("config.json"), "{\"max_turns\": 20}\n").unwrap();
    let tool = ReadFileTool::new(
        ToolContext::new(root, false).unwrap(),
        DEFAULT_MAX_FILE_CHARS,
    );
    let output = gents_loop::tool::Tool::call(
        &tool,
        ReadFileArgs {
            path: "config.json".to_string(),
            start_line: None,
            end_line: None,
            max_chars: Some(DEFAULT_MAX_FILE_CHARS),
            raw_json: true,
        },
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();
    let value: serde_json::Value = serde_json::from_str(&output).unwrap();
    let hash = value["content_hash"].as_str().unwrap();
    assert!(hash.starts_with("sha256:"), "{hash}");
    assert_eq!(hash.len(), "sha256:".len() + 64);
}

#[nuclei::test]
async fn edit_file_dry_run_previews_diff_without_writing() {
    let root = temp_root("gents-edit-dry-run");
    let file = root.join("config.json");
    std::fs::write(&file, "{\n  \"max_turns\": 20\n}\n").unwrap();
    let tool = EditFileTool::new(ToolContext::new(root, false).unwrap());
    let mut args = edit_args(
        "config.json",
        &[("\"max_turns\": 20", "\"max_turns\": 250")],
    );
    args.dry_run = true;
    let output =
        gents_loop::tool::Tool::call(&tool, args, &gents_loop::tool::ToolCallEnvelope::default())
            .await
            .unwrap();
    let value: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(value["dry_run"], true, "{value}");
    assert!(
        value["diff"].as_str().unwrap().contains("max_turns"),
        "{value}"
    );
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "{\n  \"max_turns\": 20\n}\n"
    );
}

#[nuclei::test]
async fn edit_file_stale_hash_rejects_before_matching_without_disclosing_current() {
    let root = temp_root("gents-edit-stale");
    let file = root.join("a.txt");
    std::fs::write(&file, "dup\ndup\n").unwrap();
    let tool = EditFileTool::new(ToolContext::new(root, false).unwrap());
    let mut args = edit_args("a.txt", &[("dup", "x")]);
    args.expected_content_hash =
        Some("sha256:0000000000000000000000000000000000000000000000000000000000000000".to_string());
    let err =
        gents_loop::tool::Tool::call(&tool, args, &gents_loop::tool::ToolCallEnvelope::default())
            .await
            .expect_err("stale hash must reject");
    let text = err.to_string();
    assert!(text.contains("changed since"), "{text}");
    assert!(
        !text.contains(&gents_protocol::file_changes::content_hash(b"dup\ndup\n")),
        "the stale refusal must not disclose the current hash: {text}"
    );
    assert!(
        text.contains("re-read") || text.contains("Re-read"),
        "{text}"
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "dup\ndup\n");
}

#[nuclei::test]
async fn edit_file_success_reports_strategy_hashes_and_diff() {
    let root = temp_root("gents-edit-success");
    let file = root.join("profile.json");
    std::fs::write(&file, "{\n  \"max_turns\": 20\n}\n").unwrap();
    let pre_hash = {
        use sha2::{Digest, Sha256};
        format!("sha256:{:x}", Sha256::digest(std::fs::read(&file).unwrap()))
    };
    let tool = EditFileTool::new(ToolContext::new(root, false).unwrap());
    let mut args = edit_args(
        "profile.json",
        &[("  \"max_turns\": 20   ", "  \"max_turns\": 250")],
    );
    args.expected_content_hash = Some(pre_hash.clone());
    let output =
        gents_loop::tool::Tool::call(&tool, args, &gents_loop::tool::ToolCallEnvelope::default())
            .await
            .unwrap();
    let value: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(
        value["edits"][0]["strategy"], "trailing_whitespace",
        "{value}"
    );
    assert_eq!(value["pre_edit_hash"].as_str().unwrap(), pre_hash);
    assert!(value["post_edit_hash"]
        .as_str()
        .unwrap()
        .starts_with("sha256:"));
    assert_ne!(value["post_edit_hash"], value["pre_edit_hash"]);
    assert!(value["diff"].as_str().unwrap().contains("+"), "{value}");
    assert!(std::fs::read_to_string(&file)
        .unwrap()
        .contains("\"max_turns\": 250"));
}

#[nuclei::test]
async fn edit_file_not_found_error_carries_closest_match() {
    let root = temp_root("gents-edit-closest");
    std::fs::write(root.join("a.yaml"), "max_turns: 20\nmodel: fixture-model\n").unwrap();
    let tool = EditFileTool::new(ToolContext::new(root, false).unwrap());
    let err = gents_loop::tool::Tool::call(
        &tool,
        edit_args("a.yaml", &[("max_turns: 21", "max_turns: 250")]),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .expect_err("no match");
    let text = err.to_string();
    assert!(text.contains("Closest match"), "{text}");
    assert!(text.contains("line 1"), "{text}");
    assert!(text.contains("% similar"), "{text}");
    assert!(text.contains("edits[0]"), "{text}");
    assert!(text.contains("next call: read {"), "{text}");
}

#[nuclei::test]
async fn edit_file_ambiguous_error_lists_occurrences() {
    let root = temp_root("gents-edit-ambiguous");
    std::fs::write(root.join("a.txt"), "x = 1\ny\nx = 1\n").unwrap();
    let tool = EditFileTool::new(ToolContext::new(root, false).unwrap());
    let err = gents_loop::tool::Tool::call(
        &tool,
        edit_args("a.txt", &[("x = 1", "x = 2")]),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .expect_err("ambiguous");
    let text = err.to_string();
    assert!(text.contains("2 "), "{text}");
    assert!(text.contains("line 1"), "{text}");
    assert!(text.contains("line 3"), "{text}");
    assert!(text.contains("replace_all"), "{text}");
    assert!(text.contains("edits[0]"), "{text}");
    assert!(text.contains("next call: read {"), "{text}");
}

#[nuclei::test]
async fn edit_file_crlf_file_round_trips() {
    let root = temp_root("gents-edit-crlf");
    let file = root.join("w.ini");
    std::fs::write(&file, "a=1\r\nmax_turns=20\r\n").unwrap();
    let tool = EditFileTool::new(ToolContext::new(root, false).unwrap());
    let output = gents_loop::tool::Tool::call(
        &tool,
        edit_args("w.ini", &[("max_turns=20", "max_turns=250")]),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();
    let _: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), b"a=1\r\nmax_turns=250\r\n");
}

#[nuclei::test]
async fn edit_file_regex_mode_and_plain_insert() {
    let root = temp_root("gents-edit-regex-ops");
    let file = root.join("c.toml");
    std::fs::write(&file, "timeout = 1800\n").unwrap();
    let tool = EditFileTool::new(ToolContext::new(root.clone(), false).unwrap());
    let mut args = edit_args("c.toml", &[(r"timeout = (\d+)", "timeout = 3600 # was $1")]);
    args.match_mode = Some("regex".to_string());
    gents_loop::tool::Tool::call(&tool, args, &gents_loop::tool::ToolCallEnvelope::default())
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "timeout = 3600 # was 1800\n"
    );

    gents_loop::tool::Tool::call(
        &tool,
        edit_args(
            "c.toml",
            &[(
                "timeout = 3600 # was 1800",
                "timeout = 3600 # was 1800\nretries = 3",
            )],
        ),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "timeout = 3600 # was 1800\nretries = 3\n"
    );
}

#[nuclei::test]
async fn edit_file_batch_refusal_text_names_an_invalid_regex() {
    let content = b"timeout = 1800\n";
    let mut args = edit_args(
        "c.toml",
        &[(r"timeout = (\d+)", "timeout = 3600"), ("(unclosed", "x")],
    );
    args.match_mode = Some("regex".to_string());
    let error = regex::RegexBuilder::new(&args.edits[1].old_text)
        .build()
        .unwrap_err();
    let (output, file) = edit_in("gents-edit-batch-invalid-regex", content, args).await;
    assert_eq!(
        output.expect_err("refused").to_string(),
        format!(
            "edit refused 1 of 2 edits in c.toml; nothing was written.\n\
             edits[1]: regex failed to parse: {error}.\n\
             Resend the whole call with those edits rebuilt from the current content; \
             next call: read {{\"path\":\"c.toml\"}}"
        )
    );
    assert_eq!(file, content);
}

async fn edit_in(
    name: &str,
    content: &[u8],
    args: EditFileArgs,
) -> (Result<String, ToolError>, Vec<u8>) {
    let root = temp_root(name);
    let file = root.join(&args.path);
    std::fs::write(&file, content).unwrap();
    let tool = EditFileTool::new(ToolContext::new(root, false).unwrap());
    let result =
        gents_loop::tool::Tool::call(&tool, args, &gents_loop::tool::ToolCallEnvelope::default())
            .await;
    (result, std::fs::read(&file).unwrap())
}

#[nuclei::test]
async fn edit_file_batch_applies_disjoint_edits_once() {
    let (output, file) = edit_in(
        "gents-edit-batch-disjoint",
        b"a = 1\nb = 2\nc = 3\n",
        edit_args("a.txt", &[("a = 1", "a = 10"), ("c = 3", "c = 30")]),
    )
    .await;
    let value: serde_json::Value = serde_json::from_str(&output.unwrap()).unwrap();
    assert_eq!(file, b"a = 10\nb = 2\nc = 30\n");
    assert_eq!(value["replacements_applied"], 2, "{value}");
    assert_eq!(value["edits"].as_array().unwrap().len(), 2, "{value}");
    assert_eq!(
        value["diff"],
        "@@ line 1\n-    1 | a = 1\n+    1 | a = 10\n     2 | b = 2\n-    3 | c = 3\n+    3 | c = 30\n     4 |"
    );
}

#[nuclei::test]
async fn edit_file_batch_result_ignores_edit_order() {
    let (output, file) = edit_in(
        "gents-edit-batch-order",
        b"a = 1\nb = 2\nc = 3\n",
        edit_args("a.txt", &[("c = 3", "c = 30"), ("a = 1", "a = 10")]),
    )
    .await;
    output.unwrap();
    assert_eq!(file, b"a = 10\nb = 2\nc = 30\n");
}

#[nuclei::test]
async fn edit_file_batch_refuses_all_problems_and_writes_nothing() {
    let content = b"a = 1\nb = 2\nc = 3\nb = 2\n";
    let (output, file) = edit_in(
        "gents-edit-batch-problems",
        content,
        edit_args(
            "a.txt",
            &[
                ("a = 1", "a = 10"),
                ("missing = 0", "missing = 1"),
                ("c = 3", "c = 30"),
                ("b = 2", "b = 20"),
            ],
        ),
    )
    .await;
    let text = output.expect_err("refused").to_string();
    for needle in [
        "refused 2 of 4",
        "edits[1]",
        "edits[3]",
        "nothing was written",
        "next call: read {",
    ] {
        assert!(text.contains(needle), "{needle}: {text}");
    }
    assert_eq!(file, content);
}

#[nuclei::test]
async fn edit_file_batch_refusal_text_names_every_problem_and_where_edits_collide() {
    let content = b"a = 1\nb = 2\nc = 3\nd = 4\na = 1 # tail\n";
    let mut args = edit_args(
        "a.txt",
        &[
            ("b = 9", "b = 90"),
            ("c = 3", "c = 3"),
            ("a = 1", "a = 10"),
            ("d = 4\na = 1 # tail", "d = 40\na = 10 # tail"),
            ("b = 2", "b = 20"),
        ],
    );
    args.edits[2].replace_all = true;
    let (output, file) = edit_in("gents-edit-batch-refusal-text", content, args).await;
    assert_eq!(
        output.expect_err("refused").to_string(),
        "edit refused 4 of 5 edits in a.txt; nothing was written.\n\
         edits[0]: old_text was not found. Closest match (80% similar) at line 2:\n\
         \x20 your text: b = 9\n\
         \x20 file has:  b = 2\n\
         edits[1]: replaces text with identical text.\n\
         edits[2] and edits[3] overlap at lines 4-5; merge them into one edit or narrow one of them.\n\
         Resend the whole call with those edits rebuilt from the current content; \
         next call: read {\"path\":\"a.txt\"}"
    );
    assert_eq!(file, content);
}

#[nuclei::test]
async fn edit_file_batch_refuses_overlap_naming_both() {
    let content = b"alpha beta gamma\n";
    let (output, file) = edit_in(
        "gents-edit-batch-overlap",
        content,
        edit_args("a.txt", &[("alpha beta", "x"), ("beta gamma", "y")]),
    )
    .await;
    let text = output.expect_err("overlap").to_string();
    assert!(text.contains("edits[0] and edits[1] overlap"), "{text}");
    assert_eq!(file, content);
}

#[nuclei::test]
async fn edit_file_batch_refuses_overlap_across_rungs() {
    let content = b"  key: 1\n";
    let (output, file) = edit_in(
        "gents-edit-batch-overlap-rungs",
        content,
        edit_args("a.txt", &[("key: 1", "key: 2"), ("    key: 1", "key: 3")]),
    )
    .await;
    let text = output.expect_err("overlap").to_string();
    assert!(text.contains("edits[0] and edits[1] overlap"), "{text}");
    assert_eq!(file, content);
}

#[nuclei::test]
async fn edit_file_batch_refuses_edits_that_cancel_out() {
    let content = b"foobar\n";
    let (output, file) = edit_in(
        "gents-edit-batch-cancel",
        content,
        edit_args("a.txt", &[("foo", "foobar"), ("bar", "")]),
    )
    .await;
    assert_eq!(
        output.expect_err("unchanged").to_string(),
        r#"the edits together leave a.txt unchanged; nothing was written; next call: read {"path":"a.txt"}"#
    );
    assert_eq!(file, content);
}

#[nuclei::test]
async fn edit_file_batch_replace_all_occurrence_overlap_is_refused() {
    let content = b"x\nx\n";
    let mut args = edit_args("a.txt", &[("x", "y"), ("x\nx", "z")]);
    args.edits[0].replace_all = true;
    let (output, file) = edit_in("gents-edit-batch-replace-all", content, args).await;
    let text = output.expect_err("overlap").to_string();
    assert!(text.contains("edits[0] and edits[1] overlap"), "{text}");
    assert_eq!(file, content);
}

#[nuclei::test]
async fn edit_file_batch_keeps_crlf_and_bom() {
    let (output, file) = edit_in(
        "gents-edit-batch-crlf-bom",
        b"\xEF\xBB\xBFa=1\r\nb=2\r\nc=3\r\n",
        edit_args("a.txt", &[("a=1", "a=10"), ("c=3", "c=30")]),
    )
    .await;
    output.unwrap();
    assert_eq!(file, b"\xEF\xBB\xBFa=10\r\nb=2\r\nc=30\r\n");
}

#[nuclei::test]
async fn edit_file_batch_dry_run_writes_nothing_and_shows_two_hunks() {
    let content = (1..=40)
        .map(|n| format!("line {n:02}\n"))
        .collect::<String>();
    let mut args = edit_args("a.txt", &[("line 03", "LINE 03"), ("line 38", "LINE 38")]);
    args.dry_run = true;
    let (output, file) = edit_in("gents-edit-batch-dry-run", content.as_bytes(), args).await;
    let value: serde_json::Value = serde_json::from_str(&output.unwrap()).unwrap();
    let diff = value["diff"].as_str().unwrap();
    assert_eq!(diff.matches("@@ line").count(), 2, "{diff}");
    assert_eq!(file, content.as_bytes());
}

#[nuclei::test]
async fn edit_file_empty_edits_is_refused() {
    let content = b"a = 1\n";
    let (output, file) = edit_in("gents-edit-empty", content, edit_args("a.txt", &[])).await;
    let text = output.expect_err("empty edits").to_string();
    assert_eq!(
        text,
        r#"edits must contain at least one edit; next call: read {"path":"a.txt"}"#
    );
    assert_eq!(file, content);
}

#[test]
fn edit_file_args_refuse_stringified_edits() {
    let error = gents_loop::tool::parse_tool_args::<EditFileArgs>(r#"{"path":"a","edits":"[]"}"#)
        .expect_err("a stringified edits array is refused");
    assert!(error.to_string().contains("expected a sequence"), "{error}");
}

#[nuclei::test]
async fn edit_file_definition_is_the_designed_schema() {
    let tool = EditFileTool::new(ToolContext::new(temp_root("gents-edit-schema"), false).unwrap());
    let definition = gents_loop::tool::Tool::definition(&tool, String::new()).await;
    assert_eq!(
        serde_json::to_value(definition).unwrap(),
        serde_json::json!({
            "name": "edit",
            "description": "Edit an existing file under workspace/root. Each edits[] old_text must match one unique place in the original file (tolerates whitespace/CRLF drift); edits must not overlap; all apply or none.",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "edits": {
                        "type": "array",
                        "minItems": 1,
                        "items": {
                            "type": "object",
                            "properties": {
                                "old_text": {"type": "string", "description": "Text or regex."},
                                "new_text": {"type": "string", "description": "Replacement (regex: $1..)."},
                                "replace_all": {"type": "boolean", "default": false}
                            },
                            "required": ["old_text", "new_text"]
                        }
                    },
                    "dry_run": {"type": "boolean", "default": false},
                    "match_mode": {"type": "string", "enum": ["ladder", "regex"], "default": "ladder", "description": "ladder (tolerant) or regex."},
                    "expected_content_hash": {"type": "string", "description": "content_hash guard."},
                    "raw_json": {"type": "boolean", "default": false, "description": "JSON."}
                },
                "required": ["path", "edits"]
            }
        })
    );
}

#[nuclei::test]
async fn edit_file_rejects_non_utf8_instead_of_corrupting() {
    let root = temp_root("gents-edit-non-utf8");
    let file = root.join("latin1.txt");
    std::fs::write(&file, b"caf\xe9 target\n").unwrap();
    let tool = EditFileTool::new(ToolContext::new(root, false).unwrap());
    let err = gents_loop::tool::Tool::call(
        &tool,
        edit_args("latin1.txt", &[("target", "x")]),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .expect_err("non-UTF-8 must be rejected");
    assert!(err.to_string().contains("UTF-8"), "{err}");
    assert_eq!(std::fs::read(&file).unwrap(), b"caf\xe9 target\n");
}

#[nuclei::test]
async fn edit_file_concurrent_edits_do_not_lose_updates() {
    let root = temp_root("gents-edit-concurrent");
    let file = root.join("both.txt");
    let tool = EditFileTool::new(ToolContext::new(root, false).unwrap());
    for round in 0..20 {
        std::fs::write(&file, "alpha: 0\nbeta: 0\n").unwrap();
        let envelope = gents_loop::tool::ToolCallEnvelope::default();
        let a = gents_loop::tool::Tool::call(
            &tool,
            edit_args("both.txt", &[("alpha: 0", "alpha: 1")]),
            &envelope,
        );
        let envelope = gents_loop::tool::ToolCallEnvelope::default();
        let b = gents_loop::tool::Tool::call(
            &tool,
            edit_args("both.txt", &[("beta: 0", "beta: 1")]),
            &envelope,
        );
        let (ra, rb) = nuclei::join!(a, b);
        ra.unwrap();
        rb.unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert_eq!(
            text, "alpha: 1\nbeta: 1\n",
            "round {round}: lost update, file is {text:?}"
        );
    }
}

#[nuclei::test]
async fn write_file_and_edit_file_serialize_on_the_same_lock() {
    let root = temp_root("gents-write-edit-serialize");
    let file = root.join("both.txt");
    let context = ToolContext::new(root, false).unwrap();
    let editor = EditFileTool::new(context.clone());
    let writer = WriteFileTool::new(context);
    for round in 0..20 {
        std::fs::write(&file, "alpha: 0\nbeta: 0\n").unwrap();
        let envelope = gents_loop::tool::ToolCallEnvelope::default();
        let edit = gents_loop::tool::Tool::call(
            &editor,
            edit_args("both.txt", &[("alpha: 0", "alpha: 1")]),
            &envelope,
        );
        let envelope = gents_loop::tool::ToolCallEnvelope::default();
        let write = gents_loop::tool::Tool::call(
            &writer,
            WriteFileArgs {
                path: "both.txt".to_string(),
                content: "alpha: 0\nbeta: 1\n".to_string(),
                raw_json: false,
                expected_content_hash: None,
                overwrite: true,
            },
            &envelope,
        );
        let (re, rw) = nuclei::join!(edit, write);
        rw.unwrap();
        re.unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        let legal = text == "alpha: 1\nbeta: 1\n" // write then edit
            || text == "alpha: 0\nbeta: 1\n"; // edit then write (write wins)
        assert!(legal, "round {round}: torn interleaving produced {text:?}");
    }
}

#[cfg(unix)]
#[test]
fn mutation_lock_keys_resolve_symlinked_parents_for_new_files() {
    let root = temp_root("gents-lock-alias");
    std::fs::create_dir_all(root.join("real")).unwrap();
    std::os::unix::fs::symlink(root.join("real"), root.join("alias")).unwrap();
    let via_alias = super::file_tools::file_mutation_lock_for(&root.join("alias/new.txt"));
    let via_real = super::file_tools::file_mutation_lock_for(&root.join("real/new.txt"));
    assert!(
        std::sync::Arc::ptr_eq(&via_alias, &via_real),
        "alias and real spellings of a new file must share one lock"
    );
}

#[test]
fn command_timeout_resolution_matches_advertised_schema() {
    use super::shared::resolve_command_timeout;

    let foreground_default = Duration::from_secs(120);
    let foreground_max = Duration::from_secs(3_600);
    assert_eq!(
        resolve_command_timeout(None, foreground_default, foreground_max, false),
        foreground_default,
        "omission must apply the advertised default, not the ceiling"
    );
    assert_eq!(
        resolve_command_timeout(Some(600), foreground_default, foreground_max, false),
        Duration::from_secs(600),
        "explicit foreground requests may exceed the default up to the ceiling"
    );
    assert_eq!(
        resolve_command_timeout(Some(7_200), foreground_default, foreground_max, false),
        foreground_max,
        "explicit foreground requests are capped at the ceiling"
    );
    assert_eq!(
        resolve_command_timeout(Some(5), foreground_default, foreground_max, false),
        Duration::from_secs(5)
    );
    assert_eq!(
        resolve_command_timeout(Some(0), foreground_default, foreground_max, false),
        Duration::from_secs(1)
    );
    assert_eq!(
        resolve_command_timeout(Some(600), foreground_default, foreground_default, false),
        foreground_default,
        "max equal to default reproduces the coupled ceiling"
    );
    assert_eq!(
        resolve_command_timeout(Some(600), foreground_default, Duration::from_secs(1), false),
        foreground_default,
        "a misconfigured max below the default is raised to the default"
    );

    let budget = Duration::from_secs(BACKGROUND_COMMAND_TIMEOUT_SECS);
    assert_eq!(
        resolve_command_timeout(None, foreground_default, foreground_max, true),
        budget,
        "background command timeout omission uses the command budget"
    );
    assert_eq!(
        resolve_command_timeout(Some(7_200), foreground_default, foreground_max, true),
        Duration::from_secs(7_200),
        "background requests are exempt from the foreground ceiling"
    );
    assert_eq!(
        resolve_command_timeout(Some(999_999), foreground_default, foreground_max, true),
        budget,
        "background requests are still capped at the background budget"
    );
    assert_eq!(
        resolve_command_timeout(Some(0), foreground_default, foreground_max, true),
        Duration::from_secs(1)
    );
}

#[cfg(unix)]
#[nuclei::test]
async fn backgrounded_bash_is_exempt_from_foreground_ceiling() {
    let root = temp_root("gents-bash-bg-ceiling");
    let tool = ReadOnlyBashTool::new(
        ToolContext::new(root, false).unwrap(),
        Duration::from_secs(1),
        vec!["sleep".to_string()],
    );

    let deadline = chrono::Utc::now() + chrono::Duration::seconds(30);
    let scope_call = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry {
        background: true,
        ..gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
            Some(deadline),
            nuclei::sync::CancellationToken::new(),
        )
    }
    .call();
    let output = gents_loop::tool::Tool::call(
        &tool,
        ReadOnlyBashArgs {
            command: "sleep".to_string(),
            args: vec!["2".to_string()],
            cwd: None,
            timeout_secs: None,
            raw_json: false,
        },
        &scope_call,
    )
    .await
    .unwrap();

    let meta = compact_exec_meta(&output);
    assert_eq!(
        meta["ok"], true,
        "a backgrounded command must not be killed by the 1s foreground ceiling: {output}"
    );
    assert!(meta.get("timed_out").is_none(), "{output}");
}

#[nuclei::test]
async fn artifact_command_without_runtime_grant_never_dispatches() {
    let root = temp_root("artifact-missing-grant");
    let context = ToolContext::new(root.clone(), false).unwrap();
    let policy =
        CommandExecutionPolicy::write_capable().with_mode(CommandExecutionMode::ArtifactWrite);
    let error = super::shared::run_command(
        &gents_loop::tool::ToolCallEnvelope::default(),
        &context,
        "bash",
        super::shared::CommandRequest {
            command_name: "/bin/sh",
            args: &["-c".into(), "touch escaped".into()],
            cwd: None,
            timeout: Duration::from_secs(5),
            raw_json: false,
            max_output_chars: DEFAULT_MAX_COMMAND_CHARS,
        },
        &policy,
    )
    .await
    .unwrap_err();
    assert!(
        error.to_string().contains("artifact_write requires"),
        "{error}"
    );
    assert!(!root.join("escaped").exists());
}

#[cfg(target_os = "macos")]
#[nuclei::test(threads = 4)]
async fn generated_artifact_spawn_cases_drive_live_foreground_and_background_launches() {
    use futures::StreamExt;
    use gents_lean_vocab::families::contracts_artifact_spawn_launch as family;

    let cases = nuclei::task::spawn_blocking(family::cases).await;
    futures::stream::iter(cases)
        .map(|case| {
            nuclei::spawn(async move {
                let fx = gents_session::workspace::artifact_test_fixture(&[]).await;
                assert_eq!(case.input.requested_mode, "artifact_write");
                let name = case.input.name.as_str();
                let background = match case.input.kind.as_str() {
                    "background" => true,
                    "foreground" => false,
                    other => panic!("{name}: launch family holds no {other} spawn"),
                };
                let grant = case.input.binding.as_ref().map(|_| fx.grant.clone());
                if case
                    .input
                    .binding
                    .as_ref()
                    .is_some_and(|binding| !binding.incarnation_matches)
                {
                    let doc = gents_store::graphql::escape_graphql_string(fx.grant.request_doc_id());
                    let mutation = format!(
                        r#"mutation {{ update_AgentRequest(filter: {{ _docID: {{ _eq: "{doc}" }} }}, input: {{ execution_lease_expires_at: "2000-01-01T00:00:00Z" }}) {{ _docID }} }}"#
                    );
                    let result = fx.node.execute(&mutation).await;
                    assert!(!result.has_errors(), "{:?}", result.errors);
                }
                let root = fx.grant.source_root().to_path_buf();
                let output = fx.grant.root().join("target").join(name);
                let script = format!(
                    "printf artifact > \"$CARGO_TARGET_DIR/{name}\"; printf temporary > \"$TMPDIR/{name}\""
                );
                let operation = async move {
                    let scope_call = crate::runtime_context::entered_with_workspace_overlay(
                        &gents_loop::tool::ToolCallEnvelope::default(),
                        crate::runtime_context::ToolWorkspaceScope {
                            runtime_home: None,
                            workspace_cwd: Some(root.clone()),
                            workspace_root: Some(root.clone()),
                            workspace_authority: Some(WorkspaceAuthority::ReadOnly),
                            workspace_artifact: grant,
                        },
                        gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry {
                            background,
                            ..gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
                                None,
                                nuclei::sync::CancellationToken::new(),
                            )
                        },
                    );
                    async move {
                        let context = ToolContext::new(root, false).unwrap();
                        let policy = CommandExecutionPolicy::write_capable()
                            .with_mode(CommandExecutionMode::ArtifactWrite)
                            .with_network_mode(CommandNetworkMode::Disabled);
                        super::shared::run_command(
                            &scope_call,
                            &context,
                            "bash",
                            super::shared::CommandRequest {
                                command_name: "/bin/sh",
                                args: &["-c".into(), script],
                                cwd: None,
                                timeout: Duration::from_secs(10),
                                raw_json: false,
                                max_output_chars: DEFAULT_MAX_COMMAND_CHARS,
                            },
                            &policy,
                        )
                        .await
                    }
                    .await
                };
                let result = if background {
                    nuclei::spawn(operation).await
                } else {
                    operation.await
                };
                let dispatched = result.is_ok();
                assert_eq!(
                    output.exists(),
                    dispatched,
                    "{name}: dispatch effect disagrees with the result: {result:?}"
                );
                assert_eq!(fx.grant.root().join("tmp").join(name).exists(), dispatched);
                case.check(family::ArtifactSpawnOutput {
                    mode: dispatched
                        .then(|| CommandExecutionMode::ArtifactWrite.as_str().to_string()),
                });
            })
        })
        .buffer_unordered(4)
        .for_each(|()| async {})
        .await;
}

#[cfg(target_os = "macos")]
#[nuclei::test]
async fn artifact_managed_command_enforces_source_inode_and_network_boundaries() {
    use std::os::unix::fs::PermissionsExt;
    let fx =
        gents_session::workspace::artifact_test_fixture(&[("protected.txt", "source sentinel\n")])
            .await;
    let outside = tempfile::tempdir().unwrap();
    let sentinel = outside.path().join("external.txt");
    std::fs::write(&sentinel, "external sentinel\n").unwrap();
    let protected = fx.grant.source_root().join("protected.txt");
    let original_mode = std::fs::metadata(&protected).unwrap().permissions().mode();
    let script = r#"import os, pathlib, socket, errno, sys
source=pathlib.Path('protected.txt'); artifact=pathlib.Path(os.environ['CARGO_TARGET_DIR']); external=pathlib.Path(sys.argv[1])
def denied(operation):
    try: operation()
    except OSError as error:
        assert error.errno in (errno.EPERM,errno.EACCES), repr(error)
    else: raise AssertionError('forbidden syscall succeeded')
(artifact/'success').write_text('artifact output')
denied(lambda:source.write_text('escape'))
denied(lambda:os.rename(source,artifact/'renamed'))
denied(lambda:os.chmod(source,0o777))
denied(lambda:os.unlink(source))
for name,target in [('source-link',source.resolve()),('external-link',external)]:
    link=artifact/name; os.symlink(target,link)
    denied(lambda:link.write_text('symlink escape'))
denied(lambda:os.link(source,artifact/'hardlink'))
with socket.socket() as connection:
    connection.settimeout(2)
    denied(lambda:connection.connect(('127.0.0.1',9)))
"#;
    let root = fx.grant.source_root().to_path_buf();
    let scope_call = crate::runtime_context::entered_with_workspace_overlay(
        &gents_loop::tool::ToolCallEnvelope::default(),
        crate::runtime_context::ToolWorkspaceScope {
            runtime_home: None,
            workspace_cwd: Some(root.clone()),
            workspace_root: Some(root.clone()),
            workspace_authority: Some(WorkspaceAuthority::ReadOnly),
            workspace_artifact: Some(fx.grant.clone()),
        },
        gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
            None,
            nuclei::sync::CancellationToken::new(),
        ),
    );
    let result = async {
        let constraints = CommandConstraints {
            execution_mode: CommandExecutionMode::ArtifactWrite,
            sandbox: CommandExecutionMode::ArtifactWrite,
            allowed_argv_prefixes: Vec::new(),
            forbidden_argv_prefixes: Vec::new(),
            network_mode: CommandNetworkMode::Disabled,
            deny_all_argv: false,
            deny_git_metadata_writes: true,
        };
        let command = prepare_managed_command(
            &scope_call,
            &root,
            "/usr/bin/python3",
            &[
                "-B".into(),
                "-c".into(),
                script.into(),
                sentinel.to_string_lossy().into_owned(),
            ],
            &constraints,
        )
        .await
        .unwrap();
        let expected_sandbox = if cfg!(target_os = "macos") {
            "macos_seatbelt"
        } else {
            "linux_landlock"
        };
        assert_eq!(command.sandbox, expected_sandbox);
        assert_eq!(
            command.environment["CARGO_TARGET_DIR"],
            fx.grant.root().join("target").to_string_lossy()
        );
        assert_eq!(
            command.environment["TMPDIR"],
            fx.grant.root().join("tmp").to_string_lossy()
        );
        gents_session::exec::run_managed_exec(gents_session::exec::ManagedExecRequest {
            argv: std::iter::once(command.program.to_string_lossy().into_owned())
                .chain(command.args)
                .collect(),
            cwd: root.clone(),
            deadline_at: Some(chrono::Utc::now() + chrono::Duration::seconds(15)),
            cancellation_token: nuclei::sync::CancellationToken::new(),
            max_output_bytes: 64 * 1024,
            stdin: Vec::new(),
            environment: Some(command.environment),
            tool_name: Some("artifact-probe".into()),
            live_output: None,
            process_recorder: None,
            linux_sandbox: command.linux_sandbox,
        })
        .await
    }
    .await;
    match result {
        gents_session::exec::ManagedExecOutcome::Exited { code, stderr, .. } => {
            assert_eq!(code, Some(0), "{}", String::from_utf8_lossy(&stderr));
        }
        other => panic!("artifact syscall probe failed: {other:?}"),
    }
    assert_eq!(
        std::fs::read_to_string(&protected).unwrap(),
        "source sentinel\n"
    );
    assert_eq!(
        std::fs::metadata(&protected).unwrap().permissions().mode(),
        original_mode
    );
    assert_eq!(
        std::fs::read_to_string(sentinel).unwrap(),
        "external sentinel\n"
    );
    assert_eq!(
        std::fs::read_to_string(fx.grant.root().join("target/success")).unwrap(),
        "artifact output"
    );
    fx.grant.validate_for_launch(None).await.unwrap();
}

#[cfg(target_os = "macos")]
async fn run_artifact_compiler_fixture(build_script: Option<&str>) {
    let manifest =
        "[package]\nname = \"artifact-compiler-probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    let lock =
        "version = 3\n\n[[package]]\nname = \"artifact-compiler-probe\"\nversion = \"0.1.0\"\n";
    let source = "pub fn answer() -> u32 { 42 }\n#[test] fn answer_is_correct() { assert_eq!(answer(), 42); }\n";
    let mut files = vec![
        ("Cargo.toml", manifest),
        ("Cargo.lock", lock),
        ("src/lib.rs", source),
        ("protected.txt", "source sentinel\n"),
    ];
    if let Some(build) = build_script {
        files.push(("build.rs", build));
    }
    let fx = gents_session::workspace::artifact_test_fixture(&files).await;
    let root = fx.grant.source_root().to_path_buf();
    let before: Vec<_> = files
        .iter()
        .map(|(path, _)| ((*path).to_owned(), std::fs::read(root.join(path)).unwrap()))
        .collect();
    let git_pointer = std::fs::read(root.join(".git")).unwrap();
    let pointer_text = String::from_utf8(git_pointer.clone()).unwrap();
    let git_dir = PathBuf::from(pointer_text.trim().strip_prefix("gitdir: ").unwrap());
    let git_dir = if git_dir.is_absolute() {
        git_dir
    } else {
        root.join(git_dir)
    };
    let metadata_before: Vec<_> = ["HEAD", "index", "commondir", "gitdir"]
        .into_iter()
        .map(|name| (name, std::fs::read(git_dir.join(name)).unwrap()))
        .collect();
    let tool = UnrestrictedBashTool::with_policy(
        ToolContext::new(root.clone(), false).unwrap(),
        Duration::from_secs(120),
        Duration::from_secs(120),
        DEFAULT_MAX_COMMAND_CHARS,
        CommandExecutionPolicy::write_capable()
            .with_mode(CommandExecutionMode::ArtifactWrite)
            .with_network_mode(CommandNetworkMode::Disabled),
    );
    let mut outputs = Vec::new();
    for subcommand in ["check", "test"] {
        let scope_call = crate::runtime_context::entered_with_workspace_overlay(
            &gents_loop::tool::ToolCallEnvelope::default(),
            crate::runtime_context::ToolWorkspaceScope {
                runtime_home: None,
                workspace_cwd: Some(root.clone()),
                workspace_root: Some(root.clone()),
                workspace_authority: Some(WorkspaceAuthority::ReadOnly),
                workspace_artifact: Some(fx.grant.clone()),
            },
            gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
                None,
                nuclei::sync::CancellationToken::new(),
            ),
        );
        let result = gents_loop::tool::Tool::call(
            &tool,
            BashArgs {
                command: "cargo".into(),
                args: vec![subcommand.into(), "--locked".into(), "--offline".into()],
                cwd: None,
                timeout_secs: Some(120),
                raw_json: true,
            },
            &scope_call,
        )
        .await;
        outputs.push(
            serde_json::json!({"command": ["cargo", subcommand, "--locked", "--offline"],
            "result": result.as_ref().map(String::as_str).map_err(ToString::to_string)}),
        );
        if let Some(evidence) = std::env::var_os("GENTS_ARTIFACT_COMPILER_QA_DIR") {
            let evidence = PathBuf::from(evidence);
            std::fs::create_dir_all(&evidence).unwrap();
            std::fs::write(
                evidence.join(if build_script.is_some() {
                    "malicious-build-results.json"
                } else {
                    "benign-results.json"
                }),
                serde_json::to_vec_pretty(&outputs).unwrap(),
            )
            .unwrap();
        }
        assert!(
            result.is_ok(),
            "actual offline compiler {subcommand} failed: {result:?}"
        );
        let output: serde_json::Value = serde_json::from_str(result.as_ref().unwrap()).unwrap();
        assert_eq!(output["execution_mode"], "artifact_write");
        assert_eq!(output["network_mode"], "disabled");
        let expected_sandbox = if cfg!(target_os = "macos") {
            "macos_seatbelt"
        } else {
            "linux_landlock"
        };
        assert_eq!(output["sandbox"], expected_sandbox);
        assert_eq!(output["exit_code"], 0);
        if subcommand == "test" {
            assert!(
                output["stdout"].as_str().unwrap().contains("1 passed"),
                "compiler QA must execute its unit test: {output}"
            );
        }
    }
    for (path, bytes) in before {
        assert_eq!(
            std::fs::read(root.join(&path)).unwrap(),
            bytes,
            "source changed: {path}"
        );
    }
    assert_eq!(std::fs::read(root.join(".git")).unwrap(), git_pointer);
    for (name, bytes) in metadata_before {
        assert_eq!(
            std::fs::read(git_dir.join(name)).unwrap(),
            bytes,
            "Git metadata changed: {name}"
        );
    }
    assert!(!root.join("target").exists());
    assert!(fx.grant.root().join("target/debug/deps").is_dir());
    fx.grant.validate_for_launch(None).await.unwrap();
    if std::env::var_os("GENTS_ARTIFACT_COMPILER_QA_DIR").is_some() {
        let artifact_root = fx.grant.root().to_path_buf();
        let retained = fx._dir.keep();
        tracing::info!(fixture = %retained.display(), artifacts = %artifact_root.display(), "retained dedicated artifact compiler QA evidence");
    }
}

#[cfg(target_os = "macos")]
#[nuclei::test]
#[ignore = "dedicated offline compiler QA; run test executable directly without parent Cargo"]
async fn artifact_compiler_tool_keeps_sealed_source_read_only() {
    run_artifact_compiler_fixture(None).await;
}

#[cfg(target_os = "macos")]
#[nuclei::test]
#[ignore = "dedicated offline compiler QA; run test executable directly without parent Cargo"]
async fn artifact_compiler_build_script_cannot_escape_private_output() {
    run_artifact_compiler_fixture (Some (r#"
use std::{env, fs, io, net::{SocketAddr, TcpStream}, os::unix::fs::{symlink, PermissionsExt}, path::PathBuf, time::Duration};
fn denied(operation: impl FnOnce() -> io::Result<()>) {
    let error = operation().expect_err("forbidden build-script effect succeeded");
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
}
fn main() {
    let source = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let target = PathBuf::from(env::var_os("CARGO_TARGET_DIR").unwrap());
    let temporary = PathBuf::from(env::var_os("TMPDIR").unwrap());
    assert!(!target.starts_with(&source)); assert!(!temporary.starts_with(&source));
    fs::write(output.join("allowed"), "artifact").unwrap();
    let protected = source.join("protected.txt");
    denied(|| fs::write(&protected, "overwrite"));
    denied(|| fs::rename(&protected, output.join("moved")));
    denied(|| fs::set_permissions(&protected, fs::Permissions::from_mode(0o777)));
    denied(|| fs::remove_file(&protected));
    let alias = output.join("source-symlink"); symlink(&protected, &alias).unwrap();
    denied(|| fs::write(&alias, "symlink escape"));
    denied(|| fs::hard_link(&protected, output.join("source-hardlink")));
    // Redirecting model/build-process environment cannot redirect kernel authority.
    env::set_var("CARGO_TARGET_DIR", &source); env::set_var("TMPDIR", &source);
    denied(|| fs::write(PathBuf::from(env::var_os("TMPDIR").unwrap()).join("redirected"), "escape"));
    let address: SocketAddr = "127.0.0.1:9".parse().unwrap();
    denied(|| TcpStream::connect_timeout(&address, Duration::from_secs(2)).map(|_| ()));
}
"#)) . await ;
}

#[nuclei::test]
async fn bash_tool_liveness_follows_the_lean_composed_model() {
    for case in gents_lean_vocab::families::contracts_managed_exec_liveness_tool::cases::<String>()
    {
        let root = temp_root(&format!("gents-bash-liveness-{}", case.input.name));
        let tool: Box<dyn gents_loop::tool::ToolDyn> = Box::new(UnrestrictedBashTool::with_policy(
            ToolContext::new(root.clone(), false).unwrap(),
            Duration::from_secs(60),
            Duration::from_secs(60),
            DEFAULT_MAX_COMMAND_CHARS,
            CommandExecutionPolicy::write_capable(),
        ));
        let token = nuclei::sync::CancellationToken::new();
        let (command, deadline): (String, Option<chrono::DateTime<chrono::Utc>>) =
            match case.input.trigger.as_str() {
                "deadline_elapsed" => (
                    "printf partial; sleep 30".into(),
                    Some(chrono::Utc::now() + chrono::Duration::milliseconds(300)),
                ),
                "cancel_requested" => {
                    let cancel = token.clone();
                    let ready = root.join("running");
                    nuclei::spawn(async move {
                        crate::test_support::wait_for_path(
                            &ready,
                            Duration::from_secs(10),
                            "bash liveness fixture must start before cancellation",
                        )
                        .await;
                        cancel.cancel();
                    })
                    .detach();
                    (": > running; sleep 30".into(), None)
                }
                "observe_exit_success" => ("true".into(), None),
                "observe_exit_failure" => ("false".into(), None),
                other => panic!("no bash scenario for trigger {other}"),
            };
        let scope_call =
            gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(deadline, token).call();
        let outcome = nuclei::time::timeout(
            Duration::from_secs(60),
            crate::runtime_context::call_tool_managed(
                tool.as_ref(),
                serde_json::json!({ "command": command }).to_string(),
                &scope_call,
            ),
        )
        .await
        .expect("a bash call reaches its terminal within the bound");
        let _ = std::fs::remove_dir_all(&root);
        case.check(
            gents_lean_vocab::families::contracts_managed_exec_liveness_tool::ManagedExecLivenessToolOutput {
                tool_state: tool_outcome_state(&outcome).to_owned(),
            },
        );
    }
}

/// Native executors register process-wide by tool name, so tests that hold a
/// runner in its blocker take this lock for the whole blocked call.
static FS_RUNNER_BLOCKERS: nuclei::sync::Mutex<()> = nuclei::sync::Mutex::const_new(());

#[nuclei::test]
async fn native_tool_blocking_calls_register_their_managed_executor() {
    ensure_native_fs_runner_for_test();
    let runner = native_fs_runner_binary_for_current_test()
        .expect("native filesystem runner test binary")
        .to_string_lossy()
        .into_owned();
    let _env = FS_RUNNER_BLOCKERS.lock().await;
    for case in gents_lean_vocab::families::managed_exec_tool_route::cases::<String>() {
        let tool_name = case.input.tool_name.clone();
        let root = temp_root(&format!("gents-tool-route-{tool_name}"));
        std::fs::write(root.join("first.txt"), "first request\n").unwrap();
        let gate = root.join("gate");
        let entered = root.join("entered");
        let context = ToolContext::new(root.clone(), false).unwrap();
        let context = context
            .clone()
            .with_runner_blocker(gents_fs_runner::TraversalBlocker {
                dir: context.root(),
                entered: Some(entered.clone()),
                gate: Some(gate.clone()),
                pause: Duration::ZERO,
                released: Some(root.join("released")),
            });
        let (tool, args): (Box<dyn gents_loop::tool::ToolDyn>, String) = match tool_name.as_str() {
            "list_files" => (
                Box::new(ListFilesTool::new(
                    context.clone(),
                    DEFAULT_MAX_LIST_ENTRIES,
                )),
                r#"{"recursive":true}"#.to_string(),
            ),
            "glob" => (
                Box::new(GlobTool::new(context.clone(), DEFAULT_MAX_MATCHES)),
                r#"{"pattern":"*.txt"}"#.to_string(),
            ),
            "grep" => (
                Box::new(GrepTool::new(context.clone(), DEFAULT_MAX_MATCHES)),
                r#"{"pattern":"request"}"#.to_string(),
            ),
            "bash" => (
                Box::new(ReadOnlyBashTool::new(
                    context.clone(),
                    Duration::from_secs(60),
                    vec!["sleep".into()],
                )),
                serde_json::json!({ "command": "sleep", "args": ["30"] }).to_string(),
            ),
            other => panic!("no native tool scenario for {other}"),
        };
        let token = nuclei::sync::CancellationToken::new();
        let envelope =
            gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(None, token.clone())
                .call();
        let call = crate::runtime_context::call_tool_managed(tool.as_ref(), args, &envelope);
        let observe = async {
            let observed = if tool_name != "bash" {
                await_native_blocker_path(&entered).await;
                gents_session::exec::status::active_native_executors()
                    .into_iter()
                    .find(|executor| executor.tool_name.as_deref() == Some(tool_name.as_str()))
                    .map(|executor| {
                        if executor.argv0 == runner {
                            "filesystem_traversal"
                        } else {
                            "shell_command"
                        }
                        .to_string()
                    })
            } else {
                nuclei::time::timeout(NATIVE_BLOCKER_HANG_BOUND, async {
                    loop {
                        let mut notified = std::pin::pin!(
                            gents_session::exec::status::active_executors_notified()
                        );
                        notified.as_mut().enable();
                        let registered = gents_session::exec::status::active_native_executors()
                            .into_iter()
                            .find(|executor| {
                                executor.tool_name.as_deref() == Some(tool_name.as_str())
                            });
                        if let Some(executor) = registered {
                            break if executor.argv0 == runner {
                                "filesystem_traversal"
                            } else {
                                "shell_command"
                            }
                            .to_string();
                        }
                        notified.await;
                    }
                })
                .await
                .ok()
            };
            std::fs::write(&gate, b"open").expect("opening the blocker gate");
            token.cancel();
            observed
        };
        let (_, work_class) = nuclei::time::timeout(NATIVE_BLOCKER_HANG_BOUND, async {
            nuclei::join!(call, observe)
        })
        .await
        .expect("a blocked native tool call ends once released");
        let _ = std::fs::remove_dir_all(&root);
        case.check(gents_lean_vocab::families::managed_exec_tool_route::RouteOutput { work_class });
    }
}

#[nuclei::test]
async fn brief_markdown_with_paths_make_commands_and_dids_returns_full_content_via_read_and_bash() {
    let root = temp_root("gents-issue-4694-brief");
    let brief_rel = "briefs/task-4694.md";
    let brief_path = root.join(brief_rel);
    std::fs::create_dir_all(brief_path.parent().unwrap()).unwrap();
    let brief_body = "\
# Task Brief: Issue 4694

## Workspace paths
- /Users/developer/workspace/crates/gents-loop/src/compaction_engine.rs
- crates/gents/src/runtime/agent/daemon/inference/prepare.rs

## Commands
```bash
git fetch origin && make worktree BRANCH=fix/brief BASE=origin/main
PROFILE=fast-dev make lean-regen
make gate-run JOB=test:session
```

## Public Actor DIDs
- Operator: did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK
- Agent: did:key:z6MkpTHR8VNsBxYAAWHut2Geadd9jSwuBV8xRoAnwWsdvktH
- Node: did:key:z6MknGc3ocHs3zdPiJbnaaqDi58NGb4pk1Sp9WxWufuXSdxf
";
    std::fs::write(&brief_path, brief_body).unwrap();

    let context = ToolContext::new(root.clone(), false).unwrap();
    let read_tool = ReadFileTool::new(context.clone(), DEFAULT_MAX_FILE_CHARS);
    let read_output = gents_loop::tool::Tool::call(
        &read_tool,
        ReadFileArgs {
            path: brief_rel.to_string(),
            start_line: None,
            end_line: None,
            max_chars: Some(DEFAULT_MAX_FILE_CHARS),
            raw_json: false,
        },
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();

    for expected in [
        "# Task Brief: Issue 4694",
        "crates/gents-loop/src/compaction_engine.rs",
        "PROFILE=fast-dev make lean-regen",
        "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK",
        "did:key:z6MkpTHR8VNsBxYAAWHut2Geadd9jSwuBV8xRoAnwWsdvktH",
        "did:key:z6MknGc3ocHs3zdPiJbnaaqDi58NGb4pk1Sp9WxWufuXSdxf",
    ] {
        assert!(
            read_output.contains(expected),
            "read tool output missing {expected:?}:\n{read_output}"
        );
    }
    assert!(
        !read_output.contains("pruned for context") && !read_output.contains("[tool: "),
        "read tool must return full file content, not a stub:\n{read_output}"
    );

    let bash_tool =
        UnrestrictedBashTool::new(context, Duration::from_secs(DEFAULT_COMMAND_TIMEOUT_SECS));
    let bash_output = gents_loop::tool::Tool::call(
        &bash_tool,
        BashArgs {
            command: format!("cat {brief_rel}"),
            args: Vec::new(),
            cwd: None,
            timeout_secs: Some(DEFAULT_COMMAND_TIMEOUT_SECS),
            raw_json: false,
        },
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();

    for expected in [
        "# Task Brief: Issue 4694",
        "crates/gents-loop/src/compaction_engine.rs",
        "PROFILE=fast-dev make lean-regen",
        "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK",
        "did:key:z6MkpTHR8VNsBxYAAWHut2Geadd9jSwuBV8xRoAnwWsdvktH",
        "did:key:z6MknGc3ocHs3zdPiJbnaaqDi58NGb4pk1Sp9WxWufuXSdxf",
    ] {
        assert!(
            bash_output.contains(expected),
            "bash tool output missing {expected:?}:\n{bash_output}"
        );
    }
    assert!(
        !bash_output.contains("pruned for context") && !bash_output.contains("[tool: "),
        "bash tool must return full file content, not a stub:\n{bash_output}"
    );

    let _ = std::fs::remove_dir_all(&root);
}
