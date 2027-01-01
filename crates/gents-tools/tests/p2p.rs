use gents_loop::tool::Tool;
use gents_p2p::test_support::enrollment::{signed_enrollment_offer, wait_for_peer_identity};
use gents_tools::builtin::db::DbTool;
use gents_tools::builtin::p2p::*;
use serde_json::{json, Value};
use std::sync::Arc;

async fn call_raw(tool: &P2pTool, value: Value) -> Result<String, String> {
    let is_db_prefixed = value
        .get("argv")
        .and_then(Value::as_array)
        .is_some_and(|argv| {
            argv.first().and_then(Value::as_str) == Some("p2p")
                || (argv.first().and_then(Value::as_str) == Some("help")
                    && argv.get(1).and_then(Value::as_str) == Some("p2p"))
        });
    if is_db_prefixed {
        Tool::call(
            &DbTool::for_p2p(tool.clone()),
            serde_json::from_value(value).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .map_err(|error| error.to_string())
    } else {
        tool.call_p2p(
            serde_json::from_value(value).unwrap(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .map_err(|error| error.to_string())
    }
}

async fn call(tool: &P2pTool, value: Value) -> Value {
    let output = call_raw(tool, value).await.unwrap();
    serde_json::from_str(&output).unwrap()
}

#[nuclei::test]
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
    assert!(
        call_raw(&server_readonly, json!({"argv":["enrollment","offer"]}))
            .await
            .unwrap_err()
            .contains("mutations are disabled")
    );
    assert!(call_raw(
        &server_readonly,
        json!({"argv":["enrollment","renewal-policy"],"options":{"auto_renew":true}}),
    )
    .await
    .unwrap_err()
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
    assert_eq!(
        offer["observations"]["joining_node_call"],
        json!({"argv":["p2p","enrollment","request"]}),
    );
    assert!(!offer["observations"].to_string().contains("OFFER_TOKEN"));
    let offer_token = offer["outcome"]["offer_token"].as_str().unwrap();
    let mut replay_call = offer["observations"]["joining_node_call"].clone();
    replay_call["options"] = json!({"offer_token": offer_token, "name": "Ivan's laptop"});
    let replayed: serde_json::Value = serde_json::from_str(
        &Tool::call(
            &DbTool::for_p2p(candidate_tool.clone()),
            serde_json::from_value(replay_call).expect("joining_node_call parses as DbParams"),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(replayed["outcome"]["candidate_peer"], candidate_peer);
    let request = json!({"argv":["enrollment","request"],"options":{"offer_token":offer_token,"name":"Ivan's laptop"}});
    let readonly = P2pTool::new(
        candidate.node.clone(),
        Some(candidate.node_identity.clone()),
        None,
        false,
    );
    assert!(call_raw(&readonly, request.clone())
        .await
        .unwrap_err()
        .contains("mutations are disabled"));
    let requested = call(&candidate_tool, request.clone()).await;
    let request_id = requested["outcome"]["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(requested["outcome"]["peer_id"], server_peer);
    assert_eq!(requested["outcome"]["peer_did"], server.node_identity.did());
    assert_eq!(
        requested["outcome"]["candidate_did"],
        candidate.node_identity.did()
    );
    assert_eq!(requested["outcome"]["candidate_peer"], candidate_peer);
    assert_eq!(requested["outcome"]["candidate_name"], "Ivan's laptop");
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
    assert_eq!(entry["candidate_name"], "Ivan's laptop");
    for invalid in [json!(0), json!(7_776_001), json!(-1), json!(1.5)] {
        let error = call_raw(
            &server_tool,
            json!({
                "argv": ["enrollment", "approve", request_id],
                "options": { "level": "operator", "lease_seconds": invalid }
            }),
        )
        .await
        .unwrap_err();
        assert!(error.contains("lease_seconds"), "{error}");
    }
    let mut approve = approve;
    approve["options"]["lease_seconds"] = json!(7_776_000);
    let refused = call_raw(&server_tool, approve).await.unwrap_err();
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
    let pairing = &paired["outcome"]["pairings"][0];
    assert_eq!(pairing["peer_id"], candidate_peer, "{paired}");
    assert_eq!(pairing["peer_did"], candidate.node_identity.did());
    assert_eq!(pairing["admitted"], false);
    assert_eq!(pairing["replicating"], false);
    let network = call(&server_readonly, json!({"argv":["network","list"]})).await;
    let member = &network["outcome"]["peers"][0];
    assert_eq!(member["peer_id"], candidate_peer, "{network}");
    assert_eq!(member["node_did"], candidate.node_identity.did());
    assert_eq!(member["display_name"], "Ivan's laptop");
    let found = call(
        &server_readonly,
        json!({"argv":["network","get",candidate_peer]}),
    )
    .await;
    assert_eq!(
        found["outcome"]["enrolled_peer"]["peer_id"], candidate_peer,
        "{found}"
    );
    let own = call(
        &server_readonly,
        json!({"argv":["network","get",server_peer]}),
    )
    .await;
    assert!(own["outcome"]["enrolled_peer"].is_null(), "{own}");
    assert_eq!(own["next_call"], json!({"argv":["p2p","network","list"]}));
    let listed = call(
        &server_readonly,
        json!({"argv":["collections","list",candidate_peer]}),
    )
    .await;
    assert!(listed["outcome"]["peers"].is_array(), "{listed}");
    let read_only = call_raw(
        &server_readonly,
        json!({
            "argv": ["collections", "add", candidate_peer],
            "options": {"collections": ["DeploymentNote"]}
        }),
    )
    .await
    .unwrap_err();
    assert!(read_only.contains("mutations are disabled"), "{read_only}");
    let managed = call_raw(
        &server_tool,
        json!({
            "argv": ["collections", "remove", candidate_peer],
            "options": {"collections": ["Network"]}
        }),
    )
    .await
    .unwrap_err();
    assert!(managed.contains("Gents-managed collection"), "{managed}");
    let unregistered = call_raw(
        &server_tool,
        json!({
            "argv": ["collections", "pull", "DeploymentNote"]
        }),
    )
    .await
    .unwrap_err();
    assert!(unregistered.contains("not registered"), "{unregistered}");
    let malformed = call_raw(
        &server_tool,
        json!({"argv":["schema","sync"],"options":{"version_ids":[]}}),
    )
    .await
    .unwrap_err();
    assert!(malformed.contains("version_ids must hold"), "{malformed}");

    let add = json!({
        "argv": ["collections", "add", candidate_peer],
        "options": {"collections": ["EnrolledNote"]}
    });
    let unreached = call_raw(&server_tool, add.clone()).await.unwrap_err();
    assert!(unreached.contains("no route receipt"), "{unreached}");
    for store in [&server, &candidate] {
        store
            .node
            .add_collection("type EnrolledNote { text: String }")
            .await
            .unwrap();
    }
    let cancel = nuclei::sync::CancellationToken::new();
    let (owner, authority) = gents_p2p::p2p_reconcile::enrollment_authority_channel();
    let loops = [
        nuclei::spawn(gents_p2p::p2p_reconcile::run_enrollment_reconciler(
            server.node.clone(),
            server.node_identity.clone(),
            owner,
            Default::default(),
            cancel.child_token(),
        )),
        nuclei::spawn({
            let admission = gents_p2p::p2p_reconcile::run_peer_admission(
                server.node.clone(),
                server.node_identity.clone(),
                authority,
                Default::default(),
                cancel.child_token(),
            );
            async move { Ok(admission.await?) }
        }),
    ];
    let pairing = async || {
        let paired = call(
            &server_tool,
            json!({"argv":["pairings","get",candidate_peer]}),
        )
        .await;
        paired["outcome"]["pairings"][0].clone()
    };
    let admitted = gents_store::test_support::read_when_changed(
        &server.node,
        "NetworkEnrollmentRouteReceipt",
        "the member's route receipt",
        async || {
            let pairing = pairing().await;
            if pairing["admitted"] == true {
                Ok(pairing)
            } else {
                Err(format!("the member is not admitted: {pairing}"))
            }
        },
    )
    .await;
    assert_eq!(admitted["collections"], json!([]), "{admitted}");
    assert_eq!(admitted["replicating"], false, "{admitted}");

    gents_store::config_client::ConfigAccess::local_as(
        server.node.clone(),
        identity::Did::new(server.node_identity.did()).unwrap(),
    )
    .write(
        "test.p2p.enrolled_note",
        r#"mutation { create_EnrolledNote(input: {text: "before-add"}) { _docID } }"#,
    )
    .await
    .unwrap();
    let added = call(&server_tool, add).await;
    assert_eq!(added["outcome"]["added"], json!(["EnrolledNote"]));
    gents_store::test_support::rows_when(
        &candidate.node,
        "EnrolledNote",
        "{ EnrolledNote { text } }",
        |data| {
            data["EnrolledNote"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row["text"] == "before-add"))
        },
    )
    .await;
    let replicating = pairing().await;
    assert_eq!(replicating["collections"], json!(["EnrolledNote"]));
    assert_eq!(replicating["replicating"], true, "{replicating}");
    cancel.cancel();
    for running in loops {
        running.await.unwrap();
    }
}

#[nuclei::test]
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
        let outcome = match call_raw(&tool, arguments).await {
            Ok(_) => "answered",
            Err(text) => {
                if text.contains("running node identity is unavailable") {
                    "identity_unavailable"
                } else if text.contains("requires the running node DID") {
                    "foreign_actor"
                } else if text.contains("invalid transport peer ID") {
                    assert!(
                        text.contains(r#"next call: db {"argv":["p2p","network","list"]}"#),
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

#[nuclei::test]
async fn schema_sync_answers_with_the_versions_this_node_holds() {
    let db = gents_session::test_support::test_p2p_db("engineer-p2p-schema-sync").await;
    let elsewhere =
        gents_session::test_support::test_p2p_db("engineer-p2p-schema-sync-elsewhere").await;
    db.node
        .add_collection("type SyncHeld { name: String }")
        .await
        .unwrap();
    elsewhere
        .node
        .add_collection("type SyncElsewhere { name: String }")
        .await
        .unwrap();
    let held = db
        .node
        .get_collection("SyncHeld")
        .unwrap()
        .unwrap()
        .version_id;
    let unheld = elsewhere
        .node
        .get_collection("SyncElsewhere")
        .unwrap()
        .unwrap()
        .version_id;
    let tool = P2pTool::new(db.node.clone(), Some(db.node_identity.clone()), None, true);

    let partial = call(
        &tool,
        json!({"argv":["schema","sync"],"options":{"version_ids":[held, unheld]}}),
    )
    .await;
    assert_eq!(partial["outcome"]["confirmed_version_ids"], json!([held]));
    assert_eq!(partial["outcome"]["missing_version_ids"], json!([unheld]));
    assert_eq!(partial["next_call"], json!({"argv":["p2p","status"]}));

    let whole = call(
        &tool,
        json!({"argv":["schema","sync"],"options":{"version_ids":[held]}}),
    )
    .await;
    assert_eq!(whole["outcome"]["missing_version_ids"], json!([]));
    assert_eq!(
        whole["next_call"],
        json!({"argv":["schema","collection","list"]})
    );

    let (_, elsewhere_addr) = wait_for_peer_identity(&elsewhere.node).await;
    let admin = gents_p2p::p2p_reconcile::EmbeddedRemoteP2pAdmin::new(db.node.clone());
    let mut peer_changes = db.node.subscribe(&[defra_node::EventName::PeerConnection]);
    gents_p2p::p2p_reconcile::RemoteP2pAdmin::connect(&admin, &[elsewhere_addr])
        .await
        .unwrap();
    let deadline = nuclei::time::Instant::now() + gents_store::test_support::STALL_CEILING;
    while gents_p2p::p2p_reconcile::RemoteP2pAdmin::active_peers(&admin)
        .await
        .unwrap()
        .is_empty()
    {
        nuclei::time::timeout_at(deadline, peer_changes.recv())
            .await
            .expect("peer did not connect before schema sync")
            .expect("peer connection subscription closed");
    }
    let synced_inactive = call(
        &tool,
        json!({"argv":["schema","sync"],"options":{"version_ids":[unheld]}}),
    )
    .await;
    assert_eq!(
        synced_inactive["outcome"]["confirmed_version_ids"],
        json!([unheld])
    );
    assert_eq!(
        synced_inactive["outcome"]["inactive_version_ids"],
        json!([unheld])
    );
    assert_eq!(synced_inactive["outcome"]["missing_version_ids"], json!([]));
    assert_eq!(
        synced_inactive["next_call"],
        json!({"argv":["schema","version","get",unheld]})
    );
    assert!(
        synced_inactive["observations"]["activation"]
            .as_str()
            .unwrap()
            .contains("next_call.args"),
        "{synced_inactive}"
    );
    let resynced = call(
        &tool,
        json!({"argv":["schema","sync"],"options":{"version_ids":[unheld]}}),
    )
    .await;
    assert_eq!(
        resynced["outcome"]["inactive_version_ids"],
        json!([]),
        "already-held inactive version must not be reported as newly synced: {resynced}"
    );
    let schema_help = call(&tool, json!({"argv":["help","schema"]})).await;
    let schema_help_text = schema_help["outcome"]["help"].as_str().unwrap();
    assert!(
        schema_help_text.contains("inactive_version_ids")
            && schema_help_text.contains("next_call.args"),
        "{schema_help}"
    );
    let collections_help = call(&tool, json!({"argv":["help","collections"]})).await;
    assert!(
        collections_help["outcome"]["help"]
            .as_str()
            .unwrap()
            .contains("every receiving node's node DID"),
        "{collections_help}"
    );
}

#[nuclei::test]
async fn help_scopes_replication_to_administered_collections() {
    let db = gents_session::test_support::test_p2p_db("engineer-p2p-discovery").await;
    let tool = P2pTool::new(db.node.clone(), Some(db.node_identity.clone()), None, false);
    for argv in [json!(["help", "sync"]), json!(["help", "documents"])] {
        let error = call_raw(&tool, json!({"argv":argv})).await.unwrap_err();
        assert!(error.contains(r#"{"argv":["help","p2p"]}"#), "{error}");
    }
    for argv in [json!(["replicators", "list"]), json!(["sync", "documents"])] {
        let unknown = call_raw(&tool, json!({"argv":argv})).await.unwrap_err();
        assert!(
            unknown.contains(r#"next call: db {"argv":["help","p2p"]}"#),
            "{unknown}"
        );
    }
    let scope = call(&tool, json!({"argv":["help","scope"]})).await;
    assert_eq!(scope["outcome"]["grant"], json!({"mutations": false}));
    let scope_help = scope["outcome"]["help"].as_str().unwrap();
    assert!(
        scope_help.contains("Enrollment alone starts no application sync"),
        "{scope_help}"
    );
    assert!(scope_help.contains("never replicated"), "{scope_help}");
    let collections = call(&tool, json!({"argv":["help","collections"]})).await;
    let collections_help = collections["outcome"]["help"].as_str().unwrap();
    assert!(
        collections_help.contains("reader and writer"),
        "{collections_help}"
    );
    let pairings = call(&tool, json!({"argv":["help","pairings"]})).await;
    assert!(pairings["outcome"]["help"]
        .as_str()
        .unwrap()
        .contains("Read-only view of enrolled peers"));
    let status = call(&tool, json!({"argv":["status"]})).await;
    assert_eq!(status["outcome"]["node_did"], db.node_identity.did());
    assert!(status["observations"]["sync"].get("pending_dags").is_some());
    assert!(status["observations"]["sync"]
        .get("car_served_cids")
        .is_none());
    let detailed = call(&tool, status["observations"]["details_call"].clone()).await;
    assert!(detailed["observations"]["sync"]
        .get("car_served_cids")
        .is_some());
}

#[nuclei::test]
async fn argv_options_schema_and_progressive_help_guide_p2p_calls() {
    let db = gents_session::test_support::test_p2p_db("engineer-p2p-typed").await;
    let tool = P2pTool::new(db.node.clone(), Some(db.node_identity.clone()), None, true);
    let db_tool = DbTool::for_p2p(tool.clone());
    let schema = Tool::definition(&db_tool, String::new()).await.parameters;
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
        json!({"argv":["p2p","status"],"options":{"details":true}})
    );
    let help = call(&tool, json!({"argv":["help","enrollment"]})).await;
    assert!(help["outcome"]["help"]
        .as_str()
        .unwrap()
        .contains(r#"{"argv":["p2p","enrollment","offer"]}"#));
    let description = Tool::definition(&db_tool, String::new()).await.description;
    assert!(
        description.contains("p2p")
            && description.contains(r#"["help",SUB]"#)
            && !description.contains("enrollment_pending and enrollment_approve;"),
        "the joining steps live only in help topic enrollment: {description}"
    );
    assert!(
        gents_core_packs::engineer_prompt().contains("`gents::node_admin`")
            && !gents_core_packs::engineer_prompt().contains("`enrollment_request` on the joiner"),
        "the Engineer prompt defers P2P administration to gents::node_admin instead of repeating enrollment steps"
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
        (
            json!({"argv":["enrollment","approve","enroll-x"]}),
            "approval needs a level",
        ),
        (
            json!({"argv":["enrollment","approve","enroll-x"],"options":{"level":"admin"}}),
            "use `peer`, `participant` or `operator`",
        ),
        (
            json!({"argv":["enrollment","approve","enroll-x"],"options":{"level":"peer","agents":["worker"]}}),
            "a peer uses no Agent",
        ),
        (
            json!({"argv":["enrollment","approve","enroll-x"],"options":{"level":"operator","agents":["worker"]}}),
            "needs the `participant` level",
        ),
    ] {
        let error = call_raw(&tool, args.clone()).await.unwrap_err();
        assert!(error.contains(expected), "{args}: {error}");
        assert!(
            error.contains(r#"next call: db {"argv":["help","p2p""#),
            "{args}: {error}"
        );
        assert_eq!(error.matches("next call:").count(), 1, "{args}: {error}");
    }
}

#[nuclei::test]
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
        let refused = call_raw(
            &server_tool,
            json!({"argv":["enrollment","offer"],"options":{"valid_for_secs":valid_for_secs}}),
        )
        .await
        .unwrap_err();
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
    let refused_without_agent = call_raw(
        &server_tool_without_agent,
        json!({"argv":["enrollment","deny",denied_id]}),
    )
    .await
    .unwrap_err();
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
    let error = call_raw(
        &server_tool,
        json!({"argv":["enrollment","approve",ids[1]],"options":{"level":"operator"}}),
    )
    .await
    .unwrap_err();
    assert!(error.contains("challenge is reused"), "{error}");
    assert!(error.contains("single use"), "{error}");
    assert!(
        error.contains(r#"next call: db {"argv":["p2p","enrollment","offer"]}"#),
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

#[nuclei::test]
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

fn decision_call(verb: &str, request_id: &str) -> Value {
    let mut call = json!({"argv":["enrollment",verb,request_id]});
    if verb == "approve" {
        call["options"] = json!({"level":"operator"});
    }
    call
}

#[nuclei::test]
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
        let err = call_raw(&base_server_tool, decision_call(verb, &request1))
            .await
            .unwrap_err();
        assert!(err.contains("no Agent identity"), "{verb}: {err}");
    }

    // Non-administrator Agents (even with enable_p2p_mutations=true and runtime_reader)
    // are refused by ACP for approve and deny, and the request remains pending.
    for (label, tool) in [
        ("unrelated", &unrelated_tool),
        ("runtime_reader", &reader_tool),
    ] {
        for verb in ["approve", "deny"] {
            let err = call_raw(tool, decision_call(verb, &request1))
                .await
                .unwrap_err();
            assert!(
                !err.contains("mutations are disabled"),
                "{label} {verb} failed for wrong reason: {err}"
            );
        }
    }
    // The peer level grants nothing, and is refused to them all the same:
    // nothing is recorded for the member.
    for (label, tool) in [
        ("unrelated", &unrelated_tool),
        ("runtime_reader", &reader_tool),
    ] {
        let err = call_raw(
            tool,
            json!({"argv":["enrollment","approve",request1],"options":{"level":"peer"}}),
        )
        .await
        .unwrap_err();
        assert!(
            !err.contains("mutations are disabled"),
            "{label} peer approval failed for wrong reason: {err}"
        );
    }
    assert_eq!(
        gents_store::identity::load_enrollment_grant_receipts(
            &server.node_access(),
            candidate.node_identity.did(),
        )
        .await
        .unwrap(),
        [],
        "a refused peer approval records no receipt"
    );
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
    let approved = call(&admin_tool, decision_call("approve", &request1)).await;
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
        let err = call_raw(tool, json!({"argv":["enrollment","revoke",request1]}))
            .await
            .unwrap_err();
        assert!(
            !err.contains("mutations are disabled"),
            "{label} revoke failed for wrong reason: {err}"
        );
    }
    let history = call(&admin_tool, json!({"argv":["enrollment","history"]})).await;
    assert_eq!(
        history["outcome"]["history"][0]["state"], "approved",
        "{history}"
    );
    assert_eq!(
        history["outcome"]["history"][0]["level"], "operator",
        "{history}"
    );

    // An administrator Agent revokes the approved enrollment.
    let revoked = call(
        &admin_tool,
        json!({"argv":["enrollment","revoke",request1]}),
    )
    .await;
    assert_eq!(revoked["outcome"]["state"], "revoked", "{revoked}");
    let history = call(&admin_tool, json!({"argv":["enrollment","history"]})).await;
    let ended = &history["outcome"]["history"][0];
    assert_eq!(
        (ended["state"].as_str(), ended["level"].as_str()),
        (Some("revoked"), Some("operator")),
        "{history}"
    );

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

    // An administrator Agent admits the revoked member again as a peer, which
    // joins the network and holds no relation on the Node.
    let offer3 = call(&admin_tool, json!({"argv":["enrollment","offer"]})).await;
    let request3 = request_pending(
        offer3["outcome"]["offer_token"]
            .as_str()
            .unwrap()
            .to_owned(),
    )
    .await;
    let admitted = call(
        &admin_tool,
        json!({"argv":["enrollment","approve",request3],"options":{"level":"peer"}}),
    )
    .await;
    assert_eq!(admitted["outcome"]["state"], "approved", "{admitted}");
    assert!(!server
        .user_access
        .observe_actor_relationship("Node", &node_doc, "administrator", &candidate_did)
        .await
        .unwrap());
    let history = call(&admin_tool, json!({"argv":["enrollment","history"]})).await;
    let levels: Vec<_> = history["outcome"]["history"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            (
                entry["request_id"].as_str().unwrap(),
                entry["state"].as_str().unwrap(),
                entry["level"].as_str(),
            )
        })
        .collect();
    assert!(
        levels.contains(&(request3.as_str(), "approved", Some("peer")))
            && levels.contains(&(request2.as_str(), "denied", None)),
        "{history}"
    );
    let entry = |history: &Value, request: &str| {
        history["outcome"]["history"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["request_id"] == request)
            .unwrap_or_else(|| panic!("{request} is not in {history}"))
            .clone()
    };
    assert!(
        entry(&history, &request3).get("agents").is_none(),
        "a peer names no Agents: {history}"
    );

    // Widened to a participant, the member's entry names the Agents shared.
    server
        .create_agent("Shared", &gents_inference::resolved::ProviderProfilePolicy)
        .await;
    let offer4 = call(&admin_tool, json!({"argv":["enrollment","offer"]})).await;
    let request4 = request_pending(
        offer4["outcome"]["offer_token"]
            .as_str()
            .unwrap()
            .to_owned(),
    )
    .await;
    let widened = call(
        &admin_tool,
        json!({"argv":["enrollment","approve",request4],"options":{"level":"participant"}}),
    )
    .await;
    assert_eq!(widened["outcome"]["state"], "approved", "{widened}");
    let history = call(&admin_tool, json!({"argv":["enrollment","history"]})).await;
    let participant = entry(&history, &request4);
    let shared: Vec<String> = gents_store::identity::load_enrollment_grant_receipts(
        &server.node_access(),
        candidate_did.as_str(),
    )
    .await
    .unwrap()
    .into_iter()
    .find(|receipt| receipt.request_id == request4)
    .and_then(|receipt| match receipt.level() {
        gents_protocol::operations::p2p::EnrollmentLevel::Participant { agents } => Some(agents),
        _ => None,
    })
    .expect("the participant approval recorded its Agents");
    assert!(!shared.is_empty());
    assert_eq!(
        (
            &participant["state"],
            &participant["level"],
            &participant["agents"]
        ),
        (&json!("approved"), &json!("participant"), &json!(shared)),
        "{history}"
    );

    // An approval the runtime decided without a grant has no receipt, so its
    // entry reports no level.
    let offer5 = call(&admin_tool, json!({"argv":["enrollment","offer"]})).await;
    let request5 = request_pending(
        offer5["outcome"]["offer_token"]
            .as_str()
            .unwrap()
            .to_owned(),
    )
    .await;
    gents_p2p::p2p_reconcile::GraphqlEnrollmentStore::new(
        server.node.clone(),
        server.node_identity.clone(),
    )
    .decide_request_with_lease(
        &request5,
        gents_protocol::enrollment::EnrollmentDecisionKind::Approved,
        std::time::Duration::from_secs(3600),
    )
    .await
    .unwrap();
    let history = call(&admin_tool, json!({"argv":["enrollment","history"]})).await;
    let ungranted = entry(&history, &request5);
    assert_eq!(ungranted["state"], "approved", "{history}");
    assert!(
        ungranted.get("level").is_none() && ungranted.get("agents").is_none(),
        "{history}"
    );
}

#[nuclei::test]
async fn p2p_help_flags_and_options_validation() {
    let store = gents_session::test_support::test_p2p_db("p2p-help-flags").await;
    let tool = P2pTool::new(
        store.node.clone(),
        Some(store.node_identity.clone()),
        None,
        false,
    );

    let collections_help = call(&tool, json!({"argv":["collections","add","--help"]})).await;
    let collections_text = collections_help["outcome"]["help"].as_str().unwrap();
    assert!(
        collections_text.contains("collections")
            && !collections_text.contains(r#""collections","add""#),
        "read-only collections help must not advertise mutating verbs: {collections_help}"
    );
    let mutating_tool = P2pTool::new(
        store.node.clone(),
        Some(store.node_identity.clone()),
        None,
        true,
    );
    let mutating_collections_help = call(
        &mutating_tool,
        json!({"argv":["collections","add","--help"]}),
    )
    .await;
    let mutating_text = mutating_collections_help["outcome"]["help"]
        .as_str()
        .unwrap();
    assert!(
        mutating_text.contains(r#""collections","add""#)
            && mutating_text.contains("config policy grant"),
        "{mutating_collections_help}"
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

    let with_options_err = call_raw(
        &tool,
        json!({"argv":["help","pairings"],"options":{"details":true}}),
    )
    .await
    .unwrap_err();
    assert!(
        with_options_err.contains("help does not accept options")
            && with_options_err.contains(r#"{"argv":["help","p2p"]}"#),
        "{with_options_err}"
    );

    let unknown_topic_err = call_raw(&tool, json!({"argv":["help","bogus"]}))
        .await
        .unwrap_err();
    assert!(
        unknown_topic_err.contains(r#"{"argv":["help","p2p"]}"#),
        "{unknown_topic_err}"
    );
}

#[nuclei::test]
async fn db_p2p_help_advertises_mutate_only_as_the_lean_model() {
    use gents_lean_vocab::families::tool_policy_advertised_surface_db_p2p_advertises_mutate as family;
    let store = gents_session::test_support::test_p2p_db("p2p-help-lean").await;
    let cases = family::cases();
    assert_eq!(cases.len(), 4);
    for case in cases {
        let p2p = P2pTool::new(
            store.node.clone(),
            Some(store.node_identity.clone()),
            None,
            case.input.mutate_enabled,
        );
        let db = if case.input.granted {
            DbTool::for_p2p(p2p)
        } else {
            DbTool::new()
        };
        let mut combined = String::new();
        for topic in [
            json!(["help", "p2p"]),
            json!(["help", "p2p", "collections"]),
            json!(["help", "p2p", "schema"]),
            json!(["help", "p2p", "pairings"]),
            json!(["help", "p2p", "enrollment"]),
        ] {
            if let Ok(out) = Tool::call(
                &db,
                serde_json::from_value(json!({"argv": topic})).unwrap(),
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            {
                let parsed: Value = serde_json::from_str(&out).unwrap();
                combined.push_str(parsed["outcome"]["help"].as_str().unwrap_or(&out));
                combined.push('\n');
            }
        }
        let advertises_mutating = combined.contains("collections\",\"add")
            || combined.contains("collections\",\"remove")
            || combined.contains("collections\",\"pull")
            || combined.contains("schema\",\"sync")
            || combined.contains("enrollment\",\"offer")
            || combined.contains("enrollment\",\"approve")
            || combined.contains("enrollment\",\"deny")
            || combined.contains("enrollment\",\"revoke");
        case.check(advertises_mutating);
    }
}
