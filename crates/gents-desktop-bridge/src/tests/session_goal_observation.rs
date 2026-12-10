use std::time::Duration;

use gents_automation::goal::SessionGoalObservationState;
use gents_protocol::goal_status::GoalStatus;
use gents_store::identity::NodeIdentity as _;
use nuclei::sync::CancellationToken;
use serde_json::{json, Value};

use super::support::{attach_host, call_host, served_desktop};
use crate::host::{protocol, ClientHost};

/// The session snapshot and `desktop_session_goal` host wire read carry the
/// session's Goal state from the one owner (Lean `SessionObservation.observe`,
/// `view`, `next`), never from the Goal document the User can also read over
/// the same signed runtime endpoint: unknown while the Agent's projection is
/// missing, verified absence once it publishes none, the projected Goal
/// through start, pause, and resume, which a later unprojected Goal change
/// does not replace. Signed actors who are not the session's User are refused
/// or read no session.
#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn session_goal_observation_projects_verified_transitions_over_snapshot_and_host_wire() {
    let desktop = served_desktop().await;
    let runtime = &desktop.runtime;
    let node_did = runtime.node_did().to_owned();
    let user_did = desktop.core.node_identity().did().to_owned();
    runtime
        .agent_session(&desktop.agent, "chat", &user_did)
        .await;
    let agent_access = runtime.agent_access(&desktop.agent).await;
    let agent =
        gents_store::identity::resolve_agent_identity(runtime.runtime().as_ref(), &desktop.agent)
            .unwrap();
    let snapshot_goal = async |session_id: &str| -> Value {
        let mut last = String::new();
        let mut store_updates = desktop.core.store_updates();
        let mut node_updates = gents_store::subscription_source::subscribe_collections(
            runtime.node(),
            ["AgentSession", "GoalObservation"],
        )
        .unwrap();
        nuclei::time::timeout(Duration::from_secs(30), async {
            loop {
                match crate::commands::session_snapshot(
                    &desktop.core,
                    session_id.into(),
                    Some(node_did.clone()),
                    None,
                    Some(40),
                )
                .await
                {
                    Ok(Some(snapshot)) => {
                        break serde_json::to_value(
                            snapshot.goal.expect("the snapshot read its Goal state"),
                        )
                        .unwrap()
                    }
                    Ok(None) => last = "no snapshot".into(),
                    Err(error)
                        if error.code
                            == gents_store::client_error::BridgeErrorCode::ProjectionPending =>
                    {
                        last = error.to_string()
                    }
                    Err(error) => panic!("session snapshot: {error}"),
                }
                nuclei::select! {
                    changed = store_updates.changed() => {
                        changed.expect("desktop store update channel closed");
                    }
                    changed = node_updates.recv() => {
                        changed.expect("runtime session observation subscription closed");
                    }
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the {session_id} snapshot reached its runtime; last: {last}"))
    };
    let user_reads_goal_status = async || {
        let access = gents_store::config_client::ConfigAccess::Graphql(
            desktop
                .core
                .operator_observation_graphql(&node_did)
                .unwrap(),
        );
        let rows = access
            .execute(&format!(
                r#"{{ Goal(filter: {{ node_did: {{ _eq: "{}" }}, session_id: {{ _eq: "chat" }} }}) {{ status }} }}"#,
                gents_store::graphql::escape_graphql_string(&node_did)
            ))
            .await
            .unwrap();
        rows["data"]["Goal"].clone()
    };
    let project = || {
        gents_automation::goal::project_session_goal(
            runtime.node(),
            runtime.runtime(),
            &agent,
            "chat",
            Some(&user_did),
        )
    };

    let stop = CancellationToken::new();
    let host = std::sync::Arc::new(ClientHost::new(desktop.core.clone()));
    let (mut client, hello, task) = attach_host(host, stop.clone()).await;
    assert_eq!(hello["version"], protocol::PROTOCOL_VERSION);
    let mut id = 0u64;
    let mut read_goal = async || -> Value {
        id += 1;
        let response = call_host(
            &mut client,
            id,
            json!({
                "name": "desktop_session_goal",
                "args": {"nodeDid": node_did, "sessionId": "chat"},
            }),
        )
        .await;
        assert!(response["error"].is_null(), "{response}");
        response["result"].clone()
    };

    let missing = snapshot_goal("chat").await;
    assert_eq!(missing["kind"], "unknown", "{missing}");
    assert_eq!(missing["cause"], "projection_missing", "{missing}");
    assert_eq!(missing["next"], "await_publication", "{missing}");
    assert_eq!(
        missing["reason"],
        gents_automation::goal::GoalInputRefused::ProjectionMissing.to_string(),
        "the shown cause is the refusal a send returns: {missing}"
    );

    project().await.unwrap();
    let absent = snapshot_goal("chat").await;
    assert_eq!(absent["kind"], "observed", "{absent}");
    assert_eq!(absent["next"], "start_goal", "{absent}");
    assert_eq!(absent["observation"]["sessionId"], "chat", "{absent}");
    assert!(absent["observation"]["goal"].is_null(), "{absent}");

    let goal = gents_automation::goal::seed_goal_from_access(
        &agent_access,
        &node_did,
        "chat",
        Some("Finish the hosted work"),
        None,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        user_reads_goal_status().await,
        json!([{"status": "active"}])
    );
    let unprojected = snapshot_goal("chat").await;
    assert_eq!(
        (&unprojected["kind"], &unprojected["observation"]["goal"]),
        (&json!("observed"), &Value::Null),
        "a readable Goal document without a verified projection is not a shown Goal: {unprojected}"
    );

    let assert_observed = |view: &Value, status: &str| {
        assert_eq!(view["kind"], "observed", "{view}");
        assert_eq!(view["next"], "control_goal", "{view}");
        let observation = &view["observation"];
        assert_eq!(observation["nodeDid"], node_did.as_str(), "{view}");
        assert_eq!(observation["sessionId"], "chat", "{view}");
        assert_eq!(
            observation["goal"]["goalId"],
            goal.goal_id.as_str(),
            "{view}"
        );
        assert_eq!(observation["goal"]["status"], status, "{view}");
    };

    project().await.unwrap();
    let observed = snapshot_goal("chat").await;
    assert_observed(&observed, "active");
    assert_eq!(
        observed["observation"]["goal"]["objective"], "Finish the hosted work",
        "{observed}"
    );
    assert_observed(&read_goal().await, "active");

    let paused = gents_automation::goal::seed_goal_from_access(
        &agent_access,
        &node_did,
        "chat",
        None,
        Some(GoalStatus::Paused),
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        user_reads_goal_status().await,
        json!([{"status": "paused"}])
    );
    let still_observed = snapshot_goal("chat").await;
    assert_eq!(
        still_observed["observation"]["goal"]["status"], "active",
        "an unprojected Goal change must not replace the verified observation: {still_observed}"
    );

    project().await.unwrap();
    assert_observed(&read_goal().await, "paused");

    assert!(
        gents_automation::goal::update_goal_fields_if_status_from_access(
            &agent_access,
            &paused,
            GoalStatus::Paused,
            r#"status: "active""#,
        )
        .await
        .unwrap()
    );
    project().await.unwrap();
    assert_observed(&read_goal().await, "active");

    let home = tempfile::tempdir().unwrap();
    let read_as = async |name: &str| {
        let actor = gents_store::identity::KeyIdentity::load_or_create(
            home.path().join(format!("{name}.key")),
            None,
        )
        .unwrap();
        let access = gents_store::config_client::ConfigAccess::Graphql(
            gents_store::config_client::GraphqlEndpoint::as_principal(
                runtime.graphql(),
                actor.did(),
            )
            .with_client_signing_capability(actor.client_signing_capability().unwrap())
            .unwrap(),
        );
        gents_automation::goal::load_client_session_goal_observation_state(
            &access, &actor, &node_did, "chat",
        )
        .await
    };
    let outsider = read_as("outsider").await;
    assert!(
        outsider.is_err(),
        "an unenrolled actor must not read the runtime: {outsider:?}"
    );
    gents_store::identity::GrantSet::OperatorUser
        .grant(
            &runtime.runtime_access(),
            &::identity::Did::new(
                gents_store::identity::KeyIdentity::load_or_create(
                    home.path().join("other.key"),
                    None,
                )
                .unwrap()
                .did(),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let other = read_as("other").await;
    assert!(
        matches!(other, Ok(SessionGoalObservationState::NoReadableSession)),
        "another User must not read this session's Goal: {other:?}"
    );

    stop.cancel();
    drop(client);
    task.await.unwrap();
    desktop.shutdown().await;
}
