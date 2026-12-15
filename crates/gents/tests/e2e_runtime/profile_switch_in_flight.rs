use gents::test_support::running_runtime::{AgentRuntimeHome, BootedRuntime};
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamPlan, StreamResponse,
};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_store::graphql::escape_graphql_string;
use gents_store::test_support::rows_when;

#[nuclei::test(threads = 2)]
async fn switching_the_agent_profile_keeps_its_running_request() {
    let marker = "profile-switch-in-flight";
    let backend = ScriptedBackend::start_with_plans(
        "default",
        vec![StreamPlan::new(
            marker,
            vec![
                StreamResponse::tool_call("call-1", "no_such_tool", "{}").after("first-turn"),
                StreamResponse::text("finished under the switch"),
            ],
        )],
    )
    .unwrap();
    let first_turn = backend.hold("first-turn");
    let home = AgentRuntimeHome::start(
        marker,
        None,
        backend.endpoint(),
        1,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
    )
    .await;
    let runtime = BootedRuntime::boot(&home, Default::default()).await;
    let doc = home
        .submit_request(
            &home.binding.agent_did,
            "switch-request",
            "switch-session",
            marker,
        )
        .await;
    first_turn.entered().await;
    home.select_profile(&format!("{}:switched", home.binding.agent_did))
        .await;
    first_turn.release();
    let escaped = escape_graphql_string(&doc);
    let query = format!(
        r#"{{ AgentRequest(filter: {{_docID: {{_eq: "{escaped}"}}}}) {{lifecycle_state}} }}"#
    );
    let finished = rows_when(&home.home.user_access, "AgentRequest", &query, |data| {
        data["AgentRequest"][0]["lifecycle_state"] != RequestLifecycleState::Processing.as_str()
    })
    .await;
    assert_eq!(
        finished["AgentRequest"][0]["lifecycle_state"],
        RequestLifecycleState::Completed.as_str(),
        "{finished}"
    );
    runtime.shutdown().await.unwrap();
    backend.shutdown().await;
}
