use super::super::context::ToolContext;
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

/// A workspace holding the runtime home `custom-runtime`, served under the name `served_as`
/// (a link to it where the names differ), and the call a command there runs under.
fn settings_workspace(
    served_as: &str,
) -> (
    tempfile::TempDir,
    PathBuf,
    gents_loop::tool::ToolCallEnvelope,
    ToolContext,
) {
    use crate::runtime_context::ToolWorkspaceScope;
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let home = root.join("custom-runtime");
    std::fs::create_dir(&home).unwrap();
    let served = root.join(served_as);
    if served != home {
        std::os::unix::fs::symlink(&home, &served).unwrap();
    }
    let scope = ToolWorkspaceScope {
        runtime_home: Some(served),
        ..Default::default()
    };
    let call = crate::runtime_context::entered_with_workspace_overlay(
        &gents_loop::tool::ToolCallEnvelope::default(),
        scope,
        gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(None, Default::default()),
    );
    let context = ToolContext::new(root.clone(), false).unwrap();
    (directory, root, call, context)
}

async fn bounded_sh(
    call: &gents_loop::tool::ToolCallEnvelope,
    context: &ToolContext,
    script: &str,
) -> bool {
    let policy =
        CommandExecutionPolicy::write_capable().with_mode(CommandExecutionMode::WorkspaceWrite);
    run_command(
        call,
        context,
        "bash",
        CommandRequest {
            command_name: "/bin/sh",
            args: &["-c".into(), script.into()],
            cwd: None,
            timeout: gents_store::test_support::UNREACHED_DEADLINE,
            raw_json: true,
            max_output_chars: 4096,
        },
        &policy,
    )
    .await
    .is_ok()
}

#[nuclei::test]
async fn bounded_commands_cannot_change_the_shell_settings() {
    let (_directory, root, call, context) = settings_workspace("custom-runtime");
    let settings = root.join("custom-runtime/shell.json");
    assert!(bounded_sh(&call, &context, "printf agent > custom-runtime/other").await);
    assert!(root.join("custom-runtime/other").exists());

    for saved in [None, Some("the operator's")] {
        if let Some(saved) = saved {
            std::fs::write(&settings, saved).unwrap();
        }
        for script in [
            "printf agent > custom-runtime/shell.json",
            "printf agent > custom-runtime/SHELL.JSON",
            "printf agent > made && mv made custom-runtime/shell.json",
            "rm -f custom-runtime/shell.json; printf agent > custom-runtime/shell.json",
        ] {
            // A volume that tells case apart takes the other spelling as another file.
            bounded_sh(&call, &context, script).await;
            let now = std::fs::read_to_string(&settings).ok();
            assert_eq!(now.as_deref(), saved, "{script}");
        }
    }
}

#[nuclei::test]
async fn bounded_commands_use_what_a_linked_settings_file_leads_to_and_never_replace_the_link() {
    // The sandbox sees the folder a linked home leads to.
    for served_as in ["custom-runtime", "linked-runtime"] {
        linked_settings_stay_in_a_home(served_as).await;
    }
}

async fn linked_settings_stay_in_a_home(served_as: &str) {
    let (_directory, root, call, context) = settings_workspace(served_as);
    let settings = root.join("custom-runtime/shell.json");
    std::fs::create_dir(root.join("folder")).unwrap();
    std::fs::write(root.join("file"), "in the way\n").unwrap();
    std::fs::write(root.join("kept.json"), "the operator's\n").unwrap();
    std::os::unix::fs::symlink(root.join("kept.json"), root.join("via")).unwrap();
    for (target, uses) in [
        (PathBuf::from("/dev/null"), "echo x > /dev/null"),
        (root.join("folder"), "echo x > folder/in && rm folder/in"),
        (root.join("file/below"), "cat file"),
        (root.join("kept.json"), "cat kept.json"),
        // Re-pointing the chain the link leads through is a use of it.
        (
            root.join("via"),
            "printf agent > planted && ln -sfn planted via && grep -q agent custom-runtime/shell.json",
        ),
    ] {
        std::os::unix::fs::symlink(&target, &settings).unwrap();
        let used = format!("{uses} && echo used > used");
        bounded_sh(&call, &context, &used).await;
        assert!(root.join("used").exists(), "{target:?}: {uses}");
        std::fs::remove_file(root.join("used")).unwrap();
        for script in [
            "rm custom-runtime/shell.json && printf agent > custom-runtime/shell.json",
            "printf agent > made && mv -f made custom-runtime/shell.json",
            "printf agent > made && ln -sfn made custom-runtime/shell.json",
        ] {
            bounded_sh(&call, &context, script).await;
            let kept = std::fs::read_link(&settings).ok();
            assert_eq!(kept.as_ref(), Some(&target), "{served_as}: {script}");
        }
        std::fs::remove_file(&settings).unwrap();
    }
}
