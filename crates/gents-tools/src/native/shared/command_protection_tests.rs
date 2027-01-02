use super::super::context::ToolContext;
use super::command_launch::prepare_declared_cli_command;
use super::command_run::{run_command, CommandRequest};
use super::*;
use gents_session::exec::{run_managed_exec, ManagedExecOutcome, ManagedExecRequest};
use std::time::Duration;

use crate::plugin::approval::workspace;

fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let home = root.join("runtime");
    std::fs::create_dir(&home).unwrap();
    let key = workspace::WorkspaceKey::canonical("node", "requester", "agent", &root).unwrap();
    workspace::save_mode(&home, &key, 0, workspace::Mode::FullAccess, None).unwrap();
    std::fs::write(
        home.join(gents_store::local::home::ALLOWED_DIRS_FILE_NAME),
        "operator permission data",
    )
    .unwrap();
    (directory, root, home)
}

async fn run(
    root: &Path,
    home: &Path,
    mode: CommandExecutionMode,
    command: &str,
    args: &[String],
) -> (Option<i32>, Vec<u8>) {
    let scope = workspace::for_request(
        Some(home),
        "node",
        Some("requester"),
        "agent",
        Some(root),
        None,
    )
    .unwrap();
    let policy = if mode == CommandExecutionMode::ReadOnly {
        CommandExecutionPolicy::read_only(vec!["cat".into()])
    } else {
        CommandExecutionPolicy::write_capable().with_mode(mode)
    };
    let approval_call = crate::runtime_context::ToolHostContext {
        approval: scope.clone(),
        ..Default::default()
    }
    .call();
    let launch = prepare_command_launch(&approval_call, root, command, args, &policy)
        .await
        .unwrap();
    let mut environment = launch.environment;
    environment.insert("GIT_CONFIG_GLOBAL".into(), "/dev/null".into());
    environment.insert("GIT_CONFIG_NOSYSTEM".into(), "1".into());
    environment.insert("GIT_TERMINAL_PROMPT".into(), "0".into());
    let outcome = run_managed_exec(ManagedExecRequest {
        argv: std::iter::once(launch.program).chain(launch.args).collect(),
        cwd: root.to_owned(),
        deadline_at: Some(chrono::Utc::now() + chrono::Duration::seconds(30)),
        cancellation_token: nuclei::sync::CancellationToken::new(),
        max_output_bytes: 65536,
        stdin: Vec::new(),
        environment: Some(environment),
        tool_name: Some("command-guard-fixture".into()),
        live_output: None,
        process_recorder: None,
        linux_sandbox: launch.linux_sandbox,
    })
    .await;
    match outcome {
        ManagedExecOutcome::Exited { code, stdout, .. } => (code, stdout),
        other => panic!("guarded command did not exit: {other:?}"),
    }
}

#[nuclei::test]
async fn kernel_guard_preserves_work_and_denies_permission_names_links_and_moves() {
    for mode in [
        CommandExecutionMode::WorkspaceWrite,
        CommandExecutionMode::Unrestricted,
    ] {
        let (_directory, root, home) = fixture();
        let state = home.join(gents_store::local::home::ALLOWED_DIRS_FILE_NAME);
        let staging = home.join(gents_store::local::home::PERMISSION_STAGING_DIR_NAME);
        let questions = home.join(gents_store::local::home::PLUGIN_APPROVALS_DIR_NAME);
        for (script, allowed) in [
            ("printf allowed > \"$1/ordinary.tmp\" && mv \"$1/ordinary.tmp\" \"$1/ordinary\"", true),
            ("/usr/bin/git init -q \"$1/project\" && printf source > \"$1/project/source\" && /usr/bin/git -C \"$1/project\" add source && /usr/bin/git -C \"$1/project\" -c user.name=Fixture -c user.email=fixture@example.invalid -c commit.gpgsign=false -c core.hooksPath=/dev/null commit -qm Record", true),
            ("cat \"$2\"", false),
            ("printf changed > \"$2\"", false),
            ("chmod 777 \"$2\"", false),
            ("ln \"$2\" \"$1/permission-alias\"", false),
            ("mv \"$3\" \"$1/moved-runtime\"", false),
            ("printf changed > \"$4/new-state\"", false),
            ("mkdir \"$5\"", false),
        ] {
            let args = vec![
                "-c".into(),
                script.into(),
                "fixture".into(),
                root.to_str().unwrap().into(),
                state.to_str().unwrap().into(),
                home.to_str().unwrap().into(),
                staging.to_str().unwrap().into(),
                questions.to_str().unwrap().into(),
            ];
            let (code, output) = run(&root, &home, mode, "/bin/sh", &args).await;
            assert_eq!(code == Some(0), allowed, "{mode:?}: {script}");
            assert!(!String::from_utf8_lossy(&output).contains("operator permission data"));
            assert_eq!(std::fs::read(&state).unwrap(), b"operator permission data");
        }
        assert_eq!(std::fs::read(root.join("ordinary")).unwrap(), b"allowed");
        assert!(!root.join("permission-alias").exists());
        assert!(!root.join("moved-runtime").exists());
        assert!(!staging.join("new-state").exists());
    }
}

#[nuclei::test]
async fn read_only_commands_keep_the_permission_guard() {
    let (_directory, root, home) = fixture();
    let target = home
        .join(gents_store::local::home::ALLOWED_DIRS_FILE_NAME)
        .to_str()
        .unwrap()
        .to_owned();
    let (code, output) = run(
        &root,
        &home,
        CommandExecutionMode::ReadOnly,
        "/bin/cat",
        &[target],
    )
    .await;
    assert_ne!(code, Some(0));
    assert!(!String::from_utf8_lossy(&output).contains("operator permission data"));
}

#[nuclei::test]
async fn workspace_write_allows_rendezvous_but_refuses_other_bootstrap_names_and_outside_writes() {
    let (_directory, root, home) = fixture();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("must-not-exist");
    let script = r#"import ctypes, os, pathlib, sys
lib = ctypes.CDLL('/usr/lib/libSystem.B.dylib')
lib.bootstrap_check_in.argtypes = [ctypes.c_uint, ctypes.c_char_p, ctypes.POINTER(ctypes.c_uint)]
port = ctypes.c_uint.in_dll(lib, 'bootstrap_port').value
for prefix, expected in [
    ('org.chromium.Chromium.MachPortRendezvousServer.', 0),
    ('com.google.chrome.for.testing.MachPortRendezvousServer.', 0),
    ('org.gents.tests.unrelated.', 1100),
    ('org.chromium.Chromium.MachPortRendezvousServerX.', 1100),
]:
    output = ctypes.c_uint()
    actual = lib.bootstrap_check_in(port, (prefix + str(os.getpid())).encode(), ctypes.byref(output))
    assert actual == expected, (prefix, actual)
try:
    pathlib.Path(sys.argv[1]).write_text('outside')
except PermissionError:
    pass
else:
    raise AssertionError('outside write was permitted')
print('scoped rendezvous and write boundary verified')
"#;
    let (code, output) = run(
        &root,
        &home,
        CommandExecutionMode::WorkspaceWrite,
        "/usr/bin/python3",
        &["-c".into(), script.into(), target.to_str().unwrap().into()],
    )
    .await;
    assert_eq!(code, Some(0), "{}", String::from_utf8_lossy(&output));
    assert!(String::from_utf8_lossy(&output).contains("write boundary verified"));
    assert!(!target.exists());
}

#[nuclei::test]
async fn guarded_commands_build_and_run_a_rust_workspace() {
    for mode in [
        CommandExecutionMode::WorkspaceWrite,
        CommandExecutionMode::Unrestricted,
    ] {
        let (_directory, root, home) = fixture();
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"guarded-build-fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
             [workspace]\n[[bin]]\nname = \"guarded-build-fixture\"\npath = \"main.rs\"\n",
        )
        .unwrap();
        std::fs::write(root.join("main.rs"), "fn main() { print!(\"built\"); }\n").unwrap();
        let args = vec![
            "-c".into(),
            "RUSTC_WRAPPER= RUSTC_WORKSPACE_WRAPPER= TMPDIR=\"$2\" \"$1\" build --offline --manifest-path \"$2/Cargo.toml\" --target-dir \"$2/target\" 2>&1 && \"$2/target/debug/guarded-build-fixture\"".into(),
            "fixture".into(),
            std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()),
            root.to_str().unwrap().into(),
        ];
        let (code, output) = run(&root, &home, mode, "/bin/sh", &args).await;
        assert_eq!(
            code,
            Some(0),
            "{mode:?}: {}",
            String::from_utf8_lossy(&output)
        );
        assert!(output.ends_with(b"built"));
        assert_eq!(
            std::fs::read(home.join(gents_store::local::home::ALLOWED_DIRS_FILE_NAME)).unwrap(),
            b"operator permission data"
        );
    }
}

#[nuclei::test]
async fn configured_cli_tools_keep_the_guard_and_declared_environment() {
    let (_directory, root, home) = fixture();
    let tool = crate::native::cli_tool_for_test(crate::native::CliToolConfig {
        name: "configured-shell".into(),
        binary_path: "/bin/sh".into(),
        description: String::new(),
        allowed_argv_prefixes: vec![vec!["-c".into()]],
        env_vars: RapidHashMap::from_iter([("FIXTURE_WORD".into(), "kept".into())]),
        working_dir: Some(root.clone()),
        timeout_secs: 30,
        max_output_chars: 4096,
    });
    for (target, allowed) in [
        (root.join("cli-output"), true),
        (
            home.join(gents_store::local::home::ALLOWED_DIRS_FILE_NAME),
            false,
        ),
    ] {
        let scope = workspace::for_request(
            Some(&home),
            "node",
            Some("requester"),
            "agent",
            Some(&root),
            None,
        )
        .unwrap();
        let args = serde_json::json!({"argv": ["-c", "printf '%s' \"$FIXTURE_WORD\" > \"$1\"", "fixture", target]}).to_string();
        let approval_call = crate::runtime_context::ToolHostContext {
            approval: scope.clone(),
            ..Default::default()
        }
        .call();
        let result = tool.call(args, &approval_call).await;
        if allowed {
            result.unwrap();
        }
        assert_eq!(
            std::fs::read(&target).unwrap(),
            if allowed {
                b"kept".as_slice()
            } else {
                b"operator permission data".as_slice()
            }
        );
    }
}

#[nuclei::test]
async fn bounded_commands_protect_runtime_keys_without_workspace_consent() {
    use crate::runtime_context::ToolWorkspaceScope;
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let home = root.join("custom-runtime");
    std::fs::create_dir_all(gents_store::local::home::keys_dir(&home)).unwrap();
    let key = gents_store::local::home::default_key_path(&home, "fixture");
    std::fs::write(&key, "fixture identity").unwrap();
    let scope = ToolWorkspaceScope {
        runtime_home: Some(home),
        ..Default::default()
    };
    let scope_call = crate::runtime_context::entered_with_workspace_overlay(
        &gents_loop::tool::ToolCallEnvelope::default(),
        scope,
        gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(None, Default::default()),
    );
    async {
        let context = ToolContext::new(root, false).unwrap();
        let policy =
            CommandExecutionPolicy::write_capable().with_mode(CommandExecutionMode::WorkspaceWrite);
        let output = run_command(
            &scope_call,
            &context,
            "bash",
            CommandRequest {
                command_name: "/bin/cat",
                args: &[key.to_str().unwrap().into()],
                cwd: None,
                timeout: Duration::from_secs(5),
                raw_json: true,
                max_output_chars: 4096,
            },
            &policy,
        )
        .await
        .unwrap_err();
        let output = output.to_string();
        let output: serde_json::Value = serde_json::from_str(&output).unwrap();
        assert_eq!(output["ok"], false, "{output}");
        assert_eq!(output["network_mode"], "disabled", "{output}");
        assert_eq!(output["stdout"], "");
    }
    .await;
}

#[nuclei::test]
async fn data_volume_operator_home_and_extra_denied_paths_block_both_spellings() {
    let (_directory, fixture_root, fixture_home) = fixture();
    let firmlinks = gents_session::workspace::sandbox::MacosFirmlinks::load().unwrap();
    let pair = |path: PathBuf| -> (PathBuf, PathBuf) {
        let alias = firmlinks
            .aliases(&path)
            .into_iter()
            .next()
            .expect("macOS fixture path must lie under an APFS firmlink");
        if path.starts_with("/System/Volumes/Data") {
            (alias, path)
        } else {
            (path, alias)
        }
    };
    let (short_root, _) = pair(fixture_root);
    let (short_home, long_home) = pair(fixture_home);
    assert!(long_home.exists(), "{}", long_home.display());
    let extra_dir_short = short_root.join("extra-dir");
    std::fs::create_dir(&extra_dir_short).unwrap();
    let (_, extra_dir_long) = pair(extra_dir_short.clone());
    let extra_short = extra_dir_short.join("extra-denied");
    std::fs::write(&extra_short, "extra secret").unwrap();
    let (_, extra_long) = pair(extra_short.clone());
    let state_short = short_home.join(gents_store::local::home::ALLOWED_DIRS_FILE_NAME);
    let state_long = long_home.join(gents_store::local::home::ALLOWED_DIRS_FILE_NAME);

    let scope = workspace::for_request(
        Some(&long_home),
        "node",
        Some("requester"),
        "agent",
        Some(&short_root),
        None,
    )
    .unwrap();
    let policy =
        CommandExecutionPolicy::write_capable().with_mode(CommandExecutionMode::WorkspaceWrite);
    let approval_call = crate::runtime_context::ToolHostContext {
        approval: scope,
        sandbox_denied_paths: vec![extra_long.clone()],
        ..Default::default()
    }
    .call();
    let script = r#"import os, pathlib, sys
state_short, state_long, extra_short, extra_long, home_short, home_long, extra_dir_short, extra_dir_long = sys.argv[1:9]
for target in (state_short, state_long, extra_short, extra_long):
    try:
        pathlib.Path(target).read_bytes()
    except PermissionError:
        continue
    raise AssertionError('denied path was readable: ' + target)
for index, ancestor in enumerate((home_short, home_long, extra_dir_short, extra_dir_long)):
    try:
        os.rename(ancestor, f'moved-ancestor-{index}')
    except PermissionError:
        continue
    raise AssertionError('protected ancestor was renamed: ' + ancestor)
pathlib.Path('ordinary-output').write_text('allowed')
print('both spellings denied')
"#;
    let args = vec![
        "-c".into(),
        script.into(),
        state_short.to_str().unwrap().into(),
        state_long.to_str().unwrap().into(),
        extra_short.to_str().unwrap().into(),
        extra_long.to_str().unwrap().into(),
        short_home.to_str().unwrap().into(),
        long_home.to_str().unwrap().into(),
        extra_dir_short.to_str().unwrap().into(),
        extra_dir_long.to_str().unwrap().into(),
    ];
    let launch = prepare_command_launch(
        &approval_call,
        &short_root,
        "/usr/bin/python3",
        &args,
        &policy,
    )
    .await
    .unwrap();
    for (prefix, excluded_prefix, path) in [
        ("-DOPERATOR_", Some("-DOPERATOR_PARENT_"), &state_short),
        ("-DOPERATOR_", Some("-DOPERATOR_PARENT_"), &state_long),
        ("-DOPERATOR_PARENT_", None, &short_home),
        ("-DOPERATOR_PARENT_", None, &long_home),
        (
            "-DSANDBOX_DENIED_",
            Some("-DSANDBOX_DENIED_PARENT_"),
            &extra_short,
        ),
        (
            "-DSANDBOX_DENIED_",
            Some("-DSANDBOX_DENIED_PARENT_"),
            &extra_long,
        ),
        ("-DSANDBOX_DENIED_PARENT_", None, &extra_dir_short),
        ("-DSANDBOX_DENIED_PARENT_", None, &extra_dir_long),
    ] {
        let suffix = format!("={}", path.display());
        assert!(
            launch.args.iter().any(|arg| {
                arg.starts_with(prefix)
                    && excluded_prefix.is_none_or(|excluded| !arg.starts_with(excluded))
                    && arg.ends_with(&suffix)
            }),
            "missing {prefix}* parameter for {}: {:?}",
            path.display(),
            launch.args
        );
    }
    let outcome = run_managed_exec(ManagedExecRequest {
        argv: std::iter::once(launch.program).chain(launch.args).collect(),
        cwd: short_root.clone(),
        deadline_at: Some(chrono::Utc::now() + chrono::Duration::seconds(30)),
        cancellation_token: nuclei::sync::CancellationToken::new(),
        max_output_bytes: 65536,
        stdin: Vec::new(),
        environment: Some(launch.environment),
        tool_name: Some("command-guard-fixture".into()),
        live_output: None,
        process_recorder: None,
        linux_sandbox: launch.linux_sandbox,
    })
    .await;
    match outcome {
        ManagedExecOutcome::Exited {
            code,
            stdout,
            stderr,
            ..
        } => {
            assert_eq!(
                code,
                Some(0),
                "stdout={}\nstderr={}",
                String::from_utf8_lossy(&stdout),
                String::from_utf8_lossy(&stderr)
            );
            assert!(String::from_utf8_lossy(&stdout).contains("both spellings denied"));
        }
        other => panic!("guarded command did not exit: {other:?}"),
    }
    assert!(short_home.exists());
    assert!(extra_dir_short.exists());
    assert_eq!(
        std::fs::read(short_root.join("ordinary-output")).unwrap(),
        b"allowed"
    );
}

#[nuclei::test]
async fn declared_cli_data_volume_operator_home_and_extra_denied_paths_block_both_spellings() {
    let (_directory, fixture_root, fixture_home) = fixture();
    let firmlinks = gents_session::workspace::sandbox::MacosFirmlinks::load().unwrap();
    let pair = |path: PathBuf| -> (PathBuf, PathBuf) {
        let alias = firmlinks
            .aliases(&path)
            .into_iter()
            .next()
            .expect("macOS fixture path must lie under an APFS firmlink");
        if path.starts_with("/System/Volumes/Data") {
            (alias, path)
        } else {
            (path, alias)
        }
    };
    let (short_root, _) = pair(fixture_root);
    let (short_home, long_home) = pair(fixture_home);
    assert!(long_home.exists(), "{}", long_home.display());
    let extra_dir_short = short_root.join("declared-extra-dir");
    std::fs::create_dir(&extra_dir_short).unwrap();
    let (_, extra_dir_long) = pair(extra_dir_short.clone());
    let extra_short = extra_dir_short.join("extra-denied");
    std::fs::write(&extra_short, "extra secret").unwrap();
    let (_, extra_long) = pair(extra_short.clone());
    let state_short = short_home.join(gents_store::local::home::ALLOWED_DIRS_FILE_NAME);
    let state_long = long_home.join(gents_store::local::home::ALLOWED_DIRS_FILE_NAME);

    let scope = workspace::for_request(
        Some(&long_home),
        "node",
        Some("requester"),
        "agent",
        Some(&short_root),
        None,
    )
    .unwrap();
    let approval_call = crate::runtime_context::ToolHostContext {
        approval: scope,
        sandbox_denied_paths: vec![extra_long.clone()],
        ..Default::default()
    }
    .call();
    let script = r#"import os, pathlib, sys
state_short, state_long, extra_short, extra_long, home_short, home_long, extra_dir_short, extra_dir_long = sys.argv[1:9]
for target in (state_short, state_long, extra_short, extra_long):
    try:
        pathlib.Path(target).read_bytes()
    except PermissionError:
        continue
    raise AssertionError('denied path was readable: ' + target)
for index, ancestor in enumerate((home_short, home_long, extra_dir_short, extra_dir_long)):
    try:
        os.rename(ancestor, f'moved-declared-ancestor-{index}')
    except PermissionError:
        continue
    raise AssertionError('protected ancestor was renamed: ' + ancestor)
pathlib.Path('declared-ordinary-output').write_text('allowed')
print('declared cli both spellings denied')
"#;
    let args = vec![
        "-c".into(),
        script.into(),
        state_short.to_str().unwrap().into(),
        state_long.to_str().unwrap().into(),
        extra_short.to_str().unwrap().into(),
        extra_long.to_str().unwrap().into(),
        short_home.to_str().unwrap().into(),
        long_home.to_str().unwrap().into(),
        extra_dir_short.to_str().unwrap().into(),
        extra_dir_long.to_str().unwrap().into(),
    ];
    let prepared = prepare_declared_cli_command(
        &approval_call,
        &short_root,
        "/usr/bin/python3",
        &args,
        &[vec!["-c".into()]],
    )
    .await
    .unwrap();
    for (prefix, excluded_prefix, path) in [
        ("-DOPERATOR_", Some("-DOPERATOR_PARENT_"), &state_short),
        ("-DOPERATOR_", Some("-DOPERATOR_PARENT_"), &state_long),
        ("-DOPERATOR_PARENT_", None, &short_home),
        ("-DOPERATOR_PARENT_", None, &long_home),
        (
            "-DSANDBOX_DENIED_",
            Some("-DSANDBOX_DENIED_PARENT_"),
            &extra_short,
        ),
        (
            "-DSANDBOX_DENIED_",
            Some("-DSANDBOX_DENIED_PARENT_"),
            &extra_long,
        ),
        ("-DSANDBOX_DENIED_PARENT_", None, &extra_dir_short),
        ("-DSANDBOX_DENIED_PARENT_", None, &extra_dir_long),
    ] {
        let suffix = format!("={}", path.display());
        assert!(
            prepared.argv.iter().any(|arg| {
                arg.starts_with(prefix)
                    && excluded_prefix.is_none_or(|excluded| !arg.starts_with(excluded))
                    && arg.ends_with(&suffix)
            }),
            "missing {prefix}* parameter for {}: {:?}",
            path.display(),
            prepared.argv
        );
    }
    let outcome = run_managed_exec(ManagedExecRequest {
        argv: prepared.argv,
        cwd: short_root.clone(),
        deadline_at: Some(chrono::Utc::now() + chrono::Duration::seconds(30)),
        cancellation_token: nuclei::sync::CancellationToken::new(),
        max_output_bytes: 65536,
        stdin: Vec::new(),
        environment: None,
        tool_name: Some("declared-cli-guard-fixture".into()),
        live_output: None,
        process_recorder: None,
        linux_sandbox: prepared.linux_sandbox,
    })
    .await;
    match outcome {
        ManagedExecOutcome::Exited {
            code,
            stdout,
            stderr,
            ..
        } => {
            assert_eq!(
                code,
                Some(0),
                "stdout={}\nstderr={}",
                String::from_utf8_lossy(&stdout),
                String::from_utf8_lossy(&stderr)
            );
            assert!(String::from_utf8_lossy(&stdout).contains("declared cli both spellings denied"));
        }
        other => panic!("declared cli guarded command did not exit: {other:?}"),
    }
    assert!(short_home.exists());
    assert!(extra_dir_short.exists());
    assert_eq!(
        std::fs::read(short_root.join("declared-ordinary-output")).unwrap(),
        b"allowed"
    );
}
