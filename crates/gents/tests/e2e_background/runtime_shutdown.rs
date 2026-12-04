use crate::support::accepted_turn::{
    boot_prepared_accepted_turn, prepare_managed_accepted_turn, AcceptedTurnRuntime,
    AcceptedTurnSpec,
};
use crate::support::fixtures::configure_agent_tools_as;
use crate::support::live_inference::wait_for_request_terminal;
use crate::support::trial_store;
use gents_inference::test_support::scripted_backend::StreamChunk;
use gents_protocol::tool_call::{CancelCause, ToolCallState};
use gents_store::graphql::escape_graphql_string;
use gents_store::test_support::rows_when;
use gents_store::test_support::snapshot_reader::SnapshotReader;
use gents_store::test_support::STALL_CEILING;
use serde::Deserialize;
use serde_json::Value;
use std::sync::Arc;

const R6_BACKEND_ID: &str = "r6-background-backend";
const R6_MODEL: &str = "test-model";

#[derive(Debug, Clone, Deserialize)]
struct ToolCallRow {
    tool_call_id: Option<String>,
    lifecycle_state: Option<String>,
    cancel_cause: Option<String>,
    tool_failure_class: Option<String>,
    denial_reason: Option<String>,
}

impl ToolCallRow {
    /// The state as the suite's owner spells it, so a failure names the row's
    /// real state instead of echoing an unknown string.
    fn state(&self) -> Option<ToolCallState> {
        self.lifecycle_state
            .as_deref()
            .and_then(ToolCallState::from_persisted)
    }

    fn describe(&self) -> String {
        format!(
            "bash call {} is {:?} (failure_class={:?}, denial_reason={:?})",
            self.tool_call_id.as_deref().unwrap_or("<no handle>"),
            self.lifecycle_state.as_deref().unwrap_or("<none>"),
            self.tool_failure_class,
            self.denial_reason,
        )
    }
}

struct AcceptedBackgroundTurn {
    db: gents_store::test_support::TestStore,
    fixture: crate::support::ManagedAgentFixture,
    runtime: AcceptedTurnRuntime,
    session_id: String,
    request_id: String,
    prompt: String,
}

async fn boot_background_turn(
    test_name: &str,
    accepted_chunks: Vec<StreamChunk>,
) -> AcceptedBackgroundTurn {
    let db = trial_store(test_name).await;
    let fixture = crate::support::managed_agent_fixture(&db).await;
    let agent_identity = fixture.agent.clone();
    let agent_did = agent_identity.did();
    let session_id = format!("{test_name}-session");
    let request_id = format!("{test_name}-request");
    let prompt = format!("{test_name}-prompt");
    let prepared = prepare_managed_accepted_turn(
        &db,
        &fixture,
        AcceptedTurnSpec {
            backend_id: R6_BACKEND_ID,
            model: R6_MODEL,
            parent_agent_did: agent_did,
            configured_agent_dids: &[agent_did],
            request_id: &request_id,
            session_id: &session_id,
            prompt: &prompt,
            accepted_chunks,
            child_plans: Vec::new(),
            valid_until: None,
            request_hop: None,
            request_setup: None,
        },
    )
    .await;
    prepared.backend.enable_dynamic_followups(&prompt);
    configure_agent_tools_as(
        &fixture.access,
        db.node_identity.did(),
        agent_did,
        None,
        gents_documents::Tools {
            tools_id: format!("{agent_did}:tools"),
            node_did: db.node_identity.did().to_string(),
            host: Some(gents_documents::HostTools {
                bash: Some(gents_documents::BashTools {
                    mode: gents_documents::BashMode::ReadOnly,
                    read_only_commands: Some(vec![
                        "sleep".to_string(),
                        "printf".to_string(),
                        "sh".to_string(),
                    ]),
                    background_enabled: true,
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        },
        Vec::new(),
    )
    .await;
    let identity: Arc<dyn gents_store::identity::NodeIdentity> = db.node_identity.clone();
    let agent = gents::Gents::from_default_agent_documents(
        db.node.clone(),
        identity,
        gents::DocumentRuntimeOptions {
            backend_admission: Some(db.backend_admission()),
            tool_ceiling: gents_tools::surface::ToolCeiling::readonly(),
            ..Default::default()
        },
    )
    .await
    .expect("build accepted background runtime");
    let runtime = boot_prepared_accepted_turn(&db, prepared, agent).await;
    AcceptedBackgroundTurn {
        db,
        fixture,
        runtime,
        session_id,
        request_id,
        prompt,
    }
}

const TOOL_CALL_FIELDS: &str =
    "tool_call_id lifecycle_state cancel_cause tool_failure_class denial_reason";

fn first_tool_call(data: &Value) -> Option<ToolCallRow> {
    data["AgentToolCall"]
        .as_array()
        .and_then(|rows| rows.first())
        .map(|row| serde_json::from_value(row.clone()).expect("decode AgentToolCall row"))
}

async fn tool_call_when<F>(
    access: &gents_store::config_client::ConfigAccess,
    session_id: &str,
    selector: (&str, &str),
    predicate: F,
) -> ToolCallRow
where
    F: Fn(&ToolCallRow) -> bool,
{
    let session_id = escape_graphql_string(session_id);
    let (field, value) = selector;
    let value = escape_graphql_string(value);
    let query = format!(
        r#"{{ AgentToolCall(filter: {{ session_id: {{ _eq: "{session_id}" }}, {field}: {{ _eq: "{value}" }} }}, limit: 1) {{ {TOOL_CALL_FIELDS} }} }}"#
    );
    let data = rows_when(access, "AgentToolCall", &query, |data| {
        first_tool_call(data).is_some_and(|row| predicate(&row))
    })
    .await;
    first_tool_call(&data).expect("AgentToolCall row")
}

/// The session's one `bash` row, read once through the acting Agent. Every
/// change to the call's lifecycle is a write to this row, so a waiter that
/// re-reads it after each `AgentToolCall` change follows the call's states
/// without polling.
async fn read_background_bash(
    access: &gents_store::config_client::ConfigAccess,
    session_id: &str,
) -> Option<ToolCallRow> {
    let session_id = escape_graphql_string(session_id);
    let query = format!(
        r#"{{ AgentToolCall(filter: {{ session_id: {{ _eq: "{session_id}" }}, tool_name: {{ _eq: "bash" }} }}, limit: 1) {{ {TOOL_CALL_FIELDS} }} }}"#
    );
    first_tool_call(&access.read_data(&query).await)
}

async fn read_tool_call(
    access: &gents_store::config_client::ConfigAccess,
    tool_call_id: &str,
) -> Option<ToolCallRow> {
    let tool_call_id = escape_graphql_string(tool_call_id);
    let query = format!(
        r#"{{ AgentToolCall(filter: {{ tool_call_id: {{ _eq: "{tool_call_id}" }} }}, limit: 1) {{ {TOOL_CALL_FIELDS} }} }}"#
    );
    first_tool_call(&access.read_data(&query).await)
}

/// Why a readiness wait gave up, kept apart so a caller asserts on the order
/// of events rather than on how long the wait took: a call that ended before
/// the probe existed is a different fact from a call that stopped changing.
#[derive(Debug)]
enum Readiness {
    /// The call ended before the probe was attached; the text names its state.
    Ended(String),
    /// The call stopped changing for [`STALL_CEILING`]; the text names the
    /// state it last showed.
    Stalled(String),
}

/// The background `bash` row once it is running, the only state in which the
/// probe exists. A call that ends first fails here naming the state it ended
/// in, which is exactly what a call refused before it spawned anything looks
/// like: the row exists, no probe runs, and the old any-state wait passed it.
#[cfg(unix)]
async fn running_background_bash(
    access: &gents_store::config_client::ConfigAccess,
    session_id: &str,
) -> Result<ToolCallRow, Readiness> {
    let mut changes = access.subscribe_changes("AgentToolCall").await;
    let mut deadline = tokio::time::Instant::now() + STALL_CEILING;
    let mut last = String::from("no bash call");
    loop {
        let row = read_background_bash(access, session_id).await;
        let answer = row
            .as_ref()
            .map_or_else(|| last.clone(), ToolCallRow::describe);
        if answer != last {
            last = answer;
            deadline = tokio::time::Instant::now() + STALL_CEILING;
        }
        match row.as_ref().and_then(ToolCallRow::state) {
            Some(ToolCallState::Running) => return Ok(row.expect("running row")),
            Some(state) if state.is_terminal() => {
                let ended = row.expect("terminal row").describe();
                return Err(Readiness::Ended(format!(
                    "the background probe never ran: {ended}"
                )));
            }
            _ => {}
        }
        if tokio::time::timeout_at(deadline, changes.recv())
            .await
            .is_err()
        {
            return Err(Readiness::Stalled(format!(
                "no running bash call for {STALL_CEILING:?}; last: {last}"
            )));
        }
    }
}

/// Attaches the gate's writing end, which keeps the probe's reading end open
/// and the probe alive. A blocking `open` cannot be cancelled by the runtime,
/// so it runs off the runtime and is raced against the call's own changes and
/// [`STALL_CEILING`]; when either ends the wait first, a non-blocking read
/// open releases the parked `open` and the join resolves, so the test fails
/// naming the call's state instead of leaving a thread in `open` until the
/// harness kills the test.
#[cfg(unix)]
async fn gate_writer(
    access: &gents_store::config_client::ConfigAccess,
    call: &ToolCallRow,
    gate: &std::path::Path,
) -> Result<std::fs::File, Readiness> {
    let tool_call_id = call.tool_call_id.clone().unwrap_or_default();
    let mut changes = access.subscribe_changes("AgentToolCall").await;
    let mut deadline = tokio::time::Instant::now() + STALL_CEILING;
    let mut last = call.describe();
    let path = gate.to_path_buf();
    let mut open =
        tokio::task::spawn_blocking(move || std::fs::OpenOptions::new().write(true).open(path));
    loop {
        if let Some(row) = read_tool_call(access, &tool_call_id).await {
            let answer = row.describe();
            if answer != last {
                last = answer;
                deadline = tokio::time::Instant::now() + STALL_CEILING;
            }
            if row.state().is_some_and(ToolCallState::is_terminal) {
                release_gate_open(&mut open, gate).await;
                return Err(Readiness::Ended(format!(
                    "the background probe ended before it opened {}: {last}",
                    gate.display()
                )));
            }
        }
        let changed = tokio::select! {
            biased;
            joined = &mut open => {
                return joined
                    .map_err(|error| Readiness::Ended(format!("join the gate open: {error}")))?
                    .map_err(|error| {
                        Readiness::Ended(format!("open {} for writing: {error}", gate.display()))
                    });
            }
            changed = tokio::time::timeout_at(deadline, changes.recv()) => changed,
        };
        if changed.is_err() {
            release_gate_open(&mut open, gate).await;
            return Err(Readiness::Stalled(format!(
                "no process opened {} for {STALL_CEILING:?}; last: {last}",
                gate.display()
            )));
        }
    }
}

/// Releases a parked gate `open` by attaching the read end, then joins it. The
/// reader is held across the join so the open cannot re-arm after the release;
/// nothing outlives the observation.
#[cfg(unix)]
async fn release_gate_open(
    open: &mut tokio::task::JoinHandle<std::io::Result<std::fs::File>>,
    gate: &std::path::Path,
) {
    use std::os::unix::fs::OpenOptionsExt;

    let reader = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(gate)
        .ok();
    let _ = open.await;
    drop(reader);
}

/// Waits for the spawned probe to run and then attaches to its gate.
#[cfg(unix)]
async fn attached_probe(
    access: &gents_store::config_client::ConfigAccess,
    session_id: &str,
    gate: &std::path::Path,
) -> Result<std::fs::File, Readiness> {
    let running = running_background_bash(access, session_id).await?;
    gate_writer(access, &running, gate).await
}

fn finish_dynamic_turn(turn: &AcceptedBackgroundTurn) {
    turn.runtime.backend.enqueue_response(
        &turn.prompt,
        gents_inference::test_support::scripted_backend::StreamResponse::completes(
            &turn.prompt,
            ["parent complete"],
        ),
    );
}

/// Queues the follow-up turn that spawns the gated probe and enqueues it, so a
/// test needs only to wait for the states it expects.
#[cfg(unix)]
async fn enqueue_gated_probe(
    turn: &AcceptedBackgroundTurn,
    gate: &std::path::Path,
    request_id: &str,
    prompt: &str,
) {
    turn.runtime.backend.enable_dynamic_followups(prompt);
    turn.runtime.backend.enqueue_response(
        prompt,
        gents_inference::test_support::scripted_backend::StreamResponse::streams(
            prompt,
            vec![StreamChunk::tool_call(
                "meta-bg-shutdown",
                "process",
                serde_json::json!({
                    "argv": ["spawn", "bash"],
                    "options": {
                        "arguments": {
                            "command": "sh",
                            "args": [
                                "-c",
                                r#"trap '' TERM; read ignored < "$1""#,
                                "gents-shutdown-probe",
                                gate.to_string_lossy()
                            ]
                        }
                    }
                })
                .to_string(),
            )],
        ),
    );
    turn.runtime.backend.enqueue_response(
        prompt,
        gents_inference::test_support::scripted_backend::StreamResponse::completes(
            prompt,
            ["started"],
        ),
    );
    crate::support::accepted_turn::enqueue_managed_accepted_request(
        &turn.db,
        &turn.fixture,
        request_id,
        &turn.session_id,
        prompt,
    )
    .await;
}

/// Queues the follow-up turn whose bounded command ends before any probe can
/// open the gate: `sh` exits nonzero at once, so the call reaches a terminal
/// state with no reader holding the FIFO. That is the state a host that
/// refuses every bounded command leaves behind (#4553) -- the call row exists,
/// no process opens the gate, and the old any-state wait accepted the row.
#[cfg(unix)]
async fn enqueue_refused_probe(turn: &AcceptedBackgroundTurn, request_id: &str, prompt: &str) {
    turn.runtime.backend.enable_dynamic_followups(prompt);
    turn.runtime.backend.enqueue_response(
        prompt,
        gents_inference::test_support::scripted_backend::StreamResponse::streams(
            prompt,
            vec![StreamChunk::tool_call(
                "meta-bg-shutdown-refused",
                "process",
                serde_json::json!({
                    "argv": ["spawn", "bash"],
                    "options": {
                        "arguments": {
                            "command": "sh",
                            "args": ["-c", "exit 7"]
                        }
                    }
                })
                .to_string(),
            )],
        ),
    );
    turn.runtime.backend.enqueue_response(
        prompt,
        gents_inference::test_support::scripted_backend::StreamResponse::completes(
            prompt,
            ["started"],
        ),
    );
    crate::support::accepted_turn::enqueue_managed_accepted_request(
        &turn.db,
        &turn.fixture,
        request_id,
        &turn.session_id,
        prompt,
    )
    .await;
}

#[cfg(unix)]
#[tokio::test]
async fn runtime_shutdown_terminates_a_spawned_background_process() {
    let turn = boot_background_turn("r6-background-shutdown-stop", Vec::new()).await;
    finish_dynamic_turn(&turn);
    assert_eq!(
        wait_for_request_terminal(&turn.fixture.access, &turn.request_id).await,
        "completed",
        "initial accepted request did not complete"
    );
    let directory = tempfile::tempdir().unwrap();
    let gate = directory.path().join("gate");
    assert!(tokio::process::Command::new("mkfifo")
        .arg(&gate)
        .status()
        .await
        .unwrap()
        .success());
    let prompt = "start a process that must not outlive this runtime";
    enqueue_gated_probe(
        &turn,
        &gate,
        "r6-background-shutdown-stop-request-2",
        prompt,
    )
    .await;
    let mut gate = attached_probe(&turn.fixture.access, &turn.session_id, &gate)
        .await
        .unwrap_or_else(|readiness| panic!("{readiness:?}"));
    let tool_call_id = read_background_bash(&turn.fixture.access, &turn.session_id)
        .await
        .and_then(|row| row.tool_call_id)
        .expect("background handle");

    turn.runtime.shutdown().await;

    use std::io::Write;
    let written = gate.write_all(b"outlived\n");
    assert_eq!(
        written.map_err(|error| error.kind()),
        Err(std::io::ErrorKind::BrokenPipe),
        "runtime shutdown must terminate the background process it owns"
    );

    let settled = tool_call_when(
        &turn.fixture.access,
        &turn.session_id,
        ("tool_call_id", tool_call_id.as_str()),
        |row| row.lifecycle_state.as_deref() != Some("running"),
    )
    .await;
    assert_eq!(settled.lifecycle_state.as_deref(), Some("cancelled"));
    assert_eq!(
        settled
            .cancel_cause
            .as_deref()
            .and_then(CancelCause::from_persisted),
        Some(CancelCause::Interrupted)
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_background_probe_that_never_starts_fails_naming_the_call_state() {
    let turn = boot_background_turn("r6-background-shutdown-refused", Vec::new()).await;
    finish_dynamic_turn(&turn);
    assert_eq!(
        wait_for_request_terminal(&turn.fixture.access, &turn.request_id).await,
        "completed",
        "initial accepted request did not complete"
    );
    let directory = tempfile::tempdir().unwrap();
    let gate = directory.path().join("gate");
    assert!(tokio::process::Command::new("mkfifo")
        .arg(&gate)
        .status()
        .await
        .unwrap()
        .success());
    let prompt = "start a process that this failing host cannot run";
    enqueue_refused_probe(&turn, "r6-background-shutdown-refused-request-2", prompt).await;

    // The wait must end on the call's own state, not on `STALL_CEILING`: the
    // row ends `failed` because its bounded command could not run, so no
    // process ever holds the gate. The old any-state wait accepted the row and
    // then parked in an uncancellable `open` until the harness killed it.
    match attached_probe(&turn.fixture.access, &turn.session_id, &gate).await {
        Err(Readiness::Ended(reason)) => {
            assert!(
                reason.contains("failed"),
                "the failure must name the call's state: {reason}"
            );
        }
        Err(Readiness::Stalled(reason)) => panic!(
            "a call that ended before its probe must fail on its state, not the {STALL_CEILING:?} ceiling: {reason}"
        ),
        Ok(_) => panic!("a bounded command that never opened the gate must not attach a probe"),
    }
    let row = read_background_bash(&turn.fixture.access, &turn.session_id)
        .await
        .expect("the ended call left its row");
    assert_eq!(row.state(), Some(ToolCallState::Failed));
}
