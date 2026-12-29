use gents_protocol::request_admission::AgentRequestAdmissionRecord;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::row::AgentRequestRow;
use gents_session::request::lifecycle::RequestLifecycle;
use std::sync::Arc;

use crate::support::agent_requests::{RequestActors, RequestSeed};
use crate::support::fixtures::bind_managed_agent_backend;
use crate::support::fixtures::configure_agent_tools;
use crate::support::{
    accepted_turn::{boot_prepared_accepted_turn, PreparedAcceptedTurn},
    trial_store,
};
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamChunk, StreamPlan, StreamResponse,
};
use gents_store::test_support::rows_when;

fn read_only_bash_tools(
    db: &gents_store::test_support::TestStore,
    agent_did: &str,
    tools: &str,
    command: &str,
    background_enabled: bool,
) -> gents_documents::Tools {
    gents_documents::Tools {
        tools_id: format!("{agent_did}:{tools}"),
        node_did: db.node_identity.did().to_string(),
        host: Some(gents_documents::HostTools {
            bash: Some(gents_documents::BashTools {
                mode: gents_documents::BashMode::ReadOnly,
                read_only_commands: Some(vec![command.into()]),
                background_enabled,
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// The Node's runtime built from its documents, with the read-only ceiling
/// the recovery tools need.
async fn recovery_runtime(db: &gents_store::test_support::TestStore) -> gents::Gents {
    let identity: Arc<dyn gents_store::identity::NodeIdentity> = db.node_identity.clone();
    gents::Gents::from_default_agent_documents(
        db.node.clone(),
        identity,
        gents::DocumentRuntimeOptions {
            backend_admission: Some(db.backend_admission()),
            tool_ceiling: gents_tools::surface::ToolCeiling::readonly(),
            ..Default::default()
        },
    )
    .await
    .expect("build lifecycle recovery runtime")
}

fn background_wake_input(session_id: &str) -> gents_protocol::request_input::RequestInput {
    use gents_protocol::request_input::{QueuePolicy, QueueSource, RequestInput, RequestQueue};
    RequestInput {
        queue: Some(RequestQueue {
            delivery: Default::default(),
            position: None,
            source: QueueSource::BackgroundCompletion,
            policy: QueuePolicy::Coalesce,
            key: Some(format!("background_completion:{session_id}")),
            queued_after_request_id: Some("foreground-parent".into()),
            interrupted_request_id: None,
            background_completion_wake_version: Some(1),
        }),
        ..Default::default()
    }
}

async fn create_request_without_session(
    actors: &RequestActors,
    create: &gents_protocol::request_admission::AgentRequestCreate,
) -> String {
    let mut create = create.clone();
    create.agent_doc_id = Some(actors.agent_doc.clone());
    gents_session::request::admission::sign_agent_request_create(
        actors.agent().as_ref(),
        &mut create,
    )
    .await
    .unwrap();
    let mutation = create.graphql_mutation().unwrap();
    let agent_doc = actors.agent_doc.clone();
    actors
        .agent_access
        .transact_write("test.create_request_without_session", |txn| {
            let mutation = &mutation;
            let agent_doc = &agent_doc;
            Box::pin(async move {
                let response = txn.execute(mutation).await?;
                let doc_id = gents_store::graphql::created_doc_id(&response, "AgentRequest")?;
                txn.add_resource_relationship(
                    "AgentRequest",
                    &doc_id,
                    "parent",
                    "agents",
                    agent_doc,
                )
                .await?;
                Ok::<_, anyhow::Error>(doc_id)
            })
        })
        .await
        .expect("create AgentRequest without AgentSession")
}

/// Seeds a durable background-completion notification `AgentMessage` bound to
/// `wake_doc_id` at `sequence`.
async fn seed_wake_notification_message(
    actors: &RequestActors,
    session_id: &str,
    wake_doc_id: &str,
    suffix: &str,
    sequence: u32,
) -> String {
    let agent_did = identity::Did::new(actors.agent().did()).unwrap();
    let created_at = chrono::Utc::now().to_rfc3339();
    gents_session::test_support::seed_wake_notification_message(
        &actors.agent_access,
        actors.node_did(),
        &agent_did,
        session_id,
        Some(actors.agent().did()),
        wake_doc_id,
        suffix,
        sequence,
        &created_at,
    )
    .await
}

/// A failed scheduled background-completion wake of `actors`' Agent, its
/// retry budget pinned at `max_retries`, terminalized `elapsed_seconds` ago.
async fn seed_failed_background_wake(
    db: &gents_store::test_support::TestStore,
    actors: &RequestActors,
    session_id: &str,
    request_id: &str,
    retry_count: u64,
    max_retries: u64,
    elapsed_seconds: u64,
) -> String {
    let terminalized_at = chrono::Utc::now() - chrono::Duration::seconds(elapsed_seconds as i64);
    let created_at = crate::support::agent_requests::canonical_at(
        terminalized_at - chrono::Duration::seconds(1),
    );
    let terminalized_at = terminalized_at.to_rfc3339();
    let mut seed = RequestSeed::new(request_id, session_id, &created_at);
    seed.content = Some("continue after background completion");
    seed.execution_origin = Some("scheduled");
    let mut create = actors.request_create(&seed);
    create.input = background_wake_input(session_id);
    create.retry_count = retry_count.try_into().unwrap();
    let failed_doc = actors.create_signed(create).await;
    gents_session::request::retry_budget::write_pin(
        actors.node.clone(),
        db.node_identity.clone(),
        db.node_identity.did(),
        &failed_doc,
        max_retries,
    )
    .await
    .unwrap();
    actors
        .update_request(
            &failed_doc,
            serde_json::json!({
                "lifecycle_state": "failed",
                "failure_reason": "provider failed",
                "terminalized_at": terminalized_at,
            }),
        )
        .await;
    actors
        .seed_session_observation_from_request(
            session_id,
            request_id,
            "continue after background completion",
        )
        .await;
    seed_wake_notification_message(actors, session_id, &failed_doc, request_id, 2).await;
    failed_doc
}

#[nuclei::test]
async fn failed_background_wake_sweep_follows_the_lean_redrive_model() {
    use gents_lean_vocab::families::wake_redrive_sweep_sweep;
    for case in gents_lean_vocab::families::wake_redrive_sweep_sweep::cases::<String>() {
        let db = trial_store("lifecycle-background-wake-isolated-backoff").await;
        let actors = RequestActors::new(&db).await;
        let agent_identity = actors.agent().clone();
        let access = &actors.agent_access;
        let node_did = db.node_identity.did().to_string();
        let session_id = "wake-isolated-backoff-session";

        let terminalized_at =
            chrono::Utc::now() - chrono::Duration::seconds(case.input.elapsed_seconds as i64);
        let parent_created_at = crate::support::agent_requests::canonical_at(
            terminalized_at - chrono::Duration::seconds(20),
        );
        let wake_created_at = crate::support::agent_requests::canonical_at(
            terminalized_at - chrono::Duration::seconds(10),
        );

        let failed_doc = if case.input.session_exists {
            let mut parent_seed = RequestSeed::new("origin-parent", session_id, &parent_created_at)
                .state(if case.input.parent_failed {
                    "failed"
                } else {
                    "completed"
                });
            parent_seed.content = Some("original interactive prompt");
            parent_seed.execution_origin = Some("interactive");
            let parent_doc = actors.create_request(parent_seed).await;

            let mut wake_seed =
                RequestSeed::new("failed-isolated-backoff-wake", session_id, &wake_created_at);
            wake_seed.content = Some("continue after background completion");
            wake_seed.execution_origin = Some("scheduled");
            let mut wake_create = actors.request_create(&wake_seed);
            wake_create.input = background_wake_input(session_id);
            wake_create.retry_count = case.input.retry_count.try_into().unwrap();
            wake_create.caused_by_parent_request_id = Some("origin-parent".to_owned());
            wake_create.caused_by_parent_request_doc_id = Some(parent_doc);
            actors.create_signed(wake_create).await
        } else {
            let mut wake_seed =
                RequestSeed::new("failed-isolated-backoff-wake", session_id, &wake_created_at);
            wake_seed.content = Some("continue after background completion");
            wake_seed.execution_origin = Some("scheduled");
            let mut wake_create = actors.request_create(&wake_seed);
            wake_create.input = background_wake_input(session_id);
            wake_create.retry_count = case.input.retry_count.try_into().unwrap();
            create_request_without_session(&actors, &wake_create).await
        };
        gents_session::request::retry_budget::write_pin(
            actors.node.clone(),
            db.node_identity.clone(),
            db.node_identity.did(),
            &failed_doc,
            case.input.max_retries,
        )
        .await
        .unwrap();
        actors
            .update_request(
                &failed_doc,
                serde_json::json!({
                    "lifecycle_state": "failed",
                    "failure_reason": "provider failed",
                    "terminalized_at": terminalized_at.to_rfc3339(),
                }),
            )
            .await;

        if case.input.usage_limit_standing {
            let profile_resp = access
                .execute(&format!(
                    r#"{{ InferenceProfile(filter: {{ node_did: {{ _eq: "{}" }}, profile_id: {{ _eq: "{}:inference" }} }}) {{ backend_id model_name }} }}"#,
                    gents_store::graphql::escape_graphql_string(&node_did),
                    gents_store::graphql::escape_graphql_string(agent_identity.did()),
                ))
                .await
                .unwrap();
            let backend_id = profile_resp["data"]["InferenceProfile"][0]["backend_id"]
                .as_str()
                .unwrap_or("fixture-backend");
            let model_name = profile_resp["data"]["InferenceProfile"][0]["model_name"]
                .as_str()
                .unwrap_or("fixture-model");
            let resets_at = (chrono::Utc::now() + chrono::Duration::hours(24)).to_rfc3339();
            let queued_at = terminalized_at.to_rfc3339();
            let input = gents_protocol::graphql::graphql_input_literal(&serde_json::json!({
                "call_id": "usage-limited-wake-call",
                "node_did": node_did,
                "request_id": "failed-isolated-backoff-wake",
                "request_doc_id": failed_doc,
                "agent_did": agent_identity.did(),
                "session_id": session_id,
                "backend_id": backend_id,
                "model_name": model_name,
                "call_kind": "turn",
                "attempt": 1,
                "call_state": "failed",
                "failure_reason": "usage limit reached",
                "provider_limit": gents_protocol::provider_limit::ProviderLimitVerdict::UsageLimited.as_str(),
                "provider_limit_resets_at": resets_at,
                "queued_at": queued_at,
                "ended_at": queued_at,
            }))
            .unwrap();
            access
                .write(
                    "test.seed_usage_limited_wake_call",
                    &format!("mutation {{ create_InferenceCall(input: {input}) {{ _docID }} }}"),
                )
                .await
                .unwrap();
        }

        if case.input.explicitly_resumed {
            // An explicit interactive `--continue` ran after the failed parent
            // and before the failed wake (so the failed wake is still session head
            // and its notification at sequence 10 is unacknowledged).
            let resume_at = crate::support::agent_requests::canonical_at(
                terminalized_at - chrono::Duration::seconds(15),
            );
            let mut resume_seed =
                RequestSeed::new("explicit-resume", session_id, &resume_at).state("completed");
            resume_seed.content = Some("continue");
            resume_seed.execution_origin = Some("interactive");
            let _ = actors.create_request(resume_seed).await;
        }

        if case.input.session_exists && case.input.has_unacknowledged_notifications {
            seed_wake_notification_message(
                &actors,
                session_id,
                &failed_doc,
                "failed-isolated-backoff-wake",
                10,
            )
            .await;
        }

        if case.input.session_exists && !case.input.is_session_head {
            let newer_at = crate::support::agent_requests::canonical_at(
                terminalized_at - chrono::Duration::seconds(1),
            );
            let mut newer_seed =
                RequestSeed::new("newer-head-request", session_id, &newer_at).state("completed");
            newer_seed.content = Some("newer interactive turn");
            newer_seed.execution_origin = Some("interactive");
            let _ = actors.create_request(newer_seed).await;
        }

        if case.input.session_exists && !case.input.session_open {
            let sess_resp = access
                .execute(&format!(
                    r#"{{ AgentSession(filter: {{ session_id: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
                    gents_store::graphql::escape_graphql_string(session_id)
                ))
                .await
                .unwrap();
            let sess_doc = sess_resp["data"]["AgentSession"][0]["_docID"]
                .as_str()
                .unwrap();
            access
                .write(
                    "test.close_session_for_sweep_case",
                    &format!(
                        r#"mutation {{ update_AgentSession(docID: "{}", input: {{ archived_at: "2026-01-01T00:00:00Z" }}) {{ _docID }} }}"#,
                        gents_store::graphql::escape_graphql_string(sess_doc)
                    ),
                )
                .await
                .unwrap();
        }

        let before = background_wake_retry_rows(access, session_id).await;
        let report = RequestLifecycle::redrive_failed_background_wakeups_with_identities(
            &db.node,
            &node_did,
            std::slice::from_ref(&agent_identity),
        )
        .await
        .expect("redrive sweep");
        let decision = match (
            report.scanned,
            report.ineligible,
            report.coalesced,
            report.deferred,
            report.redriven,
            report.already_redriven,
            report.failed,
        ) {
            (1, 1, 0, 0, 0, 0, 0) => "ineligible".to_owned(),
            (1, 0, 1, 0, 0, 0, 0) => "coalesced".to_owned(),
            (1, 0, 0, 1, 0, 0, 0) => "deferred".to_owned(),
            (1, 0, 0, 0, 1, 0, 0) => "redriven".to_owned(),
            _ => format!("{report:?}"),
        };
        if !case.input.session_exists {
            let sessions_after = access
                .execute(&format!(
                    r#"{{ AgentSession(filter: {{ session_id: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
                    gents_store::graphql::escape_graphql_string(session_id)
                ))
                .await
                .unwrap();
            assert!(
                sessions_after["data"]["AgentSession"]
                    .as_array()
                    .is_some_and(Vec::is_empty),
                "redrive must never create a session when missing"
            );
        }
        case.check(wake_redrive_sweep_sweep::Output {
            decision,
            rows_unchanged: background_wake_retry_rows(access, session_id).await == before,
        });
    }
}

/// Property: a sweep holding the identity of an Agent disabled since the
/// runtime last published its snapshot (the disable revokes the Agent's grants
/// in its own transaction; the snapshot follows later) treats that Agent's
/// refused scan as its failure for the tick, and still redrives the failed
/// wake of the healthy Agent beside it.
#[nuclei::test]
async fn a_disabled_agent_in_the_sweep_does_not_stop_a_healthy_agents_redrive() {
    let db = trial_store("lifecycle-background-wake-disabled-sibling").await;
    let actors = RequestActors::new(&db).await;
    let node_did = db.node_identity.did().to_string();
    seed_failed_background_wake(
        &db,
        &actors,
        "wake-disabled-sibling-session",
        "failed-wake-beside-disabled-sibling",
        0,
        6,
        3600,
    )
    .await;
    let (sibling, binding) = crate::support::install_managed_agent(
        &db,
        &actors.fixture.access,
        &actors.fixture.user,
        "Disabled sibling",
    )
    .await;
    crate::support::disable_agent(&actors.fixture.access, &node_did, &binding.agent_did).await;

    let report = RequestLifecycle::redrive_failed_background_wakeups_with_identities(
        &db.node,
        &node_did,
        &[actors.agent().clone(), sibling],
    )
    .await
    .expect("a disabled Agent's refused scan fails only that Agent");
    assert_eq!(report.redriven, 1, "{report:?}");
}

/// Property: a failed background wake is not redriven before its persisted
/// backoff (`background_wake_next_retry_at` of its terminal time and retry
/// count): neither the live runtime nor a sweep inside the window creates a
/// retry successor. And the requesting user sees the background-completion
/// notification of the claimed successor, observed on the collection that
/// changes when its session link is published (`AgentMessage`).
#[nuclei::test]
async fn failed_background_wake_waits_for_persisted_backoff() {
    let db = trial_store("lifecycle-background-wake-backoff").await;
    let actors = RequestActors::new(&db).await;
    let agent_identity = actors.agent().clone();
    let agent_did = agent_identity.did();
    let access = &actors.agent_access;
    let session_id = "wake-backoff-session";
    let process_gate_dir =
        nuclei::task::spawn_blocking(|| tempfile::tempdir_in(std::env::current_dir().unwrap()))
            .await
            .unwrap();
    let process_gate = process_gate_dir.path().join("release");
    assert!(nuclei::time::timeout(
        std::time::Duration::from_secs(10),
        nuclei::process::Command::new("mkfifo")
            .arg(&process_gate)
            .status(),
    )
    .await
    .unwrap()
    .unwrap()
    .success());
    let gate_path = process_gate.clone();
    let release = nuclei::task::spawn_blocking(move || {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(gate_path)
    })
    .await
    .unwrap();
    let mut release = nuclei::fs::File::new(release).unwrap();
    let held_process_args = serde_json::json!({
        "argv": ["spawn", "bash"],
        "options": {
            "arguments": {
                "command": "sh",
                "args": ["-c", r#"exec 3< "$1"; IFS= read -r release <&3"#,
                    "held-process", process_gate.to_string_lossy()],
            },
        },
    })
    .to_string();
    const WAKE_INPUT_MARKER: &str = "Review the background execution results above.";
    let backend = ScriptedBackend::start_with_plans(
        "wake-backoff-model",
        vec![
            StreamPlan::new(
                WAKE_INPUT_MARKER,
                vec![StreamResponse::bad_request("provider failed")],
            ),
            StreamPlan::new(
                "launch-backoff-bg",
                vec![
                    StreamResponse::streams(
                        "launch-backoff-bg",
                        vec![StreamChunk::tool_call(
                            "wake-backoff-spawn",
                            "process",
                            held_process_args,
                        )],
                    ),
                    StreamResponse::completes("launch-backoff-bg", ["parent complete"]),
                ],
            ),
        ],
    )
    .expect("start failed-wake backend");
    bind_managed_agent_backend(
        &db,
        &actors.fixture,
        "wake-backoff-backend",
        backend.endpoint(),
        "wake-backoff-model",
    )
    .await;
    let source_created_at = crate::support::agent_requests::canonical_at(
        chrono::Utc::now() - chrono::Duration::seconds(2),
    );
    let mut source = RequestSeed::new("foreground-parent", session_id, &source_created_at);
    source.content = Some("launch-backoff-bg");
    source.execution_origin = Some("interactive");
    actors.create_request(source).await;
    actors
        .set_session_title(
            session_id,
            &gents_protocol::session::SessionTitle {
                text: "generated-title".into(),
                source: gents_protocol::session::SessionTitleSource::Generated,
            },
        )
        .await;
    let prepared = PreparedAcceptedTurn { backend };
    configure_agent_tools(
        &db,
        db.node_identity.did(),
        agent_did,
        None,
        read_only_bash_tools(&db, agent_did, "wake-backoff-tools", "sh", true),
        Vec::new(),
    )
    .await;
    let agent = recovery_runtime(&db).await;
    let runtime = boot_prepared_accepted_turn(&db, prepared, agent).await;
    rows_when(
        &actors,
        "AgentRequest",
        r#"{ AgentRequest(filter: {session_id: {_eq: "wake-backoff-session"}, request_id: {_eq: "foreground-parent"}}) {lifecycle_state} }"#,
        |data| data["AgentRequest"][0]["lifecycle_state"].as_str() == Some("completed"),
    )
    .await;
    use nuclei::io::AsyncWriteExt;
    release.write_all(b"release\n").await.unwrap();
    rows_when(
        &actors,
        "AgentRequest",
        r#"{
            AgentRequest(filter: {session_id: {_eq: "wake-backoff-session"}}) {request_id lifecycle_state}
            AgentMessage(filter: {session_id: {_eq: "wake-backoff-session"}}) {message_key}
        }"#,
        |data| {
            let requests = data["AgentRequest"].as_array().unwrap();
            let wake_failed = requests.iter().any(|row| {
                row["request_id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("background-completion-"))
                    && row["lifecycle_state"].as_str() == Some("failed")
            });
            wake_failed
                && data["AgentMessage"].as_array().unwrap().iter().any(|row| {
                    row["message_key"]
                        .as_str()
                        .is_some_and(|key| key.starts_with("background-completion-notification:"))
                })
        },
    )
    .await;
    // The test user sees the notification once its session link is
    // published, which changes AgentMessage and no AgentRequest.
    rows_when(
        &actors.fixture.access,
        "AgentMessage",
        r#"{ AgentMessage(filter: {session_id: {_eq: "wake-backoff-session"}}) {message_key} }"#,
        |data| {
            data["AgentMessage"].as_array().unwrap().iter().any(|row| {
                row["message_key"]
                    .as_str()
                    .is_some_and(|key| key.starts_with("background-completion-notification:"))
            })
        },
    )
    .await;
    runtime.shutdown().await;

    let wake_rows_before = background_wake_retry_rows(access, session_id).await;
    let failed_wake = wake_rows_before
        .iter()
        .find(|row| row.request_id.starts_with("background-completion-"))
        .expect("physical failed wake must remain persisted");
    assert_eq!(
        failed_wake.lifecycle_state,
        Some(RequestLifecycleState::Failed)
    );
    let next_retry_at = gents_session::request::lifecycle::background_wake_next_retry_at(
        failed_wake.terminalized_at.as_deref(),
        failed_wake.retry_count.expect("persisted retry count"),
    )
    .expect("failed wake must persist a parseable terminal timestamp");
    assert!(
        next_retry_at > chrono::Utc::now(),
        "the explicit sweep must run inside the persisted backoff window: {next_retry_at}"
    );
    assert!(
        wake_rows_before.iter().all(|row| {
            row.retry_parent_request_doc_id.as_deref() != failed_wake.doc_id.as_deref()
        }),
        "the live runtime must not have redriven the failed wake before the bounded sweep"
    );
    RequestLifecycle::redrive_failed_background_wakeups_with_identities(
        &db.node,
        db.node_identity.did(),
        std::slice::from_ref(&agent_identity),
    )
    .await
    .expect("deferred redrive sweep");
    assert_eq!(
        background_wake_retry_rows(access, session_id).await,
        wake_rows_before,
        "a sweep inside the persisted backoff window must not create a retry successor"
    );
    let diagnostics =
        gents_session::background_diagnostics::load_background_completion_diagnostics(
            access,
            db.node_identity.did(),
        )
        .await
        .expect("load persisted completion diagnostics");
    assert!(diagnostics.epochs.iter().any(|epoch|
        epoch.state == "retry_backoff" && epoch.next_retry_at.is_some()
            && epoch.notification_count > epoch.acknowledged_notification_count
    ), "the failed wake's pending notification must remain visible during backoff: {diagnostics:?}");
}

async fn background_wake_retry_rows(
    access: &gents_store::config_client::ConfigAccess,
    session_id: &str,
) -> Vec<AgentRequestRow> {
    let session_id = gents_store::graphql::escape_graphql_string(session_id);
    let response = access
        .execute(&format!(
            r#"{{
                AgentRequest(
                    filter: {{ session_id: {{ _eq: "{session_id}" }} }},
                    order: {{ created_at: ASC }}
                ) {{
                    _docID request_id node_did requester_did content lifecycle_state execution_origin
                    retry_parent_request retry_parent_request_doc_id retry_root_request retry_count
                    admission_kind admission_signer_did admission_signature backend_id max_total_tokens
                    input deadline terminalized_at valid_until
                }}
            }}"#
        ))
        .await
        .expect("fetch background wake retries");
    serde_json::from_value(response["data"]["AgentRequest"].clone())
        .expect("decode wake retry rows")
}

/// Property: more than 64 older stale ineligible failed wakes preceding a newer
/// due healthy wake never starve the due wake on the first redrive sweep.
#[nuclei::test]
async fn stale_ineligible_prefix_exceeding_batch_limit_never_starves_due_wake() {
    let db = trial_store("lifecycle-background-wake-no-starvation").await;
    let actors = RequestActors::new(&db).await;
    let agent_identity = actors.agent().clone();
    let node_did = db.node_identity.did().to_string();

    // Seed 70 older stale ineligible failed wakes (exceeding batch limit 64):
    // every one lacks unacknowledged notifications or is no longer session head.
    for idx in 0..70_u64 {
        let session_id = format!("stale-ineligible-session-{idx:03}");
        let req_id = format!("stale-failed-wake-{idx:03}");
        let terminalized_at = chrono::Utc::now() - chrono::Duration::seconds(7200 - idx as i64);
        let created_at = crate::support::agent_requests::canonical_at(
            terminalized_at - chrono::Duration::seconds(1),
        );
        let mut seed = RequestSeed::new(&req_id, &session_id, &created_at);
        seed.content = Some("stale failed wake");
        seed.execution_origin = Some("scheduled");
        let mut create = actors.request_create(&seed);
        create.input = background_wake_input(&session_id);
        let failed_doc = actors.create_signed(create).await;
        gents_session::request::retry_budget::write_pin(
            actors.node.clone(),
            db.node_identity.clone(),
            &node_did,
            &failed_doc,
            6,
        )
        .await
        .unwrap();
        actors
            .update_request(
                &failed_doc,
                serde_json::json!({
                    "lifecycle_state": "failed",
                    "failure_reason": "stale provider failure",
                    "terminalized_at": terminalized_at.to_rfc3339(),
                }),
            )
            .await;
    }

    // Seed the 71st wake: newer terminalized_at, healthy open session, head, unacknowledged notice.
    let due_session = "due-healthy-session";
    seed_failed_background_wake(&db, &actors, due_session, "due-healthy-wake", 0, 6, 3600).await;

    let report = RequestLifecycle::redrive_failed_background_wakeups_with_identities(
        &db.node,
        &node_did,
        std::slice::from_ref(&agent_identity),
    )
    .await
    .expect("redrive sweep");

    assert_eq!(report.scanned, 71, "{report:?}");
    assert_eq!(report.ineligible, 70, "{report:?}");
    assert_eq!(report.redriven, 1, "{report:?}");
    let rows = background_wake_retry_rows(&actors.agent_access, due_session).await;
    assert_eq!(
        rows.iter()
            .filter(|row| row.lifecycle_state == Some(RequestLifecycleState::Pending))
            .count(),
        1,
        "due wake behind >64 stale rows must be redriven immediately: {rows:?}"
    );
}

/// Property: once a completion notification has been consumed by a later
/// completed interactive turn, neither failed-wake redrive nor pending-wake
/// claim dispatches a duplicate wake.
#[nuclei::test]
async fn consumed_notifications_never_redrive_or_claim_duplicate_wake() {
    let db = trial_store("lifecycle-background-wake-consumed").await;
    let actors = RequestActors::new(&db).await;
    let agent_identity = actors.agent().clone();
    let access = &actors.agent_access;
    let node_did = db.node_identity.did().to_string();

    // Case A: failed wake whose notification at seq 2 was seen by a completed
    // interactive turn whose user prompt is at seq 3.
    // Case A: failed wake whose notification at seq 2 was already acknowledged by
    // a completed wake receipt is ineligible for redrive even when the failed
    // wake is session head, due, and has retry budget.
    let session_a = "consumed-redrive-session";
    let failed_doc =
        seed_failed_background_wake(&db, &actors, session_a, "consumed-failed-wake", 0, 6, 3600)
            .await;
    let ack_key =
        gents_protocol::background_completion::background_completion_notification_message_key(
            "consumed-failed-wake",
            "tool",
        );
    let prior_at = crate::support::agent_requests::canonical_at(
        chrono::Utc::now() - chrono::Duration::seconds(7200),
    );
    let mut prior_wake =
        RequestSeed::new("prior-completed-wake", session_a, &prior_at).state("completed");
    prior_wake.content = Some("prior wake");
    prior_wake.execution_origin = Some("scheduled");
    let prior_doc = actors.create_request(prior_wake).await;
    let keys_json = serde_json::to_string(&vec![ack_key]).unwrap();
    access
        .write(
            "test.prior_completed_wake_receipt",
            &format!(
                r#"mutation {{ update_AgentRequest(docID: "{}", input: {{
                    background_completion_input_through_sequence: 2,
                    background_completion_notification_keys_json: "{}"
                }}) {{ _docID }} }}"#,
                gents_store::graphql::escape_graphql_string(&prior_doc),
                gents_store::graphql::escape_graphql_string(&keys_json),
            ),
        )
        .await
        .unwrap();
    let _ = failed_doc;
    let agent_did = identity::Did::new(agent_identity.did()).unwrap();

    let report = RequestLifecycle::redrive_failed_background_wakeups_with_identities(
        &db.node,
        &node_did,
        std::slice::from_ref(&agent_identity),
    )
    .await
    .unwrap();
    assert_eq!(report.redriven, 0, "{report:?}");
    assert_eq!(report.ineligible, 1, "{report:?}");

    // Case B: pending wake whose notification at seq 2 was already consumed by
    // a completed interactive turn at seq 3 settles as `superseded` on claim.
    let session_b = "consumed-claim-session";
    let mut parent_seed =
        RequestSeed::new("parent-b", session_b, "2026-01-01T00:00:01Z").state("completed");
    parent_seed.content = Some("start");
    parent_seed.execution_origin = Some("interactive");
    let parent_b_doc = actors.create_request(parent_seed).await;

    let mut wake_seed =
        RequestSeed::new("pending-consumed-wake", session_b, "2026-01-01T00:00:02Z");
    wake_seed.content = Some("continue after background completion");
    wake_seed.execution_origin = Some("scheduled");
    let mut wake_create = actors.request_create(&wake_seed);
    wake_create.input = background_wake_input(session_b);
    wake_create.caused_by_parent_request_id = Some("parent-b".to_owned());
    wake_create.caused_by_parent_request_doc_id = Some(parent_b_doc);
    wake_create.admission =
        AgentRequestAdmissionRecord::runtime_local_control(agent_identity.did(), "parent-b");
    let pending_doc = actors.create_signed(wake_create).await;
    seed_wake_notification_message(&actors, session_b, &pending_doc, "consumed-claim", 2).await;

    let mut interactive_b =
        RequestSeed::new("interactive-b", session_b, "2026-01-01T00:00:03Z").state("completed");
    interactive_b.content = Some("continue");
    interactive_b.execution_origin = Some("interactive");
    let interactive_b_doc = actors.create_request(interactive_b).await;
    let user_msg_b = access
        .write(
            "test.interactive_user_msg_b",
            &format!(
                r#"mutation {{ create_AgentMessage(input: {{
                    message_key: "user-continue-msg-b",
                    session_id: "{}",
                    node_did: "{}",
                    requester_did: "{}",
                    request_doc_id: "{}",
                    sequence: 3,
                    role: "user",
                    created_at: "2026-01-01T00:00:03Z"
                }}) {{ _docID }} }}"#,
                gents_store::graphql::escape_graphql_string(session_b),
                gents_store::graphql::escape_graphql_string(&node_did),
                gents_store::graphql::escape_graphql_string(actors.agent().did()),
                gents_store::graphql::escape_graphql_string(&interactive_b_doc),
            ),
        )
        .await
        .unwrap();
    let user_msg_b_doc = gents_store::graphql::created_doc_id(&user_msg_b, "AgentMessage").unwrap();
    gents_store::config_client::session_children::publish_session_children_with_access(
        access,
        &node_did,
        &agent_did,
        session_b,
        &[
            gents_store::config_client::session_children::SessionChildTarget::message(
                &user_msg_b_doc,
            ),
        ],
    )
    .await
    .unwrap();

    let request = gents_session::request::binding::load_agent_request_by_doc_id_with_access(
        access,
        &pending_doc,
    )
    .await
    .unwrap()
    .expect("pending wake request");
    let mut lifecycle = RequestLifecycle::new_with_execution_binding(
        db.node.clone(),
        request,
        60,
        gents_session::request::lifecycle::ExecutionOrigin::Scheduled,
        "test-backend".to_owned(),
    );
    lifecycle
        .bind_managed_agent(agent_identity.as_ref())
        .unwrap();
    let outcome = lifecycle.claim_with_identity().await.unwrap();
    assert_ne!(
        outcome,
        gents_session::request::lifecycle::ClaimOutcome::Claimed
    );
    let settled_row = access
        .execute(&format!(
            r#"{{ AgentRequest(docIDs: ["{}"]) {{ lifecycle_state failure_reason }} }}"#,
            gents_store::graphql::escape_graphql_string(&pending_doc)
        ))
        .await
        .unwrap();
    assert_eq!(
        settled_row["data"]["AgentRequest"][0]["lifecycle_state"].as_str(),
        Some("superseded")
    );
    assert_eq!(
        settled_row["data"]["AgentRequest"][0]["failure_reason"].as_str(),
        Some("notifications already consumed")
    );
}

/// Property: a background completion wake never creates a missing `AgentSession`
/// during runtime publication or claim.
#[nuclei::test]
async fn background_wake_never_creates_missing_session_on_publish_or_claim() {
    let db = trial_store("lifecycle-background-wake-missing-session").await;
    let actors = RequestActors::new(&db).await;
    let agent_identity = actors.agent().clone();
    let access = &actors.agent_access;
    let node_did = db.node_identity.did().to_string();

    // 1. runtime_publication::publish refuses a BackgroundCompletion wake when no AgentSession exists.
    let absent_session = "never-created-session";
    let mut seed = RequestSeed::new(
        "wake-for-missing-session",
        absent_session,
        "2026-01-01T00:00:01Z",
    );
    seed.content = Some("continue after background completion");
    seed.execution_origin = Some("scheduled");
    let mut create = actors.request_create(&seed);
    create.input = background_wake_input(absent_session);
    create.admission =
        AgentRequestAdmissionRecord::runtime_local_control(agent_identity.did(), "origin-parent");
    let publish_err = access
        .transact_write("test.publish_wake_without_session", |txn| {
            let create = &create;
            Box::pin(async move {
                gents_session::request::lifecycle::runtime_publication::publish(txn, create)
                    .await
                    .map_err(anyhow::Error::from)
            })
        })
        .await;
    assert!(
        publish_err.is_err(),
        "runtime publication must refuse a background wake when its session is absent"
    );
    let sessions = access
        .execute(&format!(
            r#"{{ AgentSession(filter: {{ session_id: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
            gents_store::graphql::escape_graphql_string(absent_session)
        ))
        .await
        .unwrap();
    assert!(
        sessions["data"]["AgentSession"]
            .as_array()
            .is_some_and(Vec::is_empty),
        "refused background wake publication must leave zero sessions: {sessions}"
    );

    // 2. Claiming a pending wake whose session is absent settles it as `superseded`
    // without creating a new session.
    let missing_claim_session = "missing-before-claim-session";
    let mut seed = RequestSeed::new(
        "wake-without-session",
        missing_claim_session,
        "2026-01-01T00:00:02Z",
    );
    seed.content = Some("continue after background completion");
    seed.execution_origin = Some("scheduled");
    let mut create = actors.request_create(&seed);
    create.input = background_wake_input(missing_claim_session);
    let pending_doc = create_request_without_session(&actors, &create).await;
    let request = gents_session::request::binding::load_agent_request_by_doc_id_with_access(
        access,
        &pending_doc,
    )
    .await
    .unwrap()
    .expect("pending wake");
    let mut lifecycle = RequestLifecycle::new_with_execution_binding(
        db.node.clone(),
        request,
        60,
        gents_session::request::lifecycle::ExecutionOrigin::Scheduled,
        "test-backend".to_owned(),
    );
    lifecycle
        .bind_managed_agent(agent_identity.as_ref())
        .unwrap();
    let outcome = lifecycle.claim_with_identity().await.unwrap();
    assert_ne!(
        outcome,
        gents_session::request::lifecycle::ClaimOutcome::Claimed
    );
    let sessions_after = access
        .execute(&format!(
            r#"{{ AgentSession(filter: {{ session_id: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
            gents_store::graphql::escape_graphql_string(missing_claim_session)
        ))
        .await
        .unwrap();
    assert!(
        sessions_after["data"]["AgentSession"]
            .as_array()
            .is_some_and(Vec::is_empty),
        "claim must never create a missing session for a background wake: {sessions_after}"
    );
    let settled_row = access
        .execute(&format!(
            r#"{{ AgentRequest(docIDs: ["{}"]) {{ lifecycle_state failure_reason }} }}"#,
            gents_store::graphql::escape_graphql_string(&pending_doc)
        ))
        .await
        .unwrap();
    assert_eq!(
        settled_row["data"]["AgentRequest"][0]["lifecycle_state"].as_str(),
        Some("superseded")
    );
    assert_eq!(
        settled_row["data"]["AgentRequest"][0]["failure_reason"].as_str(),
        Some("not resumed: session is missing")
    );
    let _ = node_did;
}
