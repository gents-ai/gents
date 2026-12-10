use crate::support::builder_runtime::submit_request;
use crate::support::live_inference::{
    bind_target, boot_live_agent, live_target, wait_for_request_terminal,
};
use crate::support::trial_store;

#[nuclei::test(threads = 2)]
async fn a_disabled_sibling_agent_does_not_stop_the_runtime() {
    let target = live_target().await;
    let db = trial_store("disabled-agent-sweep").await;
    let actors = bind_target(&db, &target).await;
    let (_, sibling) = crate::support::install_managed_agent(
        &db,
        &actors.fixture.access,
        &actors.fixture.user,
        "Disabled sibling",
    )
    .await;
    crate::support::disable_agent(
        &actors.fixture.access,
        actors.node_did(),
        &sibling.agent_did,
    )
    .await;

    let runtime = boot_live_agent(&db, db.node_identity.clone())
        .await
        .unwrap();
    submit_request(
        &actors,
        "req-disabled-sibling",
        "session-disabled-sibling",
        "interactive",
        "Briefly confirm that you can answer this request.",
    )
    .await;
    assert_eq!(
        wait_for_request_terminal(&actors, "req-disabled-sibling").await,
        "completed"
    );
    submit_request(
        &actors,
        "req-disabled-sibling-next",
        "session-disabled-sibling",
        "interactive",
        "Briefly confirm that you can answer another request.",
    )
    .await;
    assert_eq!(
        wait_for_request_terminal(&actors, "req-disabled-sibling-next").await,
        "completed"
    );
    runtime.shutdown().await;
}
