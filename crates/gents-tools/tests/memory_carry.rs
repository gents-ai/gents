use std::collections::BTreeMap;

use gents_loop::tool::ToolCallEnvelope;
use gents_loop::tool::ToolDyn;
use gents_loop::tool_call_lifecycle::runtime::{
    CurrentToolRuntimeContext, ToolRequestIdentity, ToolScopeEntry,
};
use gents_protocol::agent_identity::AgentIdentityBinding;
use gents_protocol::document_query::{
    fields::{agent_memory, agent_memory_problem},
    Filter, Query, QuerySet, Selection,
};
use gents_protocol::operations::StringUpdate;
use gents_session::test_support::{AgentHome, ClaimedRequest, Stage};
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;
use gents_tools::surface::SelfConfigProcessCeiling;
use nuclei::sync::CancellationToken;
use serde_json::{json, Value};

async fn agent_tool(db: &AgentHome, binding: &AgentIdentityBinding) -> Box<dyn ToolDyn> {
    let identity = db.home.resolve_agent(binding);
    gents_tools::memory::build_memory_tool(
        db.node.clone(),
        db.node_identity.did().to_owned(),
        binding.agent_did.clone(),
        identity.as_ref(),
    )
    .await
    .expect("build the memory tool")
}

fn runtime_for(
    _db: &AgentHome,
    agent_did: &str,
    request: &ClaimedRequest,
) -> CurrentToolRuntimeContext {
    let row = request.lifecycle.request();
    let entry = ToolScopeEntry {
        identity: Some(ToolRequestIdentity::new(
            None,
            None,
            Some(agent_did.to_owned()),
            Some(row.request_id.clone()),
        )),
        deadline_at: None,
        cancellation_token: CancellationToken::new(),
        workspace_cwd: None,
        live_output: None,
        session_id: Some(row.session_id.clone()),
        correlation: Some("memory-carry-test-call".to_owned()),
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

async fn count(db: &AgentHome, collection: &str) -> usize {
    rows(
        db,
        &format!(
            "{{{collection}(filter: {{agent_did: {{_eq: \"{}\"}}}}) {{ _docID }}}}",
            escape_graphql_string(db.agent_did()),
        ),
    )
    .await
    .len()
}

async fn user_agent_doc(db: &AgentHome, agent_did: &str) -> String {
    let value = db
        .user_access
        .execute(&format!(
            "{{Agent(filter: {{agent_did: {{_eq: \"{}\"}}}}, limit: 1) {{ _docID }}}}",
            escape_graphql_string(agent_did),
        ))
        .await
        .expect("the User reads the agent document");
    value
        .pointer("/data/Agent/0/_docID")
        .and_then(Value::as_str)
        .expect("the agent document id")
        .to_owned()
}

async fn agent_doc(db: &AgentHome, agent_did: &str) -> String {
    let value = db
        .agent_access
        .execute(&format!(
            "{{Agent(filter: {{agent_did: {{_eq: \"{}\"}}}}, limit: 1) {{ _docID }}}}",
            escape_graphql_string(agent_did),
        ))
        .await
        .expect("the agent document is readable");
    value
        .pointer("/data/Agent/0/_docID")
        .and_then(Value::as_str)
        .expect("the agent document id")
        .to_owned()
}

async fn assert_parented(db: &AgentHome, collection: &str, doc_id: &str) {
    let agent_doc = agent_doc(db, db.agent_did()).await;
    let value = db
        .agent_access
        .execute(&format!(
            "{{{collection}(filter: {{_docID: {{_eq: \"{}\"}}}}, limit: 1) {{ _agentID }}}}",
            escape_graphql_string(doc_id),
        ))
        .await
        .expect("the memory row is readable");
    let stored = value
        .pointer(&format!("/data/{collection}/0/_agentID"))
        .and_then(Value::as_str);
    assert_eq!(
        stored,
        Some(agent_doc.as_str()),
        "{collection} {doc_id} does not name the Agent document"
    );
}

async fn open(tool: &dyn ToolDyn, name: &str) -> Value {
    call(tool, json!({"action": "problem", "name": name}), None).await
}

struct Source {
    binding: AgentIdentityBinding,
    tool: Box<dyn ToolDyn>,
    merged: Value,
    attempt: Value,
    outcome: Value,
}

async fn seed_source(db: &AgentHome, source: &AgentIdentityBinding) -> Source {
    let tool = agent_tool(db, source).await;
    let problem = open(tool.as_ref(), "worker timeout").await;
    let merged = open(tool.as_ref(), "startup race").await;
    let request = ClaimedRequest::client_signed(&db.home, source)
        .ids("request-memory-carry-source", "session-memory-carry-source")
        .drive(Stage::Executing)
        .await;
    let runtime = runtime_for(db, &source.agent_did, &request);
    let attempt = call(
        tool.as_ref(),
        json!({
            "action": "attempt",
            "problem_key": problem["problem_key"],
            "what": "warm the pool before the first request",
            "rationale": "the first request pays for pool creation",
            "predicted": ["startup under one second"],
            "accepted": true
        }),
        Some(runtime.clone()),
    )
    .await;
    let outcome = call(
        tool.as_ref(),
        json!({
            "action": "outcome",
            "attempt_key": attempt["attempt_key"],
            "fixed": ["startup under one second"],
            "missed": [],
            "passed": 3,
            "total": 3,
            "note": "the warm pool held"
        }),
        Some(runtime.clone()),
    )
    .await;
    let merged_report = call(
        tool.as_ref(),
        json!({"action": "merge", "from": merged["problem_key"], "to": problem["problem_key"]}),
        None,
    )
    .await;
    assert_eq!(merged_report["decision"], "admitted", "{merged_report}");
    call(
        tool.as_ref(),
        json!({"action": "remember", "text": "warm the worker pool before serving", "kind": "fact"}),
        Some(runtime),
    )
    .await;
    Source {
        binding: source.clone(),
        tool,
        merged,
        attempt,
        outcome,
    }
}

#[nuclei::test]
async fn carry_refuses_without_a_share_and_unshare_revokes_it() {
    let db = AgentHome::start("memory-carry-refused").await;
    let source_binding = db
        .create_agent(
            "Carry source",
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await;
    let source = seed_source(&db, &source_binding).await;
    let caller = agent_tool(&db, &db.binding).await;

    let refused = call_error(
        caller.as_ref(),
        json!({"action": "carry", "from_agent": source.binding.agent_did}),
        None,
    )
    .await;
    assert!(refused.contains("has not shared memory"), "{refused}");
    assert!(refused.contains("memory share"), "{refused}");
    for collection in [
        "AgentMemoryProblem",
        "AgentMemoryAttempt",
        "AgentMemoryOutcome",
        "AgentMemoryAlias",
        "AgentMemory",
    ] {
        assert_eq!(
            count(&db, collection).await,
            0,
            "{collection} stored a row without a share"
        );
    }

    call(
        source.tool.as_ref(),
        json!({"action": "share", "to_agent": db.agent_did()}),
        None,
    )
    .await;
    let carried = call(
        caller.as_ref(),
        json!({"action": "carry", "from_agent": source.binding.agent_did}),
        None,
    )
    .await;
    assert_eq!(carried["stored"]["problems"], 2, "{carried}");

    call(
        source.tool.as_ref(),
        json!({"action": "unshare", "to_agent": db.agent_did()}),
        None,
    )
    .await;
    let refused = call_error(
        caller.as_ref(),
        json!({"action": "carry", "from_agent": source.binding.agent_did}),
        None,
    )
    .await;
    assert!(refused.contains("has not shared memory"), "{refused}");
}

#[nuclei::test]
async fn carry_copies_once_and_lands_on_the_existing_problem() {
    let db = AgentHome::start("memory-carry").await;
    let source_binding = db
        .create_agent(
            "Carry source",
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await;
    let source = seed_source(&db, &source_binding).await;
    let caller = agent_tool(&db, &db.binding).await;
    let caller_problem = open(caller.as_ref(), "  Worker TIMEOUT ").await;

    call(
        source.tool.as_ref(),
        json!({"action": "share", "to_agent": db.agent_did()}),
        None,
    )
    .await;
    let report = call(
        caller.as_ref(),
        json!({"action": "carry", "from_agent": source.binding.agent_did}),
        None,
    )
    .await;
    assert_eq!(report["stored"]["problems"], 1, "{report}");
    assert_eq!(report["stored"]["attempts"], 1, "{report}");
    assert_eq!(report["stored"]["outcomes"], 1, "{report}");
    assert_eq!(report["stored"]["aliases"], 1, "{report}");
    assert_eq!(
        report["stored"]["facts"], 0,
        "a memory_reader reads experience only, never facts: {report}"
    );
    assert_eq!(report["next_cursor"], Value::Null, "{report}");

    let caller_did = escape_graphql_string(db.agent_did());
    let problems = rows(
        &db,
        &format!(
            "{{AgentMemoryProblem(filter: {{agent_did: {{_eq: \"{caller_did}\"}}}}) {{ _docID problem_key name carried_from source_problem_key }}}}"
        ),
    )
    .await;
    assert_eq!(
        problems.len(),
        2,
        "one source problem landed on the caller's"
    );
    let landed = problems
        .iter()
        .find(|row| row["problem_key"] == caller_problem["problem_key"])
        .expect("the existing caller problem");
    assert_eq!(landed["carried_from"], Value::Null);
    let copied = problems
        .iter()
        .find(|row| row["name"] == "startup race")
        .expect("the copied problem");
    assert_eq!(copied["carried_from"], source.binding.agent_did);
    assert_eq!(
        copied["source_problem_key"], source.merged["problem_key"],
        "the source key is kept"
    );
    assert_parented(
        &db,
        "AgentMemoryProblem",
        copied["_docID"].as_str().expect("copied problem document"),
    )
    .await;

    let attempts = rows(
        &db,
        &format!(
            "{{AgentMemoryAttempt(filter: {{agent_did: {{_eq: \"{caller_did}\"}}}}) {{ _docID attempt_key problem_key carried_from source_attempt_key provenance }}}}"
        ),
    )
    .await;
    assert_eq!(attempts.len(), 1);
    assert_eq!(
        attempts[0]["problem_key"], caller_problem["problem_key"],
        "the carried attempt cites the caller's existing problem"
    );
    assert_eq!(attempts[0]["carried_from"], source.binding.agent_did);
    assert_eq!(
        attempts[0]["source_attempt_key"],
        source.attempt["attempt_key"]
    );
    assert_eq!(
        attempts[0]["provenance"]["request_id"], "request-memory-carry-source",
        "the original provenance is kept"
    );
    assert_parented(
        &db,
        "AgentMemoryAttempt",
        attempts[0]["_docID"].as_str().expect("attempt document"),
    )
    .await;

    let index = call(caller.as_ref(), json!({"action": "problems"}), None).await;
    let entry = index["problems"]
        .as_array()
        .expect("the problem index")
        .iter()
        .find(|entry| entry["problem_key"] == caller_problem["problem_key"])
        .expect("the caller problem in its index");
    assert!(
        entry["provenance_flags"]
            .as_array()
            .expect("provenance flags")
            .iter()
            .any(|flag| flag == "unknown model and other agent"),
        "the carried attempt is flagged as another agent's with an unknown model: {entry}"
    );

    let outcomes = rows(
        &db,
        &format!(
            "{{AgentMemoryOutcome(filter: {{agent_did: {{_eq: \"{caller_did}\"}}}}) {{ _docID outcome_key attempt_key carried_from source_outcome_key }}}}"
        ),
    )
    .await;
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0]["carried_from"], source.binding.agent_did);
    assert_eq!(
        outcomes[0]["source_outcome_key"],
        source.outcome["outcome_key"]
    );
    assert_eq!(outcomes[0]["attempt_key"], attempts[0]["attempt_key"]);
    assert_parented(
        &db,
        "AgentMemoryOutcome",
        outcomes[0]["_docID"].as_str().expect("outcome document"),
    )
    .await;

    let aliases = rows(
        &db,
        &format!(
            "{{AgentMemoryAlias(filter: {{agent_did: {{_eq: \"{caller_did}\"}}}}) {{ _docID from_problem_key to_problem_key }}}}"
        ),
    )
    .await;
    assert_eq!(aliases.len(), 1);
    assert_eq!(
        aliases[0]["from_problem_key"], copied["problem_key"],
        "the alias's source key is translated too"
    );
    assert_eq!(aliases[0]["to_problem_key"], landed["problem_key"]);
    assert_parented(
        &db,
        "AgentMemoryAlias",
        aliases[0]["_docID"].as_str().expect("alias document"),
    )
    .await;

    let facts = rows(
        &db,
        &format!(
            "{{AgentMemory(filter: {{agent_did: {{_eq: \"{caller_did}\"}}}}) {{ _docID text agent_did }}}}"
        ),
    )
    .await;
    assert!(
        facts.is_empty(),
        "a memory_reader grant carries no facts: {facts:?}"
    );

    let again = call(
        caller.as_ref(),
        json!({"action": "carry", "from_agent": source.binding.agent_did}),
        None,
    )
    .await;
    for (collection, stored) in [
        ("problems", again["stored"]["problems"].clone()),
        ("attempts", again["stored"]["attempts"].clone()),
        ("outcomes", again["stored"]["outcomes"].clone()),
        ("facts", again["stored"]["facts"].clone()),
    ] {
        assert_eq!(stored, json!(0), "re-running {collection} stored {stored}");
    }
    assert_eq!(
        again["stored"]["aliases"],
        json!(1),
        "an alias carried before still counts as carried, not refused: {again}"
    );
    assert!(
        again["aliases_refused"]
            .as_array()
            .expect("the carry lists refused aliases")
            .is_empty(),
        "an alias carried before counts as carried, not refused: {again}"
    );
    assert!(
        again["unparsable"]
            .as_object()
            .expect("the page states unparsable rows")
            .values()
            .all(|count| count == &json!(0)),
        "every fetched row parsed: {again}"
    );
    assert_eq!(count(&db, "AgentMemoryProblem").await, 2);
    assert_eq!(count(&db, "AgentMemoryAttempt").await, 1);
    assert_eq!(count(&db, "AgentMemoryOutcome").await, 1);
    assert_eq!(count(&db, "AgentMemoryAlias").await, 1);
    assert_eq!(count(&db, "AgentMemory").await, 0);
}

async fn set_memory_for_agent(db: &AgentHome, agent_did: &str, enabled: bool) {
    let node_did = db.node_did().to_owned();
    let agent_did = agent_did.to_owned();
    db.user_access
        .transact_write("test.set_memory", move |txn| {
            let node_did = node_did.clone();
            let agent_did = agent_did.clone();
            Box::pin(async move {
                let mut tools =
                    gents_documents::load_agent_tools_in_txn(txn, &node_did, &agent_did)
                        .await?
                        .expect("agent selects a Tools document");
                tools
                    .built_ins
                    .get_or_insert_with(Default::default)
                    .enable_memory_tool = Some(enabled);
                let value = serde_json::to_value(&tools)?;
                let plan = gents_documents::DesiredStateApplyPlan::new(vec![
                    gents_documents::DesiredStateApplyDocument {
                        collection: gents_store::collection::Collection::Tools,
                        add: value.clone(),
                        update: value,
                    },
                ])?;
                gents_documents::apply_desired_state_plan(
                    txn,
                    &plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .expect("updating memory setting on the agent succeeds");
}

#[nuclei::test]
async fn cloning_a_memory_disabled_agent_does_not_share_memory() {
    let db = AgentHome::start("memory-carry-clone-disabled").await;
    let source_binding = db
        .create_agent(
            "Disabled source",
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await;
    set_memory_for_agent(&db, &source_binding.agent_did, false).await;
    let profile = db
        .user_access
        .execute(&format!(
            "{{Agent(filter: {{agent_did: {{_eq: \"{}\"}}}}, limit: 1) {{ inference_profile_id }}}}",
            escape_graphql_string(&source_binding.agent_did),
        ))
        .await
        .expect("the User reads the source agent")
        .pointer("/data/Agent/0/inference_profile_id")
        .and_then(Value::as_str)
        .expect("the source profile")
        .to_owned();

    let clone_binding = db.provision_agent().await;
    let receipt = gents_tools::builtin::self_config::apply_agent(
        &db.user_access,
        db.node_did(),
        &gents_tools::builtin::self_config::ConfigureAgentParams {
            action: "clone".to_owned(),
            identity_binding: Some(clone_binding.clone()),
            clone_from: Some(source_binding.agent_did.clone()),
            display_name: StringUpdate::Set("Disabled clone".to_owned()),
            profile_id: StringUpdate::Set(profile),
            ..Default::default()
        },
        &SelfConfigProcessCeiling::default(),
    )
    .await
    .expect("the User clones the memory-disabled source agent");
    assert!(
        receipt.memory.is_none(),
        "a clone of a memory-disabled agent emits no memory share: {:?}",
        receipt.memory
    );

    let source_doc = user_agent_doc(&db, &source_binding.agent_did).await;
    let edges = db
        .user_access
        .list_document_relationships("Agent", &source_doc)
        .await
        .expect("the User reads the source relationships");
    assert!(
        edges.iter().all(|edge| edge.relation != "memory_reader"),
        "a clone of a memory-disabled agent grants no memory_reader: {edges:?}"
    );
}

#[nuclei::test]
async fn cloning_grants_memory_reader_and_the_clone_carries() {
    let db = AgentHome::start("memory-carry-clone").await;
    let source_binding = db
        .create_agent(
            "Carry source",
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await;
    let _source = seed_source(&db, &source_binding).await;
    let profile = db
        .user_access
        .execute(&format!(
            "{{Agent(filter: {{agent_did: {{_eq: \"{}\"}}}}, limit: 1) {{ inference_profile_id }}}}",
            escape_graphql_string(&source_binding.agent_did),
        ))
        .await
        .expect("the User reads the source agent")
        .pointer("/data/Agent/0/inference_profile_id")
        .and_then(Value::as_str)
        .expect("the source profile")
        .to_owned();

    let clone_binding = db.provision_agent().await;
    let receipt = gents_tools::builtin::self_config::apply_agent(
        &db.user_access,
        db.node_did(),
        &gents_tools::builtin::self_config::ConfigureAgentParams {
            action: "clone".to_owned(),
            identity_binding: Some(clone_binding.clone()),
            clone_from: Some(source_binding.agent_did.clone()),
            display_name: StringUpdate::Set("Carry clone".to_owned()),
            profile_id: StringUpdate::Set(profile),
            ..Default::default()
        },
        &SelfConfigProcessCeiling::default(),
    )
    .await
    .expect("the User clones the source agent");
    let memory = receipt
        .memory
        .as_ref()
        .expect("a clone receipt names memory");
    assert_eq!(
        memory.carry_call,
        format!("memory carry from_agent={}", source_binding.agent_did)
    );

    let source_doc = user_agent_doc(&db, &source_binding.agent_did).await;
    let edges = db
        .user_access
        .list_document_relationships("Agent", &source_doc)
        .await
        .expect("the User reads the source relationships");
    assert!(
        edges.iter().any(|edge| {
            edge.relation == "memory_reader" && edge.subject.contains(&clone_binding.agent_did)
        }),
        "the clone holds memory_reader on the source: {edges:?}"
    );

    let clone_tool = agent_tool(&db, &clone_binding).await;
    let carried = call(
        clone_tool.as_ref(),
        json!({"action": "carry", "from_agent": source_binding.agent_did}),
        None,
    )
    .await;
    assert_eq!(carried["stored"]["problems"], 2, "{carried}");
    assert_eq!(carried["stored"]["facts"], 0, "{carried}");
}

async fn grant_fact_read(db: &AgentHome, source: &str, reader: &str) {
    let source_doc = user_agent_doc(db, source).await;
    let reader = identity::Did::new(reader).expect("reader did");
    db.user_access
        .add_actor_relationship("Agent", &source_doc, "memory_fact_reader", &reader)
        .await
        .expect("the User grants fact read on the source agent");
}

#[nuclei::test]
async fn facts_need_their_own_grant_before_a_carry_copies_them() {
    let db = AgentHome::start("memory-carry-facts").await;
    let source_binding = db
        .create_agent(
            "Facts source",
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await;
    let source = seed_source(&db, &source_binding).await;
    let caller = agent_tool(&db, &db.binding).await;
    call(
        source.tool.as_ref(),
        json!({"action": "share", "to_agent": db.agent_did()}),
        None,
    )
    .await;

    let refused = call(
        caller.as_ref(),
        json!({
            "action": "carry",
            "from_agent": source.binding.agent_did,
            "include_facts": true
        }),
        None,
    )
    .await;
    assert_eq!(refused["stored"]["facts"], 0, "{refused}");
    let notice = refused["facts_not_copied"]
        .as_str()
        .expect("the carry names why facts were skipped");
    assert!(notice.contains("policy grant"), "{notice}");
    assert!(notice.contains("memory_fact_reader"), "{notice}");
    assert!(
        rows(&db, "{AgentMemory { _docID }}").await.is_empty(),
        "without the grant no fact row is copied"
    );

    grant_fact_read(&db, &source.binding.agent_did, db.agent_did()).await;
    let carried = call(
        caller.as_ref(),
        json!({
            "action": "carry",
            "from_agent": source.binding.agent_did,
            "include_facts": true
        }),
        None,
    )
    .await;
    assert_eq!(carried["stored"]["facts"], 1, "{carried}");
    assert_eq!(carried["facts_not_copied"], Value::Null, "{carried}");
    let facts = rows(
        &db,
        &format!(
            "{{AgentMemory(filter: {{agent_did: {{_eq: \"{}\"}}}}) {{ _docID text carried_from source_memory_key _agentID }}}}",
            escape_graphql_string(db.agent_did()),
        ),
    )
    .await;
    assert_eq!(facts.len(), 1, "{facts:?}");
    assert_eq!(facts[0]["carried_from"], source.binding.agent_did);
    assert!(facts[0]["source_memory_key"].is_string(), "{facts:?}");
    assert_eq!(facts[0]["text"], "warm the worker pool before serving");
    assert_parented(
        &db,
        "AgentMemory",
        facts[0]["_docID"].as_str().expect("fact document"),
    )
    .await;

    let setting = gents_tools::memory::RecallSetting {
        model_name: "current-model",
    };
    let section = gents_tools::memory::inject(
        &db.node,
        db.node_did(),
        db.agent_did(),
        &db.agent_access,
        "warm the worker pool before serving",
        &setting,
        &gents_documents::tool_limits::MemoryRecallLimits::default(),
    )
    .await
    .expect("the carried fact is retrieved");
    assert!(section.contains("<memory>"), "{section}");
    assert!(
        section.contains("carried from another agent"),
        "the section marks carried provenance without leaking raw DIDs: {section}"
    );
    assert!(
        !section.contains(&source.binding.agent_did),
        "raw agent DID must not leak into memory context: {section}"
    );
}

#[nuclei::test]
async fn a_carry_pages_through_a_cursor_until_exhausted() {
    let db = AgentHome::start("memory-carry-pages").await;
    let source_binding = db
        .create_agent(
            "Paged source",
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await;
    let source = seed_source(&db, &source_binding).await;
    let caller = agent_tool(&db, &db.binding).await;
    call(
        source.tool.as_ref(),
        json!({"action": "share", "to_agent": db.agent_did()}),
        None,
    )
    .await;

    let mut cursor = Value::Null;
    let mut pages = 0;
    let mut stored = BTreeMap::new();
    loop {
        let mut args = json!({
            "action": "carry",
            "from_agent": source.binding.agent_did,
            "limit": 1
        });
        if let Some(cursor) = cursor.as_str() {
            args["cursor"] = json!(cursor);
        }
        let report = call(caller.as_ref(), args, None).await;
        pages += 1;
        for collection in ["problems", "attempts", "outcomes", "aliases", "facts"] {
            let count = report["stored"][collection].as_u64().expect("stored count");
            *stored.entry(collection).or_insert(0u64) += count;
        }
        cursor = report["next_cursor"].clone();
        if cursor.is_null() {
            break;
        }
        assert!(pages < 20, "the cursor never exhausted: {report}");
    }
    assert!(pages > 1, "a one-row page needed more than one call");
    assert_eq!(stored["problems"], 2, "{stored:?}");
    assert_eq!(stored["attempts"], 1, "{stored:?}");
    assert_eq!(stored["outcomes"], 1, "{stored:?}");
    assert_eq!(stored["aliases"], 1, "{stored:?}");
    assert_eq!(stored["facts"], 0, "{stored:?}");
    assert_eq!(count(&db, "AgentMemoryProblem").await, 2);
    assert_eq!(count(&db, "AgentMemoryAttempt").await, 1);
    assert_eq!(count(&db, "AgentMemoryOutcome").await, 1);
    assert_eq!(count(&db, "AgentMemoryAlias").await, 1);

    let again = call(
        caller.as_ref(),
        json!({"action": "carry", "from_agent": source.binding.agent_did}),
        None,
    )
    .await;
    for collection in ["problems", "attempts", "outcomes", "facts"] {
        assert_eq!(
            again["stored"][collection],
            json!(0),
            "a re-run stores no {collection}: {again}"
        );
    }
    assert_eq!(
        again["stored"]["aliases"],
        json!(1),
        "a re-run counts the alias it already carried: {again}"
    );
    assert_eq!(again["next_cursor"], Value::Null, "{again}");
}

#[nuclei::test]
async fn a_cursor_binds_its_source_and_fact_choice() {
    let db = AgentHome::start("memory-carry-cursor-binding").await;
    let source_binding = db
        .create_agent(
            "Cursor source",
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await;
    let source = seed_source(&db, &source_binding).await;
    let caller = agent_tool(&db, &db.binding).await;
    call(
        source.tool.as_ref(),
        json!({"action": "share", "to_agent": db.agent_did()}),
        None,
    )
    .await;

    let page = call(
        caller.as_ref(),
        json!({"action": "carry", "from_agent": source.binding.agent_did, "limit": 1}),
        None,
    )
    .await;
    let cursor = page["next_cursor"]
        .as_str()
        .expect("a first page of two problems has a cursor")
        .to_owned();
    let refused = call_error(
        caller.as_ref(),
        json!({
            "action": "carry",
            "from_agent": source.binding.agent_did,
            "include_facts": true,
            "cursor": cursor
        }),
        None,
    )
    .await;
    assert!(
        refused.contains("cursor belongs to a carry from")
            && refused.contains("include_facts=false"),
        "{refused}"
    );
}

#[nuclei::test]
async fn a_carried_alias_that_would_close_a_cycle_is_refused() {
    let db = AgentHome::start("memory-carry-cycle").await;
    let caller = agent_tool(&db, &db.binding).await;
    let caller_left = open(caller.as_ref(), "worker timeout").await;
    let caller_right = open(caller.as_ref(), "startup race").await;
    let merged = call(
        caller.as_ref(),
        json!({
            "action": "merge",
            "from": caller_left["problem_key"],
            "to": caller_right["problem_key"]
        }),
        None,
    )
    .await;
    assert_eq!(merged["decision"], "admitted", "{merged}");

    let source_binding = db
        .create_agent(
            "Cycle source",
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await;
    let source_tool = agent_tool(&db, &source_binding).await;
    let source_left = open(source_tool.as_ref(), "worker timeout").await;
    let source_right = open(source_tool.as_ref(), "startup race").await;
    let source_merge = call(
        source_tool.as_ref(),
        json!({
            "action": "merge",
            "from": source_right["problem_key"],
            "to": source_left["problem_key"]
        }),
        None,
    )
    .await;
    assert_eq!(source_merge["decision"], "admitted", "{source_merge}");
    call(
        source_tool.as_ref(),
        json!({"action": "share", "to_agent": db.agent_did()}),
        None,
    )
    .await;

    let carried = call(
        caller.as_ref(),
        json!({"action": "carry", "from_agent": source_binding.agent_did}),
        None,
    )
    .await;
    assert_eq!(carried["stored"]["aliases"], 0, "{carried}");
    let refused = carried["aliases_refused"]
        .as_array()
        .expect("the carry reports refused aliases");
    assert!(
        refused.iter().any(|row| row["decision"] == "closes_cycle"),
        "{carried}"
    );
    assert_eq!(
        count(&db, "AgentMemoryAlias").await,
        1,
        "the caller keeps only its own alias"
    );
}

async fn assert_source_memory_reads(
    access: &ConfigAccess,
    source: &str,
    experience_count: usize,
    fact_count: usize,
) {
    let query = QuerySet::new()
        .root(
            "experience",
            &Query::select(Selection::owned("_docID"))
                .filter(Filter::eq(agent_memory_problem::AGENT_DID, source)),
        )
        .root(
            "facts",
            &Query::select(Selection::owned("_docID"))
                .filter(Filter::eq(agent_memory::AGENT_DID, source)),
        )
        .render();
    let value = access
        .transact_readonly("test.memory.acp", move |txn| {
            let query = query.clone();
            Box::pin(async move { txn.run(&query).await })
        })
        .await
        .expect("memory queries succeed as the selected Agent");
    for (field, expected) in [("experience", experience_count), ("facts", fact_count)] {
        let rows = value["data"][field]
            .as_array()
            .unwrap_or_else(|| panic!("missing {field} query result: {value}"));
        assert_eq!(rows.len(), expected, "read visibility for {field}: {value}");
    }
}

#[nuclei::test]
async fn acp_isolates_memory_between_agents_until_granted() {
    let db = AgentHome::start("memory-unrelated").await;
    let source_binding = db
        .create_agent(
            "Private source",
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await;
    let source = seed_source(&db, &source_binding).await;
    let other_binding = db
        .create_agent(
            "Unrelated agent",
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await;
    let other_access = db.home.agent_access(&other_binding);
    let source_did = source.binding.agent_did.as_str();
    let other_did = other_binding.agent_did.as_str();
    let source_access = db.home.agent_access(&source_binding);
    assert_source_memory_reads(&source_access, source_did, 2, 1).await;
    assert_source_memory_reads(&other_access, source_did, 0, 0).await;

    let other_tool = agent_tool(&db, &other_binding).await;
    let found = call(
        other_tool.as_ref(),
        json!({"action": "search", "query": "warm the worker pool"}),
        None,
    )
    .await;
    assert!(
        found["hits"].as_array().expect("hits").is_empty(),
        "an unrelated agent finds no fact: {found}"
    );
    let problems = call(other_tool.as_ref(), json!({"action": "problems"}), None).await;
    assert!(
        problems["problems"]
            .as_array()
            .expect("problems")
            .is_empty(),
        "an unrelated agent finds no problem: {problems}"
    );

    call(
        source.tool.as_ref(),
        json!({"action": "share", "to_agent": other_did}),
        None,
    )
    .await;
    assert_source_memory_reads(&other_access, source_did, 2, 0).await;

    grant_fact_read(&db, source_did, other_did).await;
    assert_source_memory_reads(&other_access, source_did, 2, 1).await;

    call(
        source.tool.as_ref(),
        json!({"action": "unshare", "to_agent": other_did}),
        None,
    )
    .await;
    assert_source_memory_reads(&other_access, source_did, 0, 1).await;

    call(
        source.tool.as_ref(),
        json!({"action": "share", "to_agent": other_did}),
        None,
    )
    .await;
    assert_source_memory_reads(&other_access, source_did, 2, 1).await;

    let source_doc = user_agent_doc(&db, source_did).await;
    let reader = identity::Did::new(other_did).expect("reader did");
    db.user_access
        .delete_actor_relationship("Agent", &source_doc, "memory_fact_reader", &reader)
        .await
        .expect("the User revokes fact read on the source agent");
    assert_source_memory_reads(&other_access, source_did, 2, 0).await;

    call(
        source.tool.as_ref(),
        json!({"action": "unshare", "to_agent": other_did}),
        None,
    )
    .await;
    assert_source_memory_reads(&other_access, source_did, 0, 0).await;
    assert_source_memory_reads(&source_access, source_did, 2, 1).await;
}

#[nuclei::test]
async fn carry_refuses_nonexistent_and_unshared_sources_identically() {
    let db = AgentHome::start("memory-carry-no-oracle").await;
    let private_source = db
        .create_agent(
            "Private source",
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await;
    let _ = seed_source(&db, &private_source).await;
    let caller = db
        .create_agent(
            "Unprivileged caller",
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await;
    let caller_tool = agent_tool(&db, &caller).await;
    let missing_did = "did:key:z6MkNonexistentSourceAgentDidForCarryOracleCheck";

    let unshared_err = call_error(
        caller_tool.as_ref(),
        json!({"action": "carry", "from_agent": private_source.agent_did}),
        None,
    )
    .await;
    let missing_err = call_error(
        caller_tool.as_ref(),
        json!({"action": "carry", "from_agent": missing_did}),
        None,
    )
    .await;

    assert_eq!(
        unshared_err.replace(&private_source.agent_did, "<DID>"),
        missing_err.replace(missing_did, "<DID>"),
        "unshared existing agent and nonexistent agent must produce identical opaque errors: unshared={unshared_err:?}, missing={missing_err:?}"
    );
}

#[nuclei::test]
async fn carry_supports_fact_only_shared_source_without_experience_rows() {
    let db = AgentHome::start("memory-carry-fact-only").await;
    let source = db
        .create_agent(
            "Fact-only source",
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await;
    let source_tool = agent_tool(&db, &source).await;
    let request = ClaimedRequest::client_signed(&db.home, &source)
        .ids(
            "request-memory-carry-fact-only",
            "session-memory-carry-fact-only",
        )
        .drive(Stage::Executing)
        .await;
    let runtime = runtime_for(&db, &source.agent_did, &request);
    call(
        source_tool.as_ref(),
        json!({
            "action": "remember",
            "text": "primary cluster runs in us-west-2",
            "kind": "fact"
        }),
        Some(runtime),
    )
    .await;
    let reader = db
        .create_agent(
            "Fact reader",
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await;
    call(
        source_tool.as_ref(),
        json!({"action": "share", "to_agent": reader.agent_did}),
        None,
    )
    .await;
    grant_fact_read(&db, &source.agent_did, &reader.agent_did).await;

    let reader_tool = agent_tool(&db, &reader).await;
    let carried = call(
        reader_tool.as_ref(),
        json!({
            "action": "carry",
            "from_agent": source.agent_did,
            "include_facts": true
        }),
        None,
    )
    .await;
    assert_eq!(
        carried["stored"]["facts"], 1,
        "fact-only shared source must resolve without requiring experience rows: {carried}"
    );
}
