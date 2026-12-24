use super::{HookCommandResult, ManagedTaskHookExec, TaskHookCancellation, TaskHookExec};
use gents_documents::{TaskHook, TaskHookPhase};

fn hook(hook_id: &str, command: &[&str], timeout_secs: Option<i64>) -> TaskHook {
    phased(hook_id, TaskHookPhase::Before, command, timeout_secs)
}

fn phased(
    hook_id: &str,
    phase: TaskHookPhase,
    command: &[&str],
    timeout_secs: Option<i64>,
) -> TaskHook {
    TaskHook {
        hook_id: hook_id.to_string(),
        phase,
        command: command.iter().map(|part| (*part).to_string()).collect(),
        timeout_secs,
        skip_exit_codes: Vec::new(),
    }
}

#[nuclei::test]
async fn an_interrupt_cancels_ordinary_phases_before_launch_but_not_cleanup() {
    let directory = tempfile::tempdir().expect("hook marker directory");
    let marker = |name: &str| directory.path().join(name);
    let touch = |name: &str| format!("touch {}", marker(name).display());
    let cancellation = TaskHookCancellation::default();
    cancellation.interrupt();
    let exec = ManagedTaskHookExec::new(directory.path().to_path_buf(), cancellation.clone(), true);

    let before = exec
        .attempt(&hook("prepare", &["sh", "-c", &touch("prepare")], Some(30)))
        .await;
    assert_eq!(before.result, HookCommandResult::Interrupted);
    assert!(
        !marker("prepare").exists(),
        "a cancelled hook never launches"
    );

    let cleanup = exec
        .attempt(&phased(
            "sweep",
            TaskHookPhase::Finally,
            &["sh", "-c", &touch("sweep")],
            Some(30),
        ))
        .await;
    assert_eq!(cleanup.result, HookCommandResult::Exited { code: Some(0) });
    assert!(
        marker("sweep").exists(),
        "an interrupt never cancels cleanup"
    );

    cancellation.shutdown();
    let after_shutdown = exec
        .attempt(&phased(
            "late",
            TaskHookPhase::Finally,
            &["sh", "-c", &touch("late")],
            Some(30),
        ))
        .await;
    assert_eq!(after_shutdown.result, HookCommandResult::Interrupted);
    assert!(!marker("late").exists());
}

#[cfg(unix)]
#[nuclei::test]
async fn an_interrupt_stops_a_running_hook() {
    use nuclei::io::AsyncReadExt;

    let directory = tempfile::tempdir().expect("hook marker directory");
    let started = directory.path().join("started");
    let finished = directory.path().join("finished");
    assert!(nuclei::process::Command::new("mkfifo")
        .arg(&started)
        .status()
        .await
        .unwrap()
        .success());
    // External premise: holding a companion writer open on the FIFO keeps nonblocking
    // reads from returning EOF before sh opens it on macOS and Linux.
    let mut pipe = nuclei::net::unix::pipe::OpenOptions::new()
        .open_receiver(&started)
        .unwrap();
    let _keep_open = nuclei::net::unix::pipe::OpenOptions::new()
        .open_sender(&started)
        .unwrap();
    let cancellation = TaskHookCancellation::default();
    let exec = ManagedTaskHookExec::new(directory.path().to_path_buf(), cancellation.clone(), true);
    let started_arg = started.to_string_lossy().into_owned();
    let finished_arg = finished.to_string_lossy().into_owned();
    let held = hook(
        "held",
        &[
            "sh",
            "-c",
            "printf x > \"$1\"; sleep 30; touch \"$2\"",
            "sh",
            &started_arg,
            &finished_arg,
        ],
        Some(60),
    );
    let mut exec_fut = std::pin::pin!(exec.attempt(&held));

    let mut byte = [0u8; 1];
    nuclei::select! {
        read = pipe.read_exact(&mut byte) => {
            read.expect("hook should signal start on fifo");
        }
        attempt = exec_fut.as_mut() => {
            panic!("hook exited before signaling start: {:?}", attempt.result);
        }
    }
    cancellation.interrupt();
    let attempt = nuclei::time::timeout(gents_store::test_support::STALL_CEILING, exec_fut)
        .await
        .expect("interrupted hook should exit before stall ceiling");
    assert_eq!(attempt.result, HookCommandResult::Interrupted);
    assert!(!finished.exists());
}

/// Task hooks come only from a fire the request's own Agent admitted: another
/// author's fire that names the request attaches none.
#[nuclei::test]
async fn a_foreign_fire_attaches_no_task_hooks_to_the_request() {
    use gents_session::test_support::{file_row, AgentHome, ClaimedRequest, Stage};
    let home = AgentHome::start("foreign-task-hooks").await;
    let request = ClaimedRequest::client_signed(&home, &home.binding)
        .ids("subject", "subject-session")
        .drive(Stage::Claimed)
        .await;
    for (session, owner) in [
        ("foreign-session", home.node_did()),
        ("subject-session", "did:key:elsewhere"),
    ] {
        file_row(
            &home.user_access,
            home.node_did(),
            session,
            home.agent_did(),
            ("TriggerFire", gents_protocol::schemas::TRIGGER_FIRE),
            serde_json::json!({
                "fire_key": "foreign", "owner_did": owner, "task_id": "foreign-task",
                "request_id": "subject", "session_id": "subject-session",
                "created_at": "2026-10-01T00:00:00Z",
            }),
        )
        .await;
    }
    let (hooks, from_task) =
        super::resolve_request_task_hooks(&home.agent_access, request.lifecycle.request())
            .await
            .unwrap();
    assert!(hooks.is_empty() && !from_task);
    home.node.shutdown().await.expect("node shutdown");
}
