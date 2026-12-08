use crate::call::lifecycle::admission_fixture::{
    publish_accepted_on_claimed_request, AcceptedFixtureCall,
};
use crate::call::lifecycle::{AwaitMode, SpawnedBackgroundToolAdmission, ToolCallLifecycle};
use gents_protocol::job::BackgroundLimit;

fn admission() -> SpawnedBackgroundToolAdmission {
    SpawnedBackgroundToolAdmission {
        tool_name: "background_worker".into(),
        deadline_at: chrono::Utc::now() + chrono::Duration::hours(1),
        selected_tool_identity: None,
    }
}

async fn admit(parent: &mut ToolCallLifecycle) -> anyhow::Result<()> {
    parent
        .admit_spawned_background(admission(), "{\"ok\":true}")
        .await
        .map(|_| ())
}

/// Admissions that arrive together into one request, `live` rows already
/// counted; how many of the `attempts` were admitted.
async fn concurrent_admissions(limit: usize, live: usize, attempts: usize) -> usize {
    let home = gents_session::test_support::AgentHome::start("concurrent-admission").await;
    let node = home.node.clone();
    let node_did = home.node_did();
    let claimed = gents_session::test_support::ClaimedRequest::client_signed(&home, &home.binding)
        .ids(
            &format!("admission-{}", uuid::Uuid::new_v4()),
            &format!("session-{}", uuid::Uuid::new_v4()),
        )
        .drive(gents_session::test_support::Stage::Claimed)
        .await;
    let mut request = claimed.lifecycle;
    let background_limit = BackgroundLimit::resolve(Some(limit as i64));
    let mut parents = Vec::new();
    for turn in 0..live + attempts {
        let id = format!("spawn-{turn}-{}", uuid::Uuid::new_v4());
        let parent = publish_accepted_on_claimed_request(
            node.clone(),
            &mut request,
            node_did,
            AcceptedFixtureCall {
                turn,
                tool_name: gents_protocol::tool_names::PROCESS_TOOL_NAME,
                tool_call_id: &id,
                arguments: serde_json::json!({"argv": ["spawn", "background_worker"]}),
                await_mode: AwaitMode::Foreground,
                start_running: true,
            },
        )
        .await
        .unwrap()
        .with_background_limit(background_limit);
        parents.push(parent);
    }
    let mut contenders = parents.split_off(live);
    for parent in &mut parents {
        admit(parent).await.unwrap();
    }
    let results = futures::future::join_all(contenders.iter_mut().map(admit)).await;
    for refusal in results.iter().filter_map(|result| result.as_ref().err()) {
        assert!(
            crate::call::hook::persistence::BackgroundSlotRefusal::in_failure(refusal)
                .and_then(|refusal| refusal.capacity())
                .is_some(),
            "{refusal:#}"
        );
    }
    results.iter().filter(|result| result.is_ok()).count()
}

/// Admissions that arrive together into one request fill its room and no
/// more: the runtime runs them one at a time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_admissions_into_one_request_follow_the_lean_room() {
    for case in gents_lean_vocab::families::background_admission_concurrent_admissions::cases() {
        let input = &case.input;
        let (limit, live, attempts) = (
            usize::try_from(input.limit).unwrap(),
            usize::try_from(input.live).unwrap(),
            usize::try_from(input.attempts).unwrap(),
        );
        let admitted = concurrent_admissions(limit, live, attempts).await;
        case.check(
            gents_lean_vocab::families::background_admission_concurrent_admissions::Output {
                admitted: admitted as u64,
                refused: (attempts - admitted) as u64,
            },
        );
    }
}

/// The counterexample of the model without the gate is every admission of one
/// request landing at once; the same load keeps the budget here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_ungated_counterexample_keeps_the_budget() {
    use gents_lean_vocab::tla::replay::{Red, Trace};
    let trace = Trace::load(
        include_str!(
            "../../../../../gents/proofs/tla/generated/traces/MCBackgroundAdmissionContentionUnfenced.json"
        ),
        "BackgroundAdmissionContention",
        &[],
    );
    let n = trace.constants["N"].as_u64().unwrap() as usize;
    let max = trace.constants["Max"].as_u64().unwrap() as usize;
    let admitted = concurrent_admissions(max, 0, n).await;
    trace.check(Red::Defect, &[("BudgetBound", admitted <= max)]);
}
