use std::collections::BTreeMap;

use gents_loop::tool::ToolCallEnvelope;
use gents_loop::tool::ToolDyn;
use gents_loop::tool_call_lifecycle::runtime::{
    CurrentToolRuntimeContext, ToolRequestIdentity, ToolScopeEntry,
};
use gents_protocol::row::ExecutedInferenceSettings;
use gents_session::request::lifecycle::ClaimOutcome;
use gents_session::test_support::{AgentHome, ClaimedRequest, Stage};
use gents_store::graphql::escape_graphql_string;
use gents_tools::memory::RecallSetting;
use nuclei::sync::CancellationToken;
use serde_json::{json, Value};

async fn memory_tool(db: &AgentHome) -> Box<dyn ToolDyn> {
    gents_tools::memory::build_memory_tool(
        db.node.clone(),
        db.node_identity.did().to_owned(),
        db.agent_did().to_owned(),
        db.agent_identity.as_ref(),
    )
    .await
    .expect("build the memory tool")
}

fn runtime_for(db: &AgentHome, request: &ClaimedRequest) -> CurrentToolRuntimeContext {
    let row = request.lifecycle.request();
    let entry = ToolScopeEntry {
        identity: Some(ToolRequestIdentity::new(
            None,
            None,
            Some(db.agent_did().to_owned()),
            Some(row.request_id.clone()),
        )),
        deadline_at: None,
        cancellation_token: CancellationToken::new(),
        workspace_cwd: None,
        live_output: None,
        session_id: Some(row.session_id.clone()),
        correlation: Some("memory-test-call".to_owned()),
        source_fields: BTreeMap::new(),
        background: false,
    };
    CurrentToolRuntimeContext::entered(None, entry)
}

async fn call(
    tool: &dyn ToolDyn,
    args: Value,
    runtime: Option<CurrentToolRuntimeContext>,
) -> Value {
    let envelope = ToolCallEnvelope::new(runtime);
    let text = tool
        .call(args.to_string(), &envelope)
        .await
        .expect("the memory tool succeeds");
    serde_json::from_str(&text).expect("the memory tool returns JSON")
}

async fn call_error(
    tool: &dyn ToolDyn,
    args: Value,
    runtime: Option<CurrentToolRuntimeContext>,
) -> String {
    let envelope = ToolCallEnvelope::new(runtime);
    let error = tool
        .call(args.to_string(), &envelope)
        .await
        .expect_err("the memory tool refuses the call");
    error.to_string()
}

async fn rows(db: &AgentHome, query: &str) -> Vec<Value> {
    let value = db
        .agent_access
        .execute(query)
        .await
        .expect("the agent reads its memory");
    value
        .pointer("/data")
        .and_then(Value::as_object)
        .and_then(|data| data.values().next())
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

async fn assert_parented(db: &AgentHome, collection: &str, doc_id: &str) {
    let agent = rows(
        db,
        &format!(
            "{{Agent(filter: {{agent_did: {{_eq: \"{}\"}}}}, limit: 1) {{ _docID }}}}",
            escape_graphql_string(db.agent_did()),
        ),
    )
    .await;
    let agent_doc = agent[0]["_docID"].as_str().expect("the agent document");
    let stored = rows(
        db,
        &format!(
            "{{{collection}(filter: {{_docID: {{_eq: \"{}\"}}}}, limit: 1) {{ _agentID }}}}",
            escape_graphql_string(doc_id),
        ),
    )
    .await;
    assert_eq!(
        stored[0]["_agentID"].as_str(),
        Some(agent_doc),
        "{collection} {doc_id} does not name the Agent document"
    );
}

async fn open(tool: &dyn ToolDyn, name: &str) -> Value {
    call(tool, json!({"action": "problem", "name": name}), None).await
}

#[nuclei::test]
async fn problem_open_is_idempotent_and_lists_nearest() {
    let db = AgentHome::start("memory-problem-open").await;
    let tool = memory_tool(&db).await;

    let first = open(tool.as_ref(), "  Timeout on startup ").await;
    let again = open(tool.as_ref(), "timeout ON startup").await;
    assert_eq!(first["problem_key"], again["problem_key"]);
    assert_eq!(again["normalized_name"], "timeout on startup");

    let problems = rows(&db, "{AgentMemoryProblem { _docID problem_key }}").await;
    assert_eq!(problems.len(), 1, "a case variant opened no second problem");
    assert_parented(
        &db,
        "AgentMemoryProblem",
        problems[0]["_docID"].as_str().expect("problem document"),
    )
    .await;

    let neighbor = open(tool.as_ref(), "startup timeout in the worker").await;
    let shown = call(
        tool.as_ref(),
        json!({"action": "problem", "problem_key": first["problem_key"]}),
        None,
    )
    .await;
    let nearest = shown["nearest"]["hits"].as_array().expect("nearest hits");
    assert!(
        nearest
            .iter()
            .any(|hit| hit["problem_key"] == neighbor["problem_key"]),
        "the other problem is offered: {shown}"
    );
}

#[nuclei::test]
async fn attempt_and_outcome_record_request_provenance() {
    let db = AgentHome::start("memory-attempt-outcome").await;
    let tool = memory_tool(&db).await;
    let mut request = ClaimedRequest::client_signed(&db.home, &db.binding)
        .ids("request-memory-provenance", "session-memory-provenance")
        .drive(Stage::Admitted)
        .await;
    let request_id = request.lifecycle.request().request_id.clone();
    request
        .lifecycle
        .set_executed_inference(ExecutedInferenceSettings {
            model_name: "test-model".to_owned(),
            reasoning_effort: Some("high".to_owned()),
            service_tier: None,
            inference_profile_id: None,
            runtime_generation: Some(7),
        });
    assert!(
        matches!(
            request
                .lifecycle
                .claim_with_identity()
                .await
                .expect("claim"),
            ClaimOutcome::Claimed
        ),
        "the request is claimed with its executed setting"
    );
    let runtime = runtime_for(&db, &request);

    let opened = open(tool.as_ref(), "the startup read races the migration").await;
    let attempt = call(
        tool.as_ref(),
        json!({
            "action": "attempt",
            "problem_key": opened["problem_key"],
            "what": "wait for the migration before the first read",
            "rationale": "the read observes a table the migration creates",
            "predicted": ["startup succeeds", "readiness under one second"],
            "accepted": true
        }),
        Some(runtime.clone()),
    )
    .await;
    let attempt_key = attempt["attempt_key"].as_str().expect("attempt_key");

    let stored = rows(
        &db,
        &format!(
            "{{AgentMemoryAttempt(filter: {{attempt_key: {{_eq: \"{}\"}}}}) {{ _docID provenance }}}}",
            escape_graphql_string(attempt_key),
        ),
    )
    .await;
    assert_eq!(stored.len(), 1);
    let provenance = &stored[0]["provenance"];
    assert_eq!(provenance["executed_model_name"], "test-model");
    assert_eq!(provenance["executed_reasoning_effort"], "high");
    assert_eq!(provenance["executed_runtime_generation"], 7);
    assert_eq!(provenance["request_id"], request_id);
    assert_eq!(provenance["session_id"], "session-memory-provenance");
    assert!(provenance.get("executed_inference_profile_id").is_none());
    assert_parented(
        &db,
        "AgentMemoryAttempt",
        stored[0]["_docID"].as_str().expect("attempt document"),
    )
    .await;

    let outcome = call(
        tool.as_ref(),
        json!({
            "action": "outcome",
            "attempt_key": attempt_key,
            "fixed": ["startup succeeds"],
            "missed": ["readiness under one second"],
            "passed": 3,
            "total": 4,
            "note": "the wait costs 200ms"
        }),
        Some(runtime.clone()),
    )
    .await;
    assert!(outcome["outcome_key"].is_string());

    let shown = call(
        tool.as_ref(),
        json!({"action": "problem", "problem_key": opened["problem_key"]}),
        Some(runtime),
    )
    .await;
    let attempts = shown["attempts"].as_array().expect("attempt list");
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0]["attempt_key"], attempt_key);
    assert_eq!(attempts[0]["fixed"], json!(["startup succeeds"]));
    assert_eq!(attempts[0]["missed"], json!(["readiness under one second"]));
    assert_eq!(attempts[0]["unresolved"], json!([]));
    assert_eq!(
        attempts[0]["outcomes"][0]["score"],
        json!({"passed": 3, "total": 4})
    );
    assert_eq!(attempts[0]["provenance"], "same");
    assert_eq!(shown["latest"]["score"], json!({"passed": 3, "total": 4}));
    assert_eq!(shown["latest"]["provenance"], "same");
    assert_eq!(
        shown["latest"]["outcome_key"],
        attempts[0]["outcomes"][0]["outcome_key"]
    );
    assert_eq!(shown["attempts_truncated"], false);

    let refusal = call_error(
        tool.as_ref(),
        json!({"action": "outcome", "attempt_key": "no-such-attempt"}),
        None,
    )
    .await;
    assert!(refusal.contains("no attempt"), "{refusal}");
}

#[nuclei::test]
async fn merge_keeps_every_attempt_and_refuses_cycles() {
    let db = AgentHome::start("memory-merge").await;
    let tool = memory_tool(&db).await;
    let request = ClaimedRequest::client_signed(&db.home, &db.binding)
        .ids("request-memory-merge", "session-memory-merge")
        .drive(Stage::Executing)
        .await;
    let runtime = runtime_for(&db, &request);

    let left = open(tool.as_ref(), "the cache key ignores the tenant").await;
    let right = open(tool.as_ref(), "the cache returns another tenant's row").await;
    let third = open(tool.as_ref(), "the index is stale").await;

    let bare = call(
        tool.as_ref(),
        json!({
            "action": "attempt",
            "problem_key": third["problem_key"],
            "what": "restart the indexer"
        }),
        Some(runtime.clone()),
    )
    .await;
    let bare_key = bare["attempt_key"].as_str().expect("bare attempt key");
    let bare_outcome = call(
        tool.as_ref(),
        json!({"action": "outcome", "attempt_key": bare_key, "passed": 0, "total": 0}),
        Some(runtime.clone()),
    )
    .await;
    assert!(bare_outcome["outcome_key"].is_string());
    let bare_rows = rows(
        &db,
        &format!(
            "{{AgentMemoryAttempt(filter: {{attempt_key: {{_eq: \"{}\"}}}}) {{ predicted }}}}",
            escape_graphql_string(bare_key),
        ),
    )
    .await;
    assert_eq!(bare_rows[0]["predicted"], Value::Null);
    let bare_outcomes = rows(
        &db,
        &format!(
            "{{AgentMemoryOutcome(filter: {{attempt_key: {{_eq: \"{}\"}}}}) {{ fixed missed }}}}",
            escape_graphql_string(bare_key),
        ),
    )
    .await;
    assert_eq!(bare_outcomes[0]["fixed"], Value::Null);
    assert_eq!(bare_outcomes[0]["missed"], Value::Null);

    for (problem, what) in [
        (&left, "include the tenant in the key"),
        (&right, "include the tenant in the lookup"),
    ] {
        let attempt = call(
            tool.as_ref(),
            json!({
                "action": "attempt",
                "problem_key": problem["problem_key"],
                "what": what,
                "predicted": ["no cross-tenant hit"]
            }),
            Some(runtime.clone()),
        )
        .await;
        assert!(attempt["attempt_key"].is_string());
    }

    let merged = call(
        tool.as_ref(),
        json!({
            "action": "merge",
            "from": left["problem_key"],
            "to": right["problem_key"]
        }),
        Some(runtime.clone()),
    )
    .await;
    assert_eq!(merged["decision"], "admitted");
    assert_eq!(merged["merges"], 1);

    let shown = call(
        tool.as_ref(),
        json!({"action": "problem", "problem_key": right["problem_key"]}),
        None,
    )
    .await;
    assert_eq!(shown["attempts"].as_array().expect("attempts").len(), 2);
    assert_eq!(shown["merged"], json!([left["problem_key"]]));

    let aliases = rows(
        &db,
        "{AgentMemoryAlias { _docID from_problem_key to_problem_key }}",
    )
    .await;
    assert_eq!(aliases.len(), 1);
    assert_parented(
        &db,
        "AgentMemoryAlias",
        aliases[0]["_docID"].as_str().expect("alias document"),
    )
    .await;
    let guards = rows(&db, "{AgentMemoryAliasGuard { agent_did merges }}").await;
    assert_eq!(guards.len(), 1);
    assert_eq!(guards[0]["merges"], 1);

    for (from, to, decision) in [
        (
            &left["problem_key"],
            &right["problem_key"],
            "already_merged",
        ),
        (&right["problem_key"], &left["problem_key"], "closes_cycle"),
        (&right["problem_key"], &right["problem_key"], "same_key"),
    ] {
        let refusal = call(
            tool.as_ref(),
            json!({"action": "merge", "from": from, "to": to}),
            Some(runtime.clone()),
        )
        .await;
        assert_eq!(refusal["decision"], decision, "{refusal}");
        assert!(refusal["message"].is_string());
    }

    let admitted = call(
        tool.as_ref(),
        json!({"action": "merge", "from": third["problem_key"], "to": right["problem_key"]}),
        Some(runtime.clone()),
    )
    .await;
    assert_eq!(admitted["decision"], "admitted", "{admitted}");
    assert_eq!(admitted["merges"], 2);

    let refused = call(
        tool.as_ref(),
        json!({"action": "merge", "from": "missing", "to": right["problem_key"]}),
        Some(runtime),
    )
    .await;
    assert_eq!(refused["decision"], "unknown_key");
    assert!(refused["message"].is_string());
}

#[nuclei::test]
async fn facts_are_remembered_searched_parented_and_forgotten() {
    let db = AgentHome::start("memory-facts").await;
    let tool = memory_tool(&db).await;
    let request = ClaimedRequest::client_signed(&db.home, &db.binding)
        .ids("request-memory-facts", "session-memory-facts")
        .drive(Stage::Executing)
        .await;
    let runtime = runtime_for(&db, &request);

    let text = "run the migration before the first database read";
    let first = call(
        tool.as_ref(),
        json!({"action": "remember", "text": text, "kind": "rule"}),
        Some(runtime.clone()),
    )
    .await;
    let memory_key = first["stored"][0]["memory_key"]
        .as_str()
        .expect("memory_key")
        .to_owned();

    let again = call(
        tool.as_ref(),
        json!({"action": "remember", "text": text, "kind": "rule"}),
        Some(runtime.clone()),
    )
    .await;
    assert_eq!(again["stored"][0]["memory_key"], memory_key);

    let stored = rows(&db, "{AgentMemory { _docID memory_key kind }}").await;
    assert_eq!(
        stored.len(),
        1,
        "remembering the same text twice stored one row"
    );
    assert_eq!(stored[0]["kind"], "rule");
    assert_parented(
        &db,
        "AgentMemory",
        stored[0]["_docID"].as_str().expect("memory document"),
    )
    .await;

    let query = "a startup database read needs the migration";
    let found = call(
        tool.as_ref(),
        json!({"action": "search", "query": query}),
        Some(runtime.clone()),
    )
    .await;
    assert_ne!(found["ranking"], "none", "{found}");
    assert!(
        found["hits"]
            .as_array()
            .expect("hits")
            .iter()
            .any(|hit| hit["memory_key"].as_str() == Some(memory_key.as_str())),
        "the paraphrase finds the rule: {found}"
    );

    let forgotten = call(
        tool.as_ref(),
        json!({"action": "forget", "memory_key": memory_key}),
        Some(runtime.clone()),
    )
    .await;
    assert_eq!(forgotten["forgotten"], 1);

    let after = call(
        tool.as_ref(),
        json!({"action": "search", "query": query}),
        Some(runtime.clone()),
    )
    .await;
    assert!(
        after["hits"]
            .as_array()
            .expect("hits")
            .iter()
            .all(|hit| hit["memory_key"].as_str() != Some(memory_key.as_str())),
        "the forgotten rule is gone: {after}"
    );

    let restored = call(
        tool.as_ref(),
        json!({"action": "remember", "text": text, "kind": "rule"}),
        Some(runtime.clone()),
    )
    .await;
    assert_eq!(restored["stored"][0]["memory_key"], memory_key);

    let found_again = call(
        tool.as_ref(),
        json!({"action": "search", "query": query}),
        Some(runtime),
    )
    .await;
    assert!(
        found_again["hits"]
            .as_array()
            .expect("hits")
            .iter()
            .any(|hit| hit["memory_key"].as_str() == Some(memory_key.as_str())),
        "the restored rule is found again: {found_again}"
    );
}

#[nuclei::test]
async fn problems_index_pages_and_states_truncation() {
    let db = AgentHome::start("memory-problems-page").await;
    let tool = memory_tool(&db).await;
    for name in ["one failure", "two failures", "three failures"] {
        open(tool.as_ref(), name).await;
    }

    let first = call(
        tool.as_ref(),
        json!({"action": "problems", "limit": 2}),
        None,
    )
    .await;
    assert_eq!(first["problems"].as_array().expect("problems").len(), 2);
    assert_eq!(first["next_cursor"], "2");
    assert_eq!(first["attempts_truncated"], false);

    let second = call(
        tool.as_ref(),
        json!({"action": "problems", "limit": 2, "cursor": first["next_cursor"]}),
        None,
    )
    .await;
    assert_eq!(second["problems"].as_array().expect("problems").len(), 1);
    assert_eq!(second["next_cursor"], Value::Null);
    let refused = call_error(
        tool.as_ref(),
        json!({"action": "problems", "cursor": "not-a-cursor"}),
        None,
    )
    .await;
    assert!(
        refused.contains("cursor must be the next_cursor"),
        "{refused}"
    );
    let refused = call_error(
        tool.as_ref(),
        json!({
            "action": "problem",
            "problem_key": first["problems"][0]["problem_key"],
            "cursor": "not-a-cursor"
        }),
        None,
    )
    .await;
    assert!(
        refused.contains("cursor must be the next_cursor"),
        "{refused}"
    );
    for entry in first["problems"]
        .as_array()
        .expect("problems")
        .iter()
        .chain(second["problems"].as_array().expect("problems"))
    {
        assert_eq!(entry["attempts"], 0);
        assert_eq!(entry["unresolved"], 0);
        assert_eq!(entry["provenance_flags"], json!([]));
    }
}

async fn record_recall_experience(
    db: &AgentHome,
    tool: &dyn ToolDyn,
) -> (CurrentToolRuntimeContext, Value, Value) {
    let mut request = ClaimedRequest::client_signed(&db.home, &db.binding)
        .ids("request-memory-recall", "session-memory-recall")
        .drive(Stage::Admitted)
        .await;
    request
        .lifecycle
        .set_executed_inference(ExecutedInferenceSettings {
            model_name: "recorded-model".to_owned(),
            reasoning_effort: None,
            service_tier: None,
            inference_profile_id: None,
            runtime_generation: None,
        });
    assert!(
        matches!(
            request
                .lifecycle
                .claim_with_identity()
                .await
                .expect("claim"),
            ClaimOutcome::Claimed
        ),
        "the request is claimed with its executed setting"
    );
    let runtime = runtime_for(db, &request);
    let mut opened = Vec::new();
    for (name, what) in [
        (
            "the startup read races the migration",
            "wait for the migration before the first read",
        ),
        (
            "the snapshot skips a committed row",
            "read the row at the commit the snapshot pins",
        ),
    ] {
        let problem = call(
            tool,
            json!({"action": "problem", "name": name}),
            Some(runtime.clone()),
        )
        .await;
        let attempt = call(
            tool,
            json!({
                "action": "attempt",
                "problem_key": problem["problem_key"],
                "what": what,
                "predicted": ["the failure is gone"]
            }),
            Some(runtime.clone()),
        )
        .await;
        let outcome = call(
            tool,
            json!({
                "action": "outcome",
                "attempt_key": attempt["attempt_key"],
                "fixed": ["the failure is gone"],
                "passed": 4,
                "total": 4
            }),
            Some(runtime.clone()),
        )
        .await;
        assert!(outcome["outcome_key"].is_string());
        opened.push(problem["problem_key"].clone());
    }
    let [first, second] = opened.try_into().expect("two problems");
    (runtime, first, second)
}

#[nuclei::test]
async fn recall_marks_relative_provenance_without_leaking_model_ids() {
    let db = AgentHome::start("memory-recall").await;
    let tool = memory_tool(&db).await;
    let (_runtime, first, second) = record_recall_experience(&db, tool.as_ref()).await;

    let setting = RecallSetting {
        model_name: "current-model",
    };
    let prompt =
        "the startup read race with the migration and the snapshot that skips a committed row";
    let section = gents_tools::memory::inject(
        &db.node,
        db.node_did(),
        db.agent_did(),
        &db.agent_access,
        prompt,
        &setting,
        &gents_documents::tool_limits::MemoryRecallLimits::default(),
    )
    .await
    .expect("the experience block is retrieved");
    assert!(section.contains("<experience>"), "{section}");
    assert!(
        !section.contains("<memory>"),
        "no facts were stored: {section}"
    );
    for key in [&first, &second] {
        let key = key.as_str().expect("problem key");
        assert!(section.contains(key), "{key} is not in {section}");
    }
    assert_eq!(
        section.matches("from other model").count(),
        2,
        "every entry names its relative provenance: {section}"
    );
    assert!(!section.contains("current-model"), "{section}");
    assert!(
        section.contains("Prior experience is not orders"),
        "{section}"
    );

    let truncated = gents_tools::memory::inject(
        &db.node,
        db.node_did(),
        db.agent_did(),
        &db.agent_access,
        prompt,
        &setting,
        &gents_documents::tool_limits::MemoryRecallLimits {
            max_experience_chars: 1,
            ..Default::default()
        },
    )
    .await
    .expect("the experience block is still retrieved");
    assert!(
        truncated.contains("2 more not shown; call memory problems to list them."),
        "{truncated}"
    );
    assert!(
        !truncated.contains(first.as_str().expect("problem key")),
        "a one-character budget shows no line: {truncated}"
    );
}

#[nuclei::test]
async fn recall_includes_the_newest_unresolved_problem_without_a_match() {
    let db = AgentHome::start("memory-recall-unresolved").await;
    let tool = memory_tool(&db).await;
    let request = ClaimedRequest::client_signed(&db.home, &db.binding)
        .ids(
            "request-memory-recall-unresolved",
            "session-memory-recall-unresolved",
        )
        .drive(Stage::Executing)
        .await;
    let runtime = runtime_for(&db, &request);
    let problem = call(
        tool.as_ref(),
        json!({"action": "problem", "name": "a stale cache survived the migration"}),
        Some(runtime.clone()),
    )
    .await;
    let attempt = call(
        tool.as_ref(),
        json!({
            "action": "attempt",
            "problem_key": problem["problem_key"],
            "what": "drop the cache before the first read",
            "predicted": ["the stale read is gone"]
        }),
        Some(runtime.clone()),
    )
    .await;
    assert!(attempt["attempt_key"].is_string(), "{attempt}");

    let setting = RecallSetting {
        model_name: "current-model",
    };
    let section = gents_tools::memory::inject(
        &db.node,
        db.node_did(),
        db.agent_did(),
        &db.agent_access,
        "an unrelated question about widget ordering",
        &setting,
        &gents_documents::tool_limits::MemoryRecallLimits::default(),
    )
    .await
    .expect("the experience block is retrieved");
    let key = problem["problem_key"].as_str().expect("problem key");
    assert!(section.contains(key), "{key} is not in {section}");
    assert!(section.contains("unresolved 1"), "{section}");
}

#[nuclei::test]
async fn an_over_long_attempt_input_is_refused() {
    let db = AgentHome::start("memory-bounds").await;
    let tool = memory_tool(&db).await;
    let request = ClaimedRequest::client_signed(&db.home, &db.binding)
        .ids("request-memory-bounds", "session-memory-bounds")
        .drive(Stage::Executing)
        .await;
    let runtime = runtime_for(&db, &request);
    let error = call_error(
        tool.as_ref(),
        json!({
            "action": "attempt",
            "new_problem": "a bounded input",
            "what": "x".repeat(4097),
            "rationale": "why"
        }),
        Some(runtime),
    )
    .await;
    assert!(error.contains("exceeds 4096 characters"), "{error}");
    let stored = rows(&db, "{AgentMemoryAttempt { attempt_key }}").await;
    assert!(stored.is_empty(), "nothing is stored: {stored:?}");
}

#[nuclei::test]
async fn recall_renders_nothing_without_experience_rows() {
    let db = AgentHome::start("memory-recall-empty").await;
    let tool = memory_tool(&db).await;
    let request = ClaimedRequest::client_signed(&db.home, &db.binding)
        .ids("request-memory-recall-empty", "session-memory-recall-empty")
        .drive(Stage::Executing)
        .await;
    let runtime = runtime_for(&db, &request);
    let text = "the startup read races the migration";
    call(
        tool.as_ref(),
        json!({"action": "remember", "text": text, "kind": "rule"}),
        Some(runtime.clone()),
    )
    .await;

    let setting = RecallSetting {
        model_name: "current-model",
    };
    let section = gents_tools::memory::inject(
        &db.node,
        db.node_did(),
        db.agent_did(),
        &db.agent_access,
        text,
        &setting,
        &gents_documents::tool_limits::MemoryRecallLimits::default(),
    )
    .await
    .expect("the fact is retrieved");
    assert!(section.contains("<memory>"), "{section}");
    assert!(!section.contains("<experience>"), "{section}");
}

#[nuclei::test]
async fn an_outcome_needs_both_counts_or_neither() {
    let db = AgentHome::start("memory-outcome-counts").await;
    let tool = memory_tool(&db).await;
    let request = ClaimedRequest::client_signed(&db.home, &db.binding)
        .ids(
            "request-memory-outcome-counts",
            "session-memory-outcome-counts",
        )
        .drive(Stage::Executing)
        .await;
    let runtime = runtime_for(&db, &request);
    let problem = open(tool.as_ref(), "the retry budget is ignored").await;
    let attempt = call(
        tool.as_ref(),
        json!({
            "action": "attempt",
            "problem_key": problem["problem_key"],
            "what": "read the retry budget before the first call"
        }),
        Some(runtime.clone()),
    )
    .await;

    for (counts, expected) in [
        (json!({"passed": 1}), "outcome needs both passed and total"),
        (json!({"total": 2}), "outcome needs both passed and total"),
        (
            json!({"passed": 2, "total": 1}),
            "outcome passed cannot exceed total",
        ),
    ] {
        let mut args = json!({"action": "outcome", "attempt_key": attempt["attempt_key"]});
        args.as_object_mut()
            .expect("outcome args")
            .extend(counts.as_object().expect("counts").clone());
        let refused = call_error(tool.as_ref(), args, Some(runtime.clone())).await;
        assert!(refused.contains(expected), "{expected}: {refused}");
    }
    let stored = rows(&db, "{AgentMemoryOutcome { _docID }}").await;
    assert!(
        stored.is_empty(),
        "a refused outcome stores nothing: {stored:?}"
    );

    let outcome = call(
        tool.as_ref(),
        json!({
            "action": "outcome",
            "attempt_key": attempt["attempt_key"],
            "fixed": ["startup succeeds"]
        }),
        Some(runtime.clone()),
    )
    .await;
    let shown = call(
        tool.as_ref(),
        json!({"action": "problem", "problem_key": problem["problem_key"]}),
        Some(runtime.clone()),
    )
    .await;
    assert_eq!(shown["latest"]["outcome_key"], outcome["outcome_key"]);
    assert!(
        shown["latest"]["score"].is_null(),
        "an unscored outcome is still the latest, not no outcome: {shown}"
    );

    let untouched = open(tool.as_ref(), "an unrelated failure").await;
    let shown = call(
        tool.as_ref(),
        json!({"action": "problem", "problem_key": untouched["problem_key"]}),
        Some(runtime),
    )
    .await;
    assert_eq!(
        shown["latest"],
        Value::Null,
        "no outcome stays null: {shown}"
    );
}

#[nuclei::test]
async fn a_replayed_attempt_and_outcome_keep_one_row_each() {
    let db = AgentHome::start("memory-replay").await;
    let tool = memory_tool(&db).await;
    let request = ClaimedRequest::client_signed(&db.home, &db.binding)
        .ids("request-memory-replay", "session-memory-replay")
        .drive(Stage::Executing)
        .await;
    let runtime = runtime_for(&db, &request);
    let problem = open(tool.as_ref(), "the lock is taken twice").await;
    let attempt_args = json!({
        "action": "attempt",
        "problem_key": problem["problem_key"],
        "what": "take the lock once per request",
        "predicted": ["no double lock"]
    });

    let first = call(tool.as_ref(), attempt_args.clone(), Some(runtime.clone())).await;
    let second = call(tool.as_ref(), attempt_args.clone(), Some(runtime.clone())).await;
    assert_eq!(first["attempt_key"], second["attempt_key"]);
    let rederived = call(
        tool.as_ref(),
        json!({
            "action": "attempt",
            "problem_key": problem["problem_key"],
            "what": "take the lock once per request, before the read",
            "predicted": ["no double lock"]
        }),
        Some(runtime.clone()),
    )
    .await;
    assert_eq!(
        first["attempt_key"], rederived["attempt_key"],
        "the change's own content is not part of the attempt's identity"
    );
    assert_eq!(rows(&db, "{AgentMemoryAttempt { _docID }}").await.len(), 1);

    let outcome_args = json!({
        "action": "outcome",
        "attempt_key": first["attempt_key"],
        "passed": 1,
        "total": 1,
        "note": "the lock was taken once"
    });
    let first_outcome = call(tool.as_ref(), outcome_args.clone(), Some(runtime.clone())).await;
    let second_outcome = call(tool.as_ref(), outcome_args, Some(runtime)).await;
    assert_eq!(
        first_outcome["outcome_key"], second_outcome["outcome_key"],
        "a replayed outcome keeps its key"
    );
    assert_eq!(rows(&db, "{AgentMemoryOutcome { _docID }}").await.len(), 1);
    assert_eq!(rows(&db, "{AgentMemoryAttempt { _docID }}").await.len(), 1);
}

#[nuclei::test]
async fn an_outcome_without_a_request_keys_on_its_content() {
    let db = AgentHome::start("memory-outcome-no-request").await;
    let tool = memory_tool(&db).await;
    let request = ClaimedRequest::client_signed(&db.home, &db.binding)
        .ids("request-memory-no-request", "session-memory-no-request")
        .drive(Stage::Executing)
        .await;
    let problem = open(tool.as_ref(), "the cache outlives the request").await;
    let attempt = call(
        tool.as_ref(),
        json!({
            "action": "attempt",
            "problem_key": problem["problem_key"],
            "what": "drop the cache with the request"
        }),
        Some(runtime_for(&db, &request)),
    )
    .await;
    let outcome = json!({
        "action": "outcome",
        "attempt_key": attempt["attempt_key"],
        "note": "the cache was cleared"
    });
    let first = call(tool.as_ref(), outcome.clone(), None).await;
    let second = call(tool.as_ref(), outcome, None).await;
    assert_eq!(
        first["outcome_key"], second["outcome_key"],
        "without a request the same content keeps its key"
    );
    let edited = call(
        tool.as_ref(),
        json!({
            "action": "outcome",
            "attempt_key": attempt["attempt_key"],
            "note": "the cache was cleared and its key dropped"
        }),
        None,
    )
    .await;
    assert_ne!(
        first["outcome_key"], edited["outcome_key"],
        "without a request different content is a different outcome"
    );
    assert_eq!(rows(&db, "{AgentMemoryOutcome { _docID }}").await.len(), 2);
}

#[nuclei::test]
async fn memory_list_reports_truncation_and_limit_capping() {
    let db = AgentHome::start("memory-list-truncation").await;
    let tool = memory_tool(&db).await;
    let request = ClaimedRequest::client_signed(&db.home, &db.binding)
        .ids("request-memory-list-trunc", "session-memory-list-trunc")
        .drive(Stage::Executing)
        .await;
    let runtime = runtime_for(&db, &request);

    call(
        tool.as_ref(),
        json!({
            "action": "remember",
            "texts": ["fact alpha", "fact beta", "fact gamma"]
        }),
        Some(runtime),
    )
    .await;

    let truncated = call(tool.as_ref(), json!({"action": "list", "limit": 2}), None).await;
    assert_eq!(
        truncated["hits"].as_array().unwrap().len(),
        2,
        "{truncated}"
    );
    assert_eq!(truncated["truncated"], json!(true), "{truncated}");
    assert!(truncated.get("limit_capped").is_none(), "{truncated}");

    let exact = call(tool.as_ref(), json!({"action": "list", "limit": 3}), None).await;
    assert_eq!(exact["hits"].as_array().unwrap().len(), 3, "{exact}");
    assert_eq!(exact["truncated"], json!(false), "{exact}");
    assert!(exact.get("limit_capped").is_none(), "{exact}");

    let capped = call(
        tool.as_ref(),
        json!({
            "action": "list",
            "limit": gents_documents::tool_limits::MAX_MEMORY_TOP_K + 10
        }),
        None,
    )
    .await;
    assert_eq!(capped["hits"].as_array().unwrap().len(), 3, "{capped}");
    assert_eq!(capped["truncated"], json!(false), "{capped}");
    assert_eq!(capped["limit_capped"], json!(true), "{capped}");
    assert_eq!(
        capped["max_limit"],
        json!(gents_documents::tool_limits::MAX_MEMORY_TOP_K),
        "{capped}"
    );
}
