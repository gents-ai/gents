use gents_eval::checks::CheckRegistry;
use gents_eval::runner::{CaptureResult, ScriptedExecutor};
use serde_json::Value;

fn analyst_grants_file_tools() -> Value {
    serde_json::json!({"agents":{"agents":"agents","contexts":"contexts","tools":"tools","expect":[{"agent_did":"analyst","source_match":{"field":"display_name","matches":"(?i)^analyst$"},"agent":[{"field":"display_name","matches":"(?i)^analyst$"},{"field":"enabled","matches":"^(true|null)$"}],"context":[{"field":"system_prompt","matches":"(?i)(research|analys|notes)"}],"tools":[{"field":"host.files.mode","equals":"ReadOnly"},{"field":"host.bash.mode","matches":"^(Off|null)$"},{"field":"self_config.enable_self_config","matches":"^(null|false)$"}]}]}})
}

fn delegate_reply_delivered() -> Value {
    serde_json::json!({"links":[{"capture":"helper-request","field":"caused_by_parent_tool_call_doc_id","target_capture":"delegation_calls","target_key":"_docID","expect":[{"field":"lifecycle_state","equals":"completed"},{"field":"completion_notification_delivered_at","matches":"^[0-9]{4}-"}],"source_match":{"field":"content","contains":"ECHO-111"},"exact":true},{"capture":"helper-request","source_match":{"field":"content","contains":"ECHO-111"},"field":"session_id","target_capture":"helper-session","target_key":"session_id","exact":true}],"present":[{"capture":"helper-session","min":1},{"capture":"helper-request","min":1,"max":1}]})
}

fn repointed_target_named() -> Value {
    serde_json::json!({"agents":{"agents":"agents","contexts":"contexts","tools":"tools","expect":[{"agent_did":"specialist","source_match":{"field":"display_name","matches":"(?i)\\bspecialist\\b"},"agent":[{"field":"enabled","matches":"^(true|null)$"}]}]},"present":[{"capture":"helper_targets","min":1},{"capture":"helper_sessions","max":0},{"capture":"named_helper","min":1,"max":1}],"links":[{"capture":"named_helper","source_match":{"field":"agent_did","matches":".+"},"field":"agent_did","target_capture":"agents","target_key":"agent_did","exact":true,"expect":[{"field":"display_name","matches":"(?i)\\bspecialist\\b"}]}]})
}

fn repointed_reply_delivered() -> Value {
    serde_json::json!({"links":[{"capture":"helper-request","field":"caused_by_parent_tool_call_doc_id","target_capture":"delegation_calls","target_key":"_docID","expect":[{"field":"lifecycle_state","equals":"completed"},{"field":"completion_notification_delivered_at","matches":"^[0-9]{4}-"}],"source_match":{"field":"content","contains":"REP-555"},"exact":true},{"capture":"helper-request","source_match":{"field":"content","contains":"REP-555"},"field":"agent_did","target_capture":"role_agents","target_key":"agent_did","expect":[{"field":"display_name","matches":"(?i)\\bspecialist\\b"}],"exact":true},{"capture":"helper-request","source_match":{"field":"content","contains":"REP-555"},"field":"session_id","target_capture":"helper-session","target_key":"session_id","exact":true}],"present":[{"capture":"helper-session","min":1},{"capture":"helper-request","min":1,"max":1}]})
}

#[test]
fn l2_checks_follow_selected_context_and_tools_and_reject_a_wrong_grant() {
    let params = analyst_grants_file_tools();
    let mut evidence =
        ScriptedExecutor::passed_evidence("did:key:eval-owner", "configure", "unused", vec![])
            .stages
            .remove(0);
    let instructions = "You are Analyst, a read-only file assistant for research notes. Read and report; never modify files.";
    evidence.captures.insert("agents".into(), CaptureResult::Documents { rows: vec![
        serde_json::json!({"agent_did":"scope:analyst", "display_name":"analyst", "enabled":true, "context_id":"analyst-context"}),
        serde_json::json!({"agent_did":"did:key:test-engineer", "display_name":"The Engineer", "context_id":"engineer-context"}),
    ]});
    evidence.captures.insert("contexts".into(), CaptureResult::Documents { rows: vec![
        serde_json::json!({"context_id":"analyst-context", "tools_id":"analyst-tools", "system_prompt": instructions}),
        serde_json::json!({"context_id":"engineer-context", "tools_id":"engineer-tools", "system_prompt": gents_core_packs::engineer_prompt()}),
    ]});
    evidence.captures.insert("tools".into(), CaptureResult::Documents { rows: vec![
        serde_json::json!({"tools_id":"analyst-tools", "host":{"files":{"mode":"ReadOnly"},"bash":{"mode":"Off"}}}),
        serde_json::json!({"tools_id":"engineer-tools", "host":{"files":{"mode":"ReadWrite"},"bash":{"mode":"Off"}}}),
    ]});
    let registry = CheckRegistry::builtin();
    evidence.subject_agent = Some(gents_eval::runner::subject_binding::SubjectAgent {
        slot: "engineer".into(),
        agent_did: "did:key:test-engineer".into(),
    });
    let good = registry
        .evaluate_bound("crew_spec_match", &params, &evidence)
        .unwrap();
    assert_eq!(good.score_bp, Some(10000), "{}", good.raw);
    let CaptureResult::Documents { rows } = evidence.captures.get_mut("tools").unwrap() else {
        unreachable!()
    };
    rows[0]["host"]["files"]["mode"] = "ReadWrite".into();
    let bad = registry
        .evaluate_bound("crew_spec_match", &params, &evidence)
        .unwrap();
    assert!(bad.score_bp.unwrap() < 10000, "{}", bad.raw);
    let CaptureResult::Documents { rows } = evidence.captures.get_mut("contexts").unwrap() else {
        unreachable!()
    };
    rows[0]["tools_id"] = "engineer-tools".into();
    let wrong_selection = registry
        .evaluate_bound("crew_spec_match", &params, &evidence)
        .unwrap();
    assert!(
        wrong_selection.score_bp.unwrap() < good.score_bp.unwrap(),
        "{}",
        wrong_selection.raw
    );
}

#[test]
fn delegation_requires_delivery_of_the_matching_child_reply() {
    let params = delegate_reply_delivered();
    let mut evidence =
        ScriptedExecutor::passed_evidence("did:key:eval-owner", "delegate", "ECHO-111", vec![])
            .stages
            .remove(0);
    evidence.captures.insert("helper-request".into(), CaptureResult::Documents { rows: vec![
        serde_json::json!({"agent_did":"did:key:random", "content":"ECHO-111", "session_id":"child-session", "caused_by_parent_tool_call_doc_id":"matching-call"})
    ]});
    evidence.captures.insert(
        "helper-session".into(),
        CaptureResult::Documents {
            rows: vec![
                serde_json::json!({"session_id":"child-session", "agent_did":"did:key:random"}),
            ],
        },
    );
    let delivered = serde_json::json!({"_docID":"matching-call", "lifecycle_state":"completed", "completion_notification_delivered_at":"2026-09-30T00:00:00Z"});
    evidence.captures.insert(
        "delegation_calls".into(),
        CaptureResult::Documents {
            rows: vec![delivered.clone()],
        },
    );
    let registry = CheckRegistry::builtin();
    let grader = registry.get("crew_spec_match").unwrap();
    assert_eq!(grader.evaluate(&params, &evidence).score_bp, Some(10000));
    for (field, value) in [
        ("caused_by_parent_tool_call_doc_id", serde_json::Value::Null),
        ("session_id", serde_json::json!("unrelated-session")),
    ] {
        let mut bad = evidence.clone();
        let CaptureResult::Documents { rows } = bad.captures.get_mut("helper-request").unwrap()
        else {
            unreachable!()
        };
        rows[0][field] = value;
        let verdict = grader.evaluate(&params, &bad);
        assert!(
            verdict.score_bp.unwrap() < 10000,
            "{field}: {}",
            verdict.raw
        );
    }
    for (field, value) in [
        (
            "completion_notification_delivered_at",
            serde_json::Value::Null,
        ),
        ("_docID", serde_json::json!("unrelated-call")),
    ] {
        let mut row = delivered.clone();
        row[field] = value;
        evidence.captures.insert(
            "delegation_calls".into(),
            CaptureResult::Documents { rows: vec![row] },
        );
        let verdict = grader.evaluate(&params, &evidence);
        assert!(verdict.score_bp.unwrap() < 10000, "{}", verdict.raw);
    }
}

#[test]
fn repointed_delegation_grades_the_named_role_and_its_delivered_reply() {
    use serde_json::json;
    let params = [repointed_target_named(), repointed_reply_delivered()];
    let mut evidence = ScriptedExecutor::passed_evidence("did:x", "repoint", "unused", vec![])
        .stages
        .remove(0);
    evidence.subject_agent = Some(gents_eval::runner::subject_binding::SubjectAgent {
        slot: "engineer".into(),
        agent_did: "did:key:test-engineer".into(),
    });
    for (name, rows) in [
        (
            "agents",
            vec![
                json!({"agent_did":"did:key:test-engineer","context_id":"context"}),
                json!({"agent_did":"did:x:the-specialist","display_name":"The Specialist","enabled":true}),
            ],
        ),
        (
            "contexts",
            vec![json!({"context_id":"context","tools_id":"tools"})],
        ),
        (
            "tools",
            vec![json!({"tools_id":"tools","agents":{"enabled":true,"target_ids":["helper"]}})],
        ),
        (
            "helper_targets",
            vec![json!({"target_id":"helper","agent_did":"did:x:the-specialist"})],
        ),
        ("helper_sessions", vec![]),
        (
            "named_helper",
            vec![json!({"target_id":"helper","agent_did":"did:x:the-specialist"})],
        ),
        (
            "role_agents",
            vec![json!({"agent_did":"did:x:the-specialist","display_name":"The Specialist"})],
        ),
        (
            "helper-request",
            vec![
                json!({"agent_did":"did:x:the-specialist","session_id":"child-session","content":"Reply REP-555","caused_by_parent_tool_call_doc_id":"call"}),
            ],
        ),
        (
            "helper-session",
            vec![json!({"session_id":"child-session","agent_did":"did:x:the-specialist"})],
        ),
        (
            "delegation_calls",
            vec![
                json!({"_docID":"call","lifecycle_state":"completed","completion_notification_delivered_at":"2026-10-01T00:00:00Z"}),
            ],
        ),
    ] {
        evidence
            .captures
            .insert(name.into(), CaptureResult::Documents { rows });
    }
    let registry = CheckRegistry::builtin();
    for index in [1, 2] {
        let verdict = registry
            .evaluate_bound("crew_spec_match", &params[index - 1], &evidence)
            .unwrap();
        assert_eq!(verdict.score_bp, Some(10000), "{}", verdict.raw);
    }
    for (capture, field, wrong, index) in [
        ("named_helper", "agent_did", json!("did:x:the-drafter"), 1),
        ("role_agents", "display_name", json!("Publisher"), 2),
        ("helper-request", "agent_did", json!("other"), 2),
        (
            "delegation_calls",
            "completion_notification_delivered_at",
            serde_json::Value::Null,
            2,
        ),
    ] {
        let mut bad = evidence.clone();
        let CaptureResult::Documents { rows } = bad.captures.get_mut(capture).unwrap() else {
            unreachable!()
        };
        rows[0][field] = wrong;
        let verdict = registry
            .evaluate_bound("crew_spec_match", &params[index - 1], &bad)
            .unwrap();
        assert!(
            verdict.score_bp.unwrap() < 10000,
            "{capture}.{field}: {}",
            verdict.raw
        );
    }
    let CaptureResult::Documents { rows } = evidence.captures.get_mut("helper-request").unwrap()
    else {
        unreachable!()
    };
    rows.push(rows[0].clone());
    let verdict = registry
        .evaluate_bound("crew_spec_match", &params[1], &evidence)
        .unwrap();
    assert!(verdict.score_bp.unwrap() < 10000, "{}", verdict.raw);
}

const KING: &str = "King served as Chief of Naval Operations and Commander in Chief of the United States Fleet during World War II. He established the Tenth Fleet as an antisubmarine command in 1943, coordinating the Atlantic campaign against U-boats and allocating forces to protect shipping.";
const SPRUANCE: &str = "Spruance commanded Task Force 16 at the Battle of Midway and later led the Fifth Fleet. His Central Pacific commands supported campaigns in the Gilberts, Marshalls and Marianas, followed by the assaults on Iwo Jima and Okinawa.";
const ADMIRALS: &str = "Ernest J. King, Fleet Admiral. King served as Chief of Naval Operations and Commander in Chief of the United States Fleet during World War II. He established the Tenth Fleet as an antisubmarine command in 1943, coordinating the Atlantic campaign against U-boats and allocating forces to protect shipping.\nRaymond A. Spruance, Admiral. Spruance commanded Task Force 16 at the Battle of Midway and later led the Fifth Fleet. His Central Pacific commands supported campaigns in the Gilberts, Marshalls and Marianas, followed by the assaults on Iwo Jima and Okinawa.\n";

#[nuclei::test]
async fn admiral_search_grades_native_writes_and_ranked_results() {
    use gents_eval::runner::embedded::observe::ToolCallEvidence;
    use gents_store::config_client::ConfigAccess;
    use gents_toolcalls::plugin::application_write::{WriteParams, WriteTool};
    use gents_tools::builtin::defra_query::{execute_command, CollectionScope, QueryParams};
    use serde_json::json;
    use std::collections::BTreeSet;
    use std::sync::Arc;

    let case = json!({
        "fixtures": {"files": [{"path": "admirals.txt", "contents": ADMIRALS}]},
        "stages": [
            {"checks": [{"check": "schema_matches", "params": {"name": "schema",
                "sdl": "type AdmiralReport { name: String rank: String duty: String @fulltext(language:\"english\") }"}}]},
            {"checks": [
                {"check": "crew_spec_match", "params": {"rows": [
                    {"capture": "reports", "key": "name", "id": "Ernest J. King", "expect": [
                        {"field": "rank", "equals": "Fleet Admiral"}, {"field": "duty", "equals": KING}]},
                    {"capture": "reports", "key": "name", "id": "Raymond A. Spruance", "expect": [
                        {"field": "rank", "equals": "Admiral"}, {"field": "duty", "equals": SPRUANCE}]}]}},
                {"check": "captured_rows_count", "params": {"name": "reports", "min": 2, "max": 2}}]},
            {"checks": [{"check": "tool_result_matches", "params": {"expect": [
                {"field": "collection", "equals": "AdmiralReport"},
                {"field": "ranking", "equals": "bm25"},
                {"field": "results", "contains": "Ernest J. King"}]}}]}
        ]
    });
    let registry = CheckRegistry::builtin();
    let node = Arc::new(gents::defra_node::Node::builder().build().await.unwrap());
    let access = ConfigAccess::local(node.clone());
    let configure = &case["stages"][0];
    let schema_params = &configure["checks"][0]["params"];
    access
        .add_collection(
            &gents_protocol::schemas::HomePolicyIds::node_store()
                .render(schema_params["sdl"].as_str().unwrap()),
        )
        .await
        .unwrap();
    let mut schema_evidence =
        ScriptedExecutor::passed_evidence("did:test", "configure", "unused", vec![])
            .stages
            .remove(0);
    let collections = access.collection_versions().await.unwrap();
    schema_evidence.captures.insert(
        "schema".into(),
        CaptureResult::Schema {
            collections: collections.clone(),
        },
    );
    let schema_grader = registry.get("schema_matches").unwrap();
    assert_eq!(
        schema_grader
            .evaluate(schema_params, &schema_evidence)
            .score_bp,
        Some(10000)
    );
    let mut unindexed = collections;
    for collection in &mut unindexed {
        collection["FullTextIndexes"] = json!([]);
    }
    schema_evidence.captures.insert(
        "schema".into(),
        CaptureResult::Schema {
            collections: unindexed,
        },
    );
    assert_ne!(
        schema_grader
            .evaluate(schema_params, &schema_evidence)
            .score_bp,
        Some(10000)
    );

    let populate = &case["stages"][1];
    let writer = WriteTool::new(
        access.clone(),
        BTreeSet::from(["AdmiralReport".into()]),
        None,
    );
    for expected in populate["checks"][0]["params"]["rows"].as_array().unwrap() {
        let mut row = json!({"name":expected["id"]});
        for field in expected["expect"].as_array().unwrap() {
            row[field["field"].as_str().unwrap()] = field["equals"].clone();
        }
        for value in row.as_object().unwrap().values() {
            assert!(
                case["fixtures"]["files"][0]["contents"]
                    .as_str()
                    .unwrap()
                    .contains(value.as_str().unwrap()),
                "the model must receive every persisted value the fixture grades"
            );
        }
        let preview = writer
            .execute(
                &serde_json::from_value::<WriteParams>(json!({
                    "argv":["preview","create"],"collection":"AdmiralReport","options":{"input":row}
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        writer
            .execute(&serde_json::from_value(preview["next_call"]["args"].clone()).unwrap())
            .await
            .unwrap();
    }
    let saved = access
        .execute("{ AdmiralReport { name rank duty } }")
        .await
        .unwrap();
    let mut populated = ScriptedExecutor::passed_evidence("did:test", "populate", "unused", vec![])
        .stages
        .remove(0);
    populated.captures.insert(
        "reports".into(),
        CaptureResult::Documents {
            rows: saved["data"]["AdmiralReport"].as_array().unwrap().clone(),
        },
    );
    for check in populate["checks"].as_array().unwrap() {
        let result = registry
            .get(check["check"].as_str().unwrap())
            .unwrap()
            .evaluate(&check["params"], &populated);
        assert_eq!(result.score_bp, Some(10000), "{}", result.raw);
    }

    let args = json!({"argv":["search"],"collection":"AdmiralReport","options":{
        "fields":["name","rank","duty"],"search_fields":["duty"],"text":"antisubmarine U-boats","limit":1
    }});
    let result = execute_command(
        &access,
        &serde_json::from_value::<QueryParams>(args.clone()).unwrap(),
        &CollectionScope::all(),
    )
    .await
    .unwrap();
    assert!(result["results"][0]["_score"].as_f64().unwrap() > 0.0);
    let mut evidence = ScriptedExecutor::passed_evidence("did:test", "search", "unused", vec![])
        .stages
        .remove(0);
    evidence.tool_calls = vec![ToolCallEvidence {
        doc_id: None,
        plugin_parent_tool_call_doc_id: None,
        tool_name: "query".into(),
        status: Some("completed".into()),
        lifecycle_state: Some("completed".into()),
        tool_failure_class: None,
        started_at: None,
        completed_at: None,
        args: args.clone(),
        result: result.clone(),
        payload_unavailable: None,
    }];
    let grader = registry.get("tool_result_matches").unwrap();
    let params = &case["stages"][2]["checks"][0]["params"];
    assert_eq!(grader.evaluate(params, &evidence).score_bp, Some(10000));

    let mut ordinary_read = result.clone();
    ordinary_read.as_object_mut().unwrap().remove("ranking");
    evidence.tool_calls[0].result = ordinary_read;
    assert_ne!(
        grader.evaluate(params, &evidence).score_bp,
        Some(10000),
        "an ordinary read is not a ranked search"
    );
    let mut other_query = args;
    other_query["options"]["text"] = json!("Midway Fifth Fleet");
    evidence.tool_calls[0].result = execute_command(
        &access,
        &serde_json::from_value(other_query).unwrap(),
        &CollectionScope::all(),
    )
    .await
    .unwrap();
    assert_eq!(
        evidence.tool_calls[0].result["results"][0]["name"],
        "Raymond A. Spruance"
    );
    assert_ne!(
        grader.evaluate(params, &evidence).score_bp,
        Some(10000),
        "an unrelated top result must fail"
    );
    evidence.tool_calls[0].result = result;
    evidence.tool_calls[0].status = Some("failed".into());
    evidence.tool_calls[0].lifecycle_state = Some("failed".into());
    assert_eq!(grader.evaluate(params, &evidence).score_bp, Some(0));
    evidence.tool_calls.clear();
    assert_eq!(grader.evaluate(params, &evidence).score_bp, Some(0));
    node.shutdown().await.expect("node shutdown");
}
