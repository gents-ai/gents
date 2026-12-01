use gents_loop::tool::Tool;
use gents_p2p::test_support::enrollment::{signed_enrollment_offer, wait_for_peer_identity};
use gents_tools::builtin::p2p::*;
use serde_json::{json, Value};
use std::sync::Arc;

async fn call(tool: &P2pTool, value: Value) -> Value {
    let output = Tool::call(
        tool,
        serde_json::from_value(value).unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap();
    serde_json::from_str(&output).unwrap()
}

#[tokio::test]
async fn node_requested_enrollment_is_approved_by_the_offering_node() {
    let server = gents_session::test_support::test_p2p_db("engineer-enroll-server").await;
    let candidate = gents_session::test_support::test_p2p_db("engineer-enroll-candidate").await;
    let (server_peer, _) = wait_for_peer_identity(&server.node).await;
    let (candidate_peer, _) = wait_for_peer_identity(&candidate.node).await;
    signed_enrollment_offer(
        &server.node,
        "engineer-enroll",
        "Engineer enrollment",
        server.node_identity.as_ref(),
        "challenge-engineer-enroll".into(),
    )
    .await;
    let server_tool = P2pTool::new(
        server.node.clone(),
        Some(server.node_identity.clone()),
        None,
        true,
    );
    let candidate_tool = P2pTool::new(
        candidate.node.clone(),
        Some(candidate.node_identity.clone()),
        None,
        true,
    );
    let server_readonly = P2pTool::new(
        server.node.clone(),
        Some(server.node_identity.clone()),
        None,
        false,
    );
    assert!(Tool::call(
        &server_readonly,
        serde_json::from_value(json!({"argv":["enrollment","offer"]})).unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap_err()
    .to_string()
    .contains("mutations are disabled"));
    assert!(Tool::call(
        &server_readonly,
        serde_json::from_value(
            json!({"argv":["enrollment","renewal-policy"],"options":{"auto_renew":true}})
        )
        .unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap_err()
    .to_string()
    .contains("mutations are disabled"));
    let policy = call(
        &server_tool,
        json!({"argv":["enrollment","renewal-policy"],"options":{"auto_renew":true,"lease_seconds": 60 * 86400}}),
    )
    .await;
    assert_eq!(policy["outcome"]["auto_renew"], true);
    assert_eq!(policy["outcome"]["lease_seconds"], 60 * 86400);
    let disabled = call(
        &server_tool,
        json!({"argv":["enrollment","renewal-policy"],"options":{"auto_renew":false}}),
    )
    .await;
    assert_eq!(disabled["outcome"]["auto_renew"], false);
    let offer = call(&server_tool, json!({"argv":["enrollment","offer"]})).await;
    assert_eq!(offer["outcome"]["peer_id"], server_peer);
    assert_eq!(offer["outcome"]["peer_did"], server.node_identity.did());
    assert!(offer["outcome"]["expires_at"].is_string());
    let offer_token = offer["outcome"]["offer_token"].as_str().unwrap();
    let request = json!({"argv":["enrollment","request"],"options":{"offer_token":offer_token}});
    let readonly = P2pTool::new(
        candidate.node.clone(),
        Some(candidate.node_identity.clone()),
        None,
        false,
    );
    assert!(Tool::call(
        &readonly,
        serde_json::from_value(request.clone()).unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default()
    )
    .await
    .unwrap_err()
    .to_string()
    .contains("mutations are disabled"));
    let requested = call(&candidate_tool, request.clone()).await;
    let request_id = requested["outcome"]["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(requested["outcome"]["peer_id"], server_peer);
    assert_eq!(requested["outcome"]["peer_did"], server.node_identity.did());
    let approve = requested["observations"]["approve_on_peer"].clone();
    let retried = call(&candidate_tool, request).await;
    assert_eq!(retried["outcome"]["request_id"], request_id);

    let entry = gents_store::test_support::read_when_changed(
        &server.node,
        "NetworkEnrollmentRequest",
        "enrollment request arrival",
        async || {
            let pending = call(&server_tool, json!({"argv":["enrollment","pending"]})).await;
            pending["outcome"]["pending"]
                .as_array()
                .and_then(|listed| listed.iter().find(|e| e["request_id"] == request_id))
                .cloned()
                .ok_or_else(|| format!("request never arrived: {pending}"))
        },
    )
    .await;
    assert_eq!(entry["peer_id"], candidate_peer);
    assert_eq!(entry["peer_did"], candidate.node_identity.did());
    for invalid in [json!(0), json!(7_776_001), json!(-1), json!(1.5)] {
        let error = Tool::call(
            &server_tool,
            serde_json::from_value(json!({
                "argv": ["enrollment", "approve", request_id],
                "options": { "lease_seconds": invalid }
            }))
            .unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains("lease_seconds"), "{error}");
    }
    let mut approve = approve;
    approve["options"] = json!({"lease_seconds": 7_776_000});
    let refused = Tool::call(
        &server_tool,
        serde_json::from_value(approve).unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(refused.contains("no Agent identity"), "{refused}");
    gents_p2p::p2p_reconcile::GraphqlEnrollmentStore::new(
        server.node.clone(),
        server.node_identity.clone(),
    )
    .decide_request_with_lease(
        &request_id,
        gents_protocol::enrollment::EnrollmentDecisionKind::Approved,
        std::time::Duration::from_secs(7_776_000),
    )
    .await
    .unwrap();
    let history = call(&server_readonly, json!({"argv":["enrollment","history"]})).await;
    let entry = &history["outcome"]["history"][0];
    assert_eq!(entry["request_id"], request_id, "{history}");
    assert_eq!(entry["state"], "approved");
    assert_eq!(entry["peer_did"], candidate.node_identity.did());
    assert_eq!(entry["decided_by"], server.node_identity.did());
    assert!(entry["decided_at"].is_string());
    let decided =
        chrono::DateTime::parse_from_rfc3339(entry["decided_at"].as_str().unwrap()).unwrap();
    let expires =
        chrono::DateTime::parse_from_rfc3339(entry["authorization_expires_at"].as_str().unwrap())
            .unwrap();
    assert_eq!((expires - decided).num_seconds(), 7_776_000);
    let paired = call(
        &server_tool,
        json!({"argv":["pairings","get",candidate_peer]}),
    )
    .await;
    assert_eq!(paired["outcome"]["desired"], json!([]));
    assert_eq!(
        paired["observations"]["enrolled_peers"][0]["peer_id"],
        candidate_peer
    );
    let unbound = Tool::call(
        &server_tool,
        serde_json::from_value(json!({
            "argv": ["pairings", "preview", candidate_peer],
            "options": {"peer_did": candidate.node_identity.did(), "collections": ["DeploymentNote"]}
        }))
        .unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(unbound.contains("not registered"), "{unbound}");
}

#[tokio::test]
async fn p2p_administration_admits_as_the_lean_model() {
    let db = gents_session::test_support::test_p2p_db("engineer-p2p-owned").await;
    let (transport_peer, _) = wait_for_peer_identity(&db.node).await;
    let key_dir = tempfile::tempdir().unwrap();
    let foreign: Arc<dyn gents_store::identity::NodeIdentity> = Arc::new(
        gents_store::identity::KeyIdentity::load_or_create(
            key_dir.path().join("foreign.key"),
            None,
        )
        .unwrap(),
    );
    for case in gents_lean_vocab::families::p2p_administration_admit::cases::<
        String,
        String,
        String,
        String,
    >() {
        let input = &case.input;
        let identity = match input.actor.as_str() {
            "absent" => None,
            "node" => {
                Some(db.node_identity.clone() as Arc<dyn gents_store::identity::NodeIdentity>)
            }
            "foreign" => Some(foreign.clone()),
            other => panic!("unknown actor {other}"),
        };
        let tool = P2pTool::new(db.node.clone(), identity, None, true);
        let peer = match input.peer.as_str() {
            "transport_id" => transport_peer.clone(),
            "multiaddress" => "/ip4/127.0.0.1/tcp/4001".to_owned(),
            other => panic!("unknown peer {other}"),
        };
        let arguments = match input.command.as_str() {
            "help" => json!({"argv":["help"]}),
            "status" => json!({"argv":["status"]}),
            "network_get" => json!({"argv":["network","get"],"options":{"peer_id":peer}}),
            other => panic!("unknown command {other}"),
        };
        let outcome = match Tool::call(
            &tool,
            serde_json::from_value(arguments).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        {
            Ok(_) => "answered",
            Err(error) => {
                let text = error.to_string();
                if text.contains("running node identity is unavailable") {
                    "identity_unavailable"
                } else if text.contains("requires the running node DID") {
                    "foreign_actor"
                } else if text.contains("invalid transport peer ID") {
                    assert!(
                        text.contains(r#"next call: p2p {"argv":["network","list"]}"#),
                        "{text}"
                    );
                    "malformed_peer"
                } else {
                    panic!("{input:?}: {text}")
                }
            }
        };
        case.check(outcome.to_string());
    }
}

#[tokio::test]
async fn help_scopes_pairing_to_explicit_application_opt_in() {
    let db = gents_session::test_support::test_p2p_db("engineer-p2p-discovery").await;
    let tool = P2pTool::new(db.node.clone(), Some(db.node_identity.clone()), None, false);
    for argv in [json!(["help", "sync"]), json!(["help", "documents"])] {
        let error = Tool::call(
            &tool,
            serde_json::from_value(json!({"argv":argv})).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains(r#"{"argv":["help"]}"#), "{error}");
    }
    for argv in [json!(["replicators", "list"]), json!(["sync", "documents"])] {
        let unknown = Tool::call(
            &tool,
            serde_json::from_value(json!({"argv":argv})).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            unknown.contains(r#"next call: p2p {"argv":["help"]}"#),
            "{unknown}"
        );
    }
    let scope = call(&tool, json!({"argv":["help","scope"]})).await;
    assert_eq!(scope["outcome"]["grant"], json!({"mutations": false}));
    let scope_help = scope["outcome"]["help"].as_str().unwrap();
    assert!(scope_help.contains("explicitly paired"), "{scope_help}");
    assert!(scope_help.contains("never paired"), "{scope_help}");
    let pairings = call(&tool, json!({"argv":["help","pairings"]})).await;
    assert!(pairings["outcome"]["help"]
        .as_str()
        .unwrap()
        .contains("Enrollment never starts it"));
    let status = call(&tool, json!({"argv":["status"]})).await;
    assert!(status["observations"]["sync"].get("pending_dags").is_some());
    assert!(status["observations"]["sync"]
        .get("car_served_cids")
        .is_none());
    let detailed = call(&tool, status["observations"]["details_call"].clone()).await;
    assert!(detailed["observations"]["sync"]
        .get("car_served_cids")
        .is_some());
}

#[tokio::test]
async fn argv_options_schema_and_progressive_help_guide_p2p_calls() {
    let db = gents_session::test_support::test_p2p_db("engineer-p2p-typed").await;
    let tool = P2pTool::new(db.node.clone(), Some(db.node_identity.clone()), None, true);
    let schema = Tool::definition(&tool, String::new()).await.parameters;
    assert_eq!(schema["required"], json!(["argv"]));
    assert_eq!(schema["additionalProperties"], false);
    assert!(schema["properties"].get("argv").is_some());
    assert!(schema["properties"].get("options").is_some());
    assert_eq!(schema["properties"].as_object().unwrap().len(), 2);
    for (name, property) in schema["properties"].as_object().unwrap() {
        assert!(
            property["description"].is_string(),
            "{name} has no description"
        );
    }

    let status = call(&tool, json!({"argv":["status"]})).await;
    assert_eq!(
        status["observations"]["details_call"],
        json!({"argv":["status"],"options":{"details":true}})
    );
    let help = call(&tool, json!({"argv":["help","enrollment"]})).await;
    assert!(help["outcome"]["help"]
        .as_str()
        .unwrap()
        .contains(r#"{"argv":["enrollment","offer"]}"#));
    let description = Tool::definition(&tool, String::new()).await.description;
    assert!(
        description.contains(r#"["help","enrollment"]"#)
            && !description.contains("enrollment_pending and enrollment_approve;"),
        "the joining steps live only in help topic enrollment: {description}"
    );
    assert!(
        gents_protocol::ENGINEER_PROMPT
            .contains("read `p2p` help topics `enrollment` and `pairings` first")
            && !gents_protocol::ENGINEER_PROMPT.contains("`enrollment_request` on the joiner"),
        "the Engineer prompt points at help topic enrollment instead of repeating it"
    );

    for (args, expected) in [
        (
            json!({"argv":["enrollment","offers"]}),
            "unknown P2P command",
        ),
        (json!({"argv":[]}), "argv requires a P2P command"),
        (
            json!({"argv":["network","get","a"],"options":{"peer_id":"b"}}),
            "conflicts with options.peer_id",
        ),
        (
            json!({"argv":["enrollment","pending"],"options":{"request_id":"enroll-x"}}),
            "unexpected option for command",
        ),
        (
            json!({"argv":["enrollment","approve"]}),
            "request_id must be a nonempty string",
        ),
    ] {
        let error = Tool::call(
            &tool,
            serde_json::from_value(args.clone()).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains(expected), "{args}: {error}");
        assert!(
            error.contains(r#"next call: p2p {"argv":["help""#),
            "{args}: {error}"
        );
        assert_eq!(error.matches("next call:").count(), 1, "{args}: {error}");
    }
}

#[tokio::test]
async fn deny_is_signed_and_a_shared_offer_names_the_single_use_rule() {
    let server = gents_session::test_support::test_p2p_home("engineer-deny-server").await;
    let first = gents_session::test_support::test_p2p_db("engineer-deny-first").await;
    let second = gents_session::test_support::test_p2p_db("engineer-deny-second").await;
    signed_enrollment_offer(
        &server.node,
        "engineer-deny",
        "Engineer deny",
        server.node_identity.as_ref(),
        "challenge-engineer-deny".into(),
    )
    .await;
    let tool = |db: &gents_store::test_support::TestStore| {
        P2pTool::new(db.node.clone(), Some(db.node_identity.clone()), None, true)
    };
    let server_tool_without_agent = tool(&server);
    let server_tool = server_tool_without_agent
        .clone()
        .with_approver(server.user_access.clone());
    let pending = |count: usize| {
        let server_node = server.node.clone();
        let server_tool = server_tool.clone();
        async move {
            gents_store::test_support::read_when_changed(
                &server_node,
                "NetworkEnrollmentRequest",
                "pending enrollment requests",
                async || {
                    let listed = call(&server_tool, json!({"argv":["enrollment","pending"]})).await;
                    if listed["outcome"]["pending"].as_array().unwrap().len() >= count {
                        Ok(listed)
                    } else {
                        Err(format!("pending count below {count}: {listed}"))
                    }
                },
            )
            .await
        }
    };

    for valid_for_secs in [0, 86401] {
        let refused = Tool::call(
            &server_tool,
            serde_json::from_value(
                json!({"argv":["enrollment","offer"],"options":{"valid_for_secs":valid_for_secs}}),
            )
            .unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(refused.contains("between 1 and 86400 seconds"), "{refused}");
    }
    let offer = call(
        &server_tool,
        json!({"argv":["enrollment","offer"],"options":{"valid_for_secs":1800}}),
    )
    .await;
    let expires_at =
        chrono::DateTime::parse_from_rfc3339(offer["outcome"]["expires_at"].as_str().unwrap())
            .unwrap();
    let remaining = expires_at.with_timezone(&chrono::Utc) - chrono::Utc::now();
    assert!(
        remaining > chrono::Duration::minutes(29) && remaining <= chrono::Duration::minutes(30),
        "{offer}"
    );
    let token = offer["outcome"]["offer_token"].as_str().unwrap();
    let denied_id = call(
        &tool(&first),
        json!({"argv":["enrollment","request"],"options":{"offer_token":token}}),
    )
    .await["outcome"]["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    pending(1).await;
    let refused_without_agent = Tool::call(
        &server_tool_without_agent,
        serde_json::from_value(json!({"argv":["enrollment","deny",denied_id]})).unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        refused_without_agent.contains("no Agent identity"),
        "{refused_without_agent}"
    );
    let denied = call(
        &server_tool,
        json!({"argv":["enrollment","deny",denied_id]}),
    )
    .await;
    assert_eq!(denied["outcome"]["state"], "denied", "{denied}");
    let history = call(&server_tool, json!({"argv":["enrollment","history"]})).await;
    let entry = &history["outcome"]["history"][0];
    assert_eq!(entry["request_id"], denied_id, "{history}");
    assert_eq!(entry["state"], "denied");
    assert_eq!(entry["decided_by"], server.node_identity.did());

    let shared = call(&server_tool, json!({"argv":["enrollment","offer"]})).await;
    let shared = shared["outcome"]["offer_token"].as_str().unwrap();
    let mut ids = Vec::new();
    for db in [&first, &second] {
        let requested = call(
            &tool(db),
            json!({"argv":["enrollment","request"],"options":{"offer_token":shared}}),
        )
        .await;
        ids.push(
            requested["outcome"]["request_id"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    server
        .rows_when(
            "NetworkEnrollmentRequest",
            "{ NetworkEnrollmentRequest { request_id } }",
            |data| {
                let Some(rows) = data["NetworkEnrollmentRequest"].as_array() else {
                    return false;
                };
                ids.iter()
                    .all(|id| rows.iter().any(|row| row["request_id"] == *id))
            },
        )
        .await;
    let error = Tool::call(
        &server_tool,
        serde_json::from_value(json!({"argv":["enrollment","approve",ids[1]]})).unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(error.contains("challenge is reused"), "{error}");
    assert!(error.contains("single use"), "{error}");
    assert!(
        error.contains(r#"next call: p2p {"argv":["enrollment","offer"]}"#),
        "{error}"
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum EnrollmentStandingCase {
    Owner,
    Administrator,
    RuntimeReader,
    Unrelated,
}

async fn node_doc_id(home: &gents_documents::test_support::SignedHome) -> String {
    let query = {
        use gents_protocol::document_query::{fields::node as fields, Filter, Query, Selection};
        Query::select(Selection::doc_id())
            .filter(Filter::eq(fields::NODE_DID, home.node_did()))
            .render()
    };
    let response = home.user_access.read(&query).await.unwrap();
    let rows = gents_protocol::graphql::graphql_rows_from_response(&response, "Node");
    rows[0]["_docID"].as_str().unwrap().to_owned()
}

async fn provision_agent_with_node_relation(
    home: &gents_documents::test_support::SignedHome,
    node_doc: &str,
    relation: Option<&str>,
) -> gents_store::config_client::ConfigAccess {
    let binding = home.provision_agent().await;
    let agent_did = identity::Did::new(&binding.agent_did).unwrap();
    gents_store::identity::GrantSet::AgentBaseline
        .grant(&home.node_access(), &agent_did)
        .await
        .unwrap();
    if let Some(relation) = relation {
        home.user_access
            .add_actor_relationship("Node", node_doc, relation, &agent_did)
            .await
            .unwrap();
    }
    home.agent_access(&binding)
}

#[tokio::test]
async fn non_approval_decision_standing_replays_lean_on_signed_home() {
    use gents_lean_vocab::families::identity_enrollment_grant_non_approval_decision as family;
    let home = gents_documents::test_support::SignedHome::start(
        "enrollment-standing-lean",
        gents_store::node_extension::Extensions::none(),
    )
    .await;
    let node_doc = node_doc_id(&home).await;
    let admin = provision_agent_with_node_relation(&home, &node_doc, Some("administrator")).await;
    let reader = provision_agent_with_node_relation(&home, &node_doc, Some("runtime_reader")).await;
    let unrelated = provision_agent_with_node_relation(&home, &node_doc, None).await;

    let cases = family::cases::<gents_store::identity::DecisionStep, EnrollmentStandingCase>();
    assert_eq!(cases.len(), 4);
    for case in cases {
        let decider = match case.input.standing {
            EnrollmentStandingCase::Owner => &home.user_access,
            EnrollmentStandingCase::Administrator => &admin,
            EnrollmentStandingCase::RuntimeReader => &reader,
            EnrollmentStandingCase::Unrelated => &unrelated,
        };
        let mut invoked = false;
        let outcome = gents_store::identity::decide_enrollment(
            gents_store::identity::EnrollmentStanding {
                decider,
                node: home.node_identity.as_ref(),
            },
            || {
                invoked = true;
                async { Ok::<_, std::io::Error>(()) }
            },
        )
        .await;
        let observed = match outcome {
            Ok(()) => {
                assert!(invoked, "{:?}", case.input);
                gents_store::identity::DecisionStep::Decide
            }
            Err(_) => {
                assert!(
                    !invoked,
                    "refused standing must not run decide: {:?}",
                    case.input
                );
                gents_store::identity::DecisionStep::Refuse
            }
        };
        case.check(observed);
    }
}

#[tokio::test]
async fn p2p_tool_enrollment_decisions_enforce_acp_node_administrator_standing() {
    let server = gents_session::test_support::test_p2p_home("engineer-acp-server").await;
    let candidate = gents_session::test_support::test_p2p_db("engineer-acp-candidate").await;
    wait_for_peer_identity(&server.node).await;
    wait_for_peer_identity(&candidate.node).await;
    signed_enrollment_offer(
        &server.node,
        "engineer-acp",
        "Engineer ACP",
        server.node_identity.as_ref(),
        "challenge-engineer-acp".into(),
    )
    .await;

    let node_doc = node_doc_id(&server).await;
    let admin_access =
        provision_agent_with_node_relation(&server, &node_doc, Some("administrator")).await;
    let reader_access =
        provision_agent_with_node_relation(&server, &node_doc, Some("runtime_reader")).await;
    let unrelated_access = provision_agent_with_node_relation(&server, &node_doc, None).await;

    let base_server_tool = P2pTool::new(
        server.node.clone(),
        Some(server.node_identity.clone()),
        None,
        true,
    );
    let admin_tool = base_server_tool.clone().with_approver(admin_access);
    let reader_tool = base_server_tool.clone().with_approver(reader_access);
    let unrelated_tool = base_server_tool.clone().with_approver(unrelated_access);
    let candidate_tool = P2pTool::new(
        candidate.node.clone(),
        Some(candidate.node_identity.clone()),
        None,
        true,
    );

    let request_pending = |offer_token: String| {
        let server_node = server.node.clone();
        let admin_tool = admin_tool.clone();
        let candidate_tool = candidate_tool.clone();
        async move {
            let requested = call(
                &candidate_tool,
                json!({"argv":["enrollment","request"],"options":{"offer_token":offer_token}}),
            )
            .await;
            let request_id = requested["outcome"]["request_id"]
                .as_str()
                .unwrap()
                .to_owned();
            gents_store::test_support::read_when_changed(
                &server_node,
                "NetworkEnrollmentRequest",
                "pending enrollment request arrival",
                async || {
                    let pending = call(&admin_tool, json!({"argv":["enrollment","pending"]})).await;
                    pending["outcome"]["pending"]
                        .as_array()
                        .and_then(|rows| rows.iter().find(|row| row["request_id"] == request_id))
                        .cloned()
                        .ok_or_else(|| format!("request {request_id} not pending yet: {pending}"))
                },
            )
            .await;
            request_id
        }
    };

    let offer1 = call(&admin_tool, json!({"argv":["enrollment","offer"]})).await;
    let request1 = request_pending(
        offer1["outcome"]["offer_token"]
            .as_str()
            .unwrap()
            .to_owned(),
    )
    .await;

    // Without Agent identity, approve, deny and revoke are all refused.
    for verb in ["approve", "deny", "revoke"] {
        let err = Tool::call(
            &base_server_tool,
            serde_json::from_value(json!({"argv":["enrollment",verb,request1]})).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("no Agent identity"), "{verb}: {err}");
    }

    // Non-administrator Agents (even with enable_p2p_mutations=true and runtime_reader)
    // are refused by ACP for approve and deny, and the request remains pending.
    for (label, tool) in [
        ("unrelated", &unrelated_tool),
        ("runtime_reader", &reader_tool),
    ] {
        for verb in ["approve", "deny"] {
            let err = Tool::call(
                tool,
                serde_json::from_value(json!({"argv":["enrollment",verb,request1]})).unwrap(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .unwrap_err();
            assert!(
                !err.to_string().contains("mutations are disabled"),
                "{label} {verb} failed for wrong reason: {err}"
            );
        }
    }
    let still_pending = call(&admin_tool, json!({"argv":["enrollment","pending"]})).await;
    assert!(
        still_pending["outcome"]["pending"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["request_id"] == request1),
        "unauthorized Agents must leave the pending request untouched: {still_pending}"
    );

    // An administrator Agent (like the Engineer) approves through the tool,
    // granting Node administration and committing the approval.
    let approved = call(
        &admin_tool,
        json!({"argv":["enrollment","approve",request1]}),
    )
    .await;
    assert_eq!(approved["outcome"]["state"], "approved", "{approved}");
    let candidate_did = identity::Did::new(candidate.node_identity.did()).unwrap();
    assert!(
        server
            .user_access
            .observe_actor_relationship("Node", &node_doc, "administrator", &candidate_did)
            .await
            .unwrap(),
        "approval by an administrator Agent grants Node administration"
    );

    // Non-administrator Agents cannot revoke the approved enrollment; it stays approved.
    for (label, tool) in [
        ("unrelated", &unrelated_tool),
        ("runtime_reader", &reader_tool),
    ] {
        let err = Tool::call(
            tool,
            serde_json::from_value(json!({"argv":["enrollment","revoke",request1]})).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap_err();
        assert!(
            !err.to_string().contains("mutations are disabled"),
            "{label} revoke failed for wrong reason: {err}"
        );
    }
    let history = call(&admin_tool, json!({"argv":["enrollment","history"]})).await;
    assert_eq!(
        history["outcome"]["history"][0]["state"], "approved",
        "{history}"
    );

    // An administrator Agent revokes the approved enrollment.
    let revoked = call(
        &admin_tool,
        json!({"argv":["enrollment","revoke",request1]}),
    )
    .await;
    assert_eq!(revoked["outcome"]["state"], "revoked", "{revoked}");

    // An administrator Agent denies a fresh pending request.
    let offer2 = call(&admin_tool, json!({"argv":["enrollment","offer"]})).await;
    let request2 = request_pending(
        offer2["outcome"]["offer_token"]
            .as_str()
            .unwrap()
            .to_owned(),
    )
    .await;
    let denied = call(&admin_tool, json!({"argv":["enrollment","deny",request2]})).await;
    assert_eq!(denied["outcome"]["state"], "denied", "{denied}");
}

#[tokio::test]
async fn p2p_help_flags_and_options_validation() {
    let store = gents_session::test_support::test_p2p_db("p2p-help-flags").await;
    let tool = P2pTool::new(
        store.node.clone(),
        Some(store.node_identity.clone()),
        None,
        false,
    );

    let pairings_help = call(&tool, json!({"argv":["pairings","apply","--help"]})).await;
    assert!(
        pairings_help["outcome"]["help"]
            .as_str()
            .unwrap()
            .contains("pairings apply"),
        "{pairings_help}"
    );

    let network_help = call(&tool, json!({"argv":["network","get","--help"]})).await;
    assert!(
        network_help["outcome"]["help"]
            .as_str()
            .unwrap()
            .contains("network"),
        "{network_help}"
    );

    let enrollment_help = call(&tool, json!({"argv":["enrollment","approve","--help"]})).await;
    assert!(
        enrollment_help["outcome"]["help"]
            .as_str()
            .unwrap()
            .contains("enrollment"),
        "{enrollment_help}"
    );

    let with_options_err = Tool::call(
        &tool,
        serde_json::from_value(json!({"argv":["help","pairings"],"options":{"details":true}}))
            .unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        with_options_err.contains("help does not accept options")
            && with_options_err.contains(r#"{"argv":["help"]}"#),
        "{with_options_err}"
    );

    let unknown_topic_err = Tool::call(
        &tool,
        serde_json::from_value(json!({"argv":["help","bogus"]})).unwrap(),
        &gents_loop::tool::ToolCallEnvelope::default(),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        unknown_topic_err.contains(r#"{"argv":["help"]}"#),
        "{unknown_topic_err}"
    );
}
