use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use gents_loop::session_hook::ForegroundResult;
use gents_loop::tool::ToolDyn;
use gents_loop::tool_call_lifecycle::ToolOutcome;
use gents_protocol::mcp::{MCP_NAME_HEADER, PROTOCOL_VERSION, TASKS_EXTENSION_ID};
use gents_store::test_support::rows_when;
use gents_store::test_support::snapshot_reader::SnapshotReader;
use gents_tools::mcp::meta::{CallToolTool, MetaToolContext, CALL_TOOL_NAME};
use nuclei::io::{AsyncReadExt, AsyncWriteExt};
use nuclei::sync::CancellationToken;
use serde_json::{json, Value};

use super::*;

struct RecordedHttpRequest {
    method: String,
    id: Value,
    params: Value,
    mcp_name: Option<String>,
}

async fn spawn_mcp_2026_http_server<F>(handler: F) -> (u16, nuclei::Task<()>)
where
    F: Fn(&RecordedHttpRequest) -> Value + Send + Sync + 'static,
{
    let listener = nuclei::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local MCP 2026 fixture server");
    let port = listener.local_addr().expect("local addr").port();
    let handler = Arc::new(handler);
    let task = nuclei::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let handler = Arc::clone(&handler);
            nuclei::spawn(async move {
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                let header_end = loop {
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                };
                let headers = String::from_utf8_lossy(&raw[..header_end]);
                let content_length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                let mcp_name = headers.lines().find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.trim()
                        .eq_ignore_ascii_case(MCP_NAME_HEADER)
                        .then(|| value.trim().to_owned())
                });
                while raw.len() < header_end + content_length {
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                }
                let body_bytes = &raw[header_end..raw.len().min(header_end + content_length)];
                let Ok(rpc) = serde_json::from_slice::<Value>(body_bytes) else {
                    return;
                };
                let req = RecordedHttpRequest {
                    method: rpc["method"].as_str().unwrap_or("").to_owned(),
                    id: rpc["id"].clone(),
                    params: rpc["params"].clone(),
                    mcp_name,
                };
                let response_body = match req.method.as_str() {
                    "server/discover" => json!({
                        "jsonrpc": "2.0",
                        "id": req.id,
                        "result": {
                            "resultType": "complete",
                            "supportedVersions": [PROTOCOL_VERSION],
                            "capabilities": {
                                "tools": {},
                                "extensions": { TASKS_EXTENSION_ID: {} }
                            },
                            "ttlMs": 0,
                            "cacheScope": "private"
                        }
                    }),
                    "tools/list" => json!({
                        "jsonrpc": "2.0",
                        "id": req.id,
                        "result": {
                            "resultType": "complete",
                            "tools": [{
                                "name": "deploy_release",
                                "description": "Deploy a release with approval",
                                "inputSchema": {
                                    "type": "object",
                                    "properties": { "release": { "type": "string" } },
                                    "required": ["release"]
                                }
                            }]
                        }
                    }),
                    _ => handler(&req),
                };
                let payload = response_body.to_string();
                let http = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                let _ = stream.write_all(http.as_bytes()).await;
            })
            .detach();
        }
    });
    (port, task)
}

struct McpTaskFixture {
    agent_home: gents_session::test_support::AgentHome,
    hook: DefraSessionHook,
    session_id: String,
    deadline: chrono::DateTime<chrono::Utc>,
    service_id: String,
    ctx: MetaToolContext,
}

impl McpTaskFixture {
    async fn start(test_name: &str, request_id: &str, service_id: &str, port: u16) -> Self {
        use gents_documents::{
            apply_desired_state_plan, DesiredStateApplyDocument, DesiredStateApplyPlan,
        };

        let agent_home = gents_session::test_support::AgentHome::start(test_name).await;
        let node = agent_home.store.node.clone();
        let node_did = agent_home.node_did().to_owned();
        let escaped_did = gents_store::graphql::escape_graphql_string(&node_did);
        let node_rows = agent_home
            .user_access
            .read_data(&format!(
                r#"{{ Node(filter: {{ node_did: {{ _eq: "{escaped_did}" }} }}) {{ _docID }} }}"#
            ))
            .await;
        let node_doc_id = node_rows["Node"][0]["_docID"]
            .as_str()
            .expect("SignedHome Node _docID")
            .to_owned();
        let value = json!({
            "node_did": node_did,
            "service_id": service_id,
            "display_name": service_id,
            "description": "MCP 2026 task test service",
            "hostname": "127.0.0.1",
            "mcp_port": port,
            "mcp_path": "/mcp",
            "enabled": true
        });
        let plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
            collection: gents_store::collection::Collection::ToolServiceRegistry,
            add: value.clone(),
            update: value,
        }])
        .expect("plan");
        let agent_did = identity::Did::new(agent_home.agent_did()).expect("agent did");
        agent_home
            .user_access
            .transact_write("test.mcp_tasks.service", |txn| {
                let plan = &plan;
                let node_doc_id = &node_doc_id;
                let agent_did = &agent_did;
                Box::pin(async move {
                    txn.add_actor_relationship("Node", node_doc_id, "runtime_reader", agent_did)
                        .await?;
                    apply_desired_state_plan(
                        txn,
                        plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                })
            })
            .await
            .expect("seed MCP service");

        let mut hook = DefraSessionHook::with_identity(
            node.clone(),
            agent_home.node_did(),
            FailurePolicy::default(),
        );
        let session_id = hook.session_id().await.expect("hook session");
        let claimed = gents_session::test_support::ClaimedRequest::client_signed(
            &agent_home.home,
            &agent_home.binding,
        )
        .ids(request_id, &session_id)
        .drive(gents_session::test_support::Stage::Claimed)
        .await;
        hook.actor = Some(agent_did.clone());
        hook = hook
            .with_managed_identity(agent_home.agent_identity.as_ref())
            .expect("bind hook to managed agent identity");
        let deadline = bind_claimed_hook_request(&hook, claimed.lifecycle).await;
        let ctx = MetaToolContext {
            actor: agent_did,
            node,
            mcp_pool: gents_session::mcp::pool::McpPool::new(),
            health: gents_session::mcp::health::ServiceHealthMap::new(),
            local_hostname: "127.0.0.1".to_owned(),
            local_subnet: None,
            node_did: hook.node_did.clone(),
            allowed_mcp_service_ids: vec![service_id.to_owned()],
            remote_tools: gents_documents::RemoteTools {
                services: vec![gents_documents::RemoteServiceTools {
                    mcp_service_id: service_id.to_owned(),
                    tool_names: vec!["deploy_release".to_owned()],
                    ..Default::default()
                }],
            },
            configuration: gents_inference::resolved::ResolvedConfiguration::Static,
        };

        Self {
            agent_home,
            hook,
            session_id,
            deadline,
            service_id: service_id.to_owned(),
            ctx,
        }
    }

    async fn run_foreground_deploy(&self, call_id: &str) -> (String, ForegroundResult) {
        let args = json!({
            "service_id": self.service_id,
            "tool_name": "deploy_release",
            "arguments": { "release": "v2" }
        })
        .to_string();
        let mut lifecycle = accepted_hook_tool_lifecycle(
            &self.hook,
            call_id,
            CALL_TOOL_NAME,
            &args,
            self.deadline,
            gents_protocol::tool_call::AwaitMode::Foreground,
        )
        .await;
        lifecycle.start_running().await.unwrap();
        let tool_doc = lifecycle.doc_id().unwrap().to_owned();
        self.hook
            .in_flight_lifecycles
            .lock()
            .await
            .insert(call_id.to_owned(), lifecycle);

        let scope_call = gents_loop::tool_call_lifecycle::runtime::ToolScopeEntry::new(
            Some(self.deadline),
            CancellationToken::new(),
        )
        .call();
        let tool = CallToolTool::new(self.ctx.clone());
        let call_args = args.clone();
        let foreground: gents_loop::session_hook::ForegroundCall =
            Box::new(move |envelope, _cleanup| {
                Box::pin(async move {
                    let outcome = ToolDyn::call(&tool, call_args, &envelope).await;
                    ToolOutcome::from_dispatch(CALL_TOOL_NAME, outcome)
                })
            });
        let result = self
            .hook
            .run_backgroundable_foreground(CALL_TOOL_NAME, call_id, &args, foreground, &scope_call)
            .await;
        (tool_doc, result)
    }

    async fn shutdown(self, server: nuclei::Task<()>) {
        server.abort();
        self.agent_home.store.node.shutdown().await.unwrap();
    }
}

fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339()
}

#[nuclei::test]
async fn mcp_2026_task_promotes_foreground_call_streams_output_and_delivers_completion() {
    let poll_count = Arc::new(AtomicUsize::new(0));
    let poll_count_srv = Arc::clone(&poll_count);
    let created_srv = now_rfc3339();
    let (port, server) = spawn_mcp_2026_http_server(move |req| match req.method.as_str() {
        "tools/call" => json!({
            "jsonrpc": "2.0",
            "id": req.id,
            "result": {
                "resultType": "task",
                "taskId": "task-deploy-1",
                "status": "working",
                "statusMessage": "Deploying release v2",
                "createdAt": created_srv,
                "lastUpdatedAt": created_srv,
                "ttlMs": 60000,
                "pollIntervalMs": 100
            }
        }),
        "tasks/get" => {
            assert_eq!(req.mcp_name.as_deref(), Some("task-deploy-1"));
            let count = poll_count_srv.fetch_add(1, Ordering::SeqCst) + 1;
            if count == 1 {
                json!({
                    "jsonrpc": "2.0",
                    "id": req.id,
                    "result": {
                        "resultType": "complete",
                        "taskId": "task-deploy-1",
                        "status": "completed",
                        "statusMessage": "Release v2 live",
                        "createdAt": created_srv,
                        "lastUpdatedAt": now_rfc3339(),
                        "ttlMs": 60000,
                        "pollIntervalMs": 100,
                        "result": {
                            "resultType": "complete",
                            "content": [{ "type": "text", "text": "release v2 deployed" }],
                            "isError": false
                        }
                    }
                })
            } else {
                json!({ "jsonrpc": "2.0", "id": req.id, "error": { "code": -32000, "message": "unexpected extra poll" } })
            }
        }
        _ => json!({ "jsonrpc": "2.0", "id": req.id, "error": { "code": -32601, "message": "unknown" } }),
    })
    .await;

    let fixture = McpTaskFixture::start(
        "mcp-2026-task-promotes-foreground-call",
        "mcp-task-req",
        "wrasse",
        port,
    )
    .await;
    let (tool_doc, result) = fixture.run_foreground_deploy("mcp-call-1").await;

    let ForegroundResult::Backgrounded(receipt) = result else {
        let detail = match result {
            ForegroundResult::Settled(outcome) => format!("{outcome:?}"),
            ForegroundResult::Backgrounded(_) => unreachable!(),
        };
        panic!("expected ForegroundResult::Backgrounded for non-terminal MCP task, got {detail}");
    };
    let receipt_json: Value = serde_json::from_str(&receipt).expect("receipt json");
    assert_eq!(receipt_json["tool_call_id"], "mcp-call-1");
    assert_eq!(receipt_json["mcp_task_id"], "task-deploy-1");
    assert_eq!(receipt_json["await_mode"], "background");
    assert_eq!(receipt_json["status"], "running");
    assert_eq!(receipt_json["task_status"], "working");

    let access = fixture.hook.actor_access().unwrap();
    let tool_query = format!(
        r#"{{ AgentToolCall(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ _docID lifecycle_state await_mode }} }}"#,
        gents_store::graphql::escape_graphql_string(&tool_doc),
    );
    let completed = rows_when(&access, "AgentToolCall", &tool_query, |rows| {
        rows["AgentToolCall"][0]["lifecycle_state"] == "completed"
    })
    .await;
    assert_eq!(completed["AgentToolCall"][0]["await_mode"], "background");

    let segment_query = format!(
        r#"{{ AgentOutputSegment(filter: {{ session_id: {{ _eq: "{}" }} }}) {{ payload }} }}"#,
        gents_store::graphql::escape_graphql_string(&fixture.session_id),
    );
    rows_when(&access, "AgentOutputSegment", &segment_query, |rows| {
        rows["AgentOutputSegment"].as_array().is_some_and(|items| {
            items.iter().any(|row| {
                row["payload"].as_str().is_some_and(|p| {
                    p.contains("[mcp task task-deploy-1] working: Deploying release v2")
                })
            })
        })
    })
    .await;

    let completion_query = format!(
        r#"{{ AgentRequest(filter: {{ session_id: {{ _eq: "{}" }}, execution_origin: {{ _eq: "scheduled" }} }}) {{ _docID input }} }}"#,
        gents_store::graphql::escape_graphql_string(&fixture.session_id),
    );
    let wakes = rows_when(&access, "AgentRequest", &completion_query, |rows| {
        rows["AgentRequest"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
    })
    .await;

    let messages = access
        .read_data(&format!(
            r#"{{ AgentMessage(filter: {{ session_id: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
            gents_store::graphql::escape_graphql_string(&fixture.session_id),
        ))
        .await;
    let requester_did = fixture.hook.active_requester_did().await;
    let mut found_completion = false;
    let mut seen_texts = Vec::new();
    for row in messages["AgentMessage"].as_array().unwrap() {
        let (_, message) = gents_session::session::load_canonical_message(
            &access,
            row["_docID"].as_str().unwrap(),
            &fixture.hook.node_did,
            requester_did.as_deref(),
        )
        .await
        .expect("reconstruct canonical AgentMessage");
        if let gents_inference::llm::message::Message::User { content } = message {
            for item in content {
                if let gents_inference::llm::message::UserContent::Text(text) = item {
                    if text.text.contains("<tool-completion")
                        && text.text.contains("release v2 deployed")
                    {
                        found_completion = true;
                    }
                    seen_texts.push(text.text);
                }
            }
        }
    }
    assert!(
        found_completion,
        "background completion <tool-completion> message must deliver the MCP task result; seen={seen_texts:?}, wakes={wakes}"
    );

    fixture.shutdown(server).await;
}

#[nuclei::test]
async fn mcp_2026_task_input_required_opens_and_auto_closes_single_native_mailbox_item() {
    let phase = Arc::new(AtomicUsize::new(0));
    let phase_srv = Arc::clone(&phase);
    let created_srv = now_rfc3339();
    let (port, server) = spawn_mcp_2026_http_server(move |req| match req.method.as_str() {
        "tools/call" => json!({
            "jsonrpc": "2.0",
            "id": req.id,
            "result": {
                "resultType": "task",
                "taskId": "task-approval-1",
                "status": "working",
                "statusMessage": "Submitting approval request",
                "createdAt": created_srv,
                "lastUpdatedAt": created_srv,
                "ttlMs": 60000,
                "pollIntervalMs": 100
            }
        }),
        "tasks/get" => match phase_srv.load(Ordering::SeqCst) {
            0 => json!({
                "jsonrpc": "2.0",
                "id": req.id,
                "result": {
                    "resultType": "complete",
                    "taskId": "task-approval-1",
                    "status": "input_required",
                    "statusMessage": "Approval pending in wrasse",
                    "inputRequests": {
                        "approval": {
                            "method": "elicitation/create",
                            "params": { "message": "Approve production deploy?" }
                        }
                    },
                    "createdAt": created_srv,
                    "lastUpdatedAt": now_rfc3339(),
                    "ttlMs": 60000,
                    "pollIntervalMs": 100
                }
            }),
            1 => json!({
                "jsonrpc": "2.0",
                "id": req.id,
                "result": {
                    "resultType": "complete",
                    "taskId": "task-approval-1",
                    "status": "working",
                    "statusMessage": "Approved, applying changes",
                    "createdAt": created_srv,
                    "lastUpdatedAt": now_rfc3339(),
                    "ttlMs": 60000,
                    "pollIntervalMs": 100
                }
            }),
            _ => json!({
                "jsonrpc": "2.0",
                "id": req.id,
                "result": {
                    "resultType": "complete",
                    "taskId": "task-approval-1",
                    "status": "completed",
                    "statusMessage": "Approved and executed",
                    "createdAt": created_srv,
                    "lastUpdatedAt": now_rfc3339(),
                    "ttlMs": 60000,
                    "pollIntervalMs": 100,
                    "result": {
                        "resultType": "complete",
                        "content": [{ "type": "text", "text": "approved and executed" }],
                        "isError": false
                    }
                }
            }),
        },
        _ => {
            json!({ "jsonrpc": "2.0", "id": req.id, "error": { "code": -32601, "message": "unknown" } })
        }
    })
    .await;

    let fixture = McpTaskFixture::start(
        "mcp-2026-task-input-required-mailbox",
        "mcp-input-req",
        "wrasse",
        port,
    )
    .await;
    let (tool_doc, result) = fixture.run_foreground_deploy("mcp-approval-call").await;
    assert!(matches!(result, ForegroundResult::Backgrounded(_)));

    let access = fixture.hook.actor_access().unwrap();
    let mailbox_query = format!(
        r#"{{ MailboxItem(filter: {{ cause_doc_id: {{ _eq: "{}" }} }}) {{ _docID requester_did status kind action source_kind summary payload }} }}"#,
        gents_store::graphql::escape_graphql_string(&tool_doc),
    );
    let open_items = rows_when(
        &fixture.agent_home.user_access,
        "MailboxItem",
        &mailbox_query,
        |rows| {
            rows["MailboxItem"]
                .as_array()
                .is_some_and(|items| items.len() == 1 && items[0]["status"] == "open")
        },
    )
    .await;
    let item = &open_items["MailboxItem"][0];
    assert_eq!(item["requester_did"], fixture.agent_home.user.did());
    assert_eq!(item["kind"], "flag");
    assert_eq!(item["action"], "ack");
    assert_eq!(item["source_kind"], "tool");
    assert_eq!(item["summary"], "Approval pending in wrasse");
    let payload: Value = serde_json::from_str(
        item["payload"]
            .as_str()
            .expect("inputRequests payload must be stored on MailboxItem"),
    )
    .expect("valid payload JSON");
    assert_eq!(
        payload["inputRequests"]["approval"]["params"]["message"],
        "Approve production deploy?"
    );

    let tool_query = format!(
        r#"{{ AgentToolCall(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ _docID lifecycle_state }} }}"#,
        gents_store::graphql::escape_graphql_string(&tool_doc),
    );
    let during_input = access.read_data(&tool_query).await;
    assert_eq!(
        during_input["AgentToolCall"][0]["lifecycle_state"], "running",
        "AgentToolCall must stay non-terminal running while MCP task is input_required"
    );

    phase.store(1, Ordering::SeqCst);
    rows_when(&access, "MailboxItem", &mailbox_query, |rows| {
        rows["MailboxItem"]
            .as_array()
            .is_some_and(|items| items.len() == 1 && items[0]["status"] == "dismissed")
    })
    .await;

    let during_resume = access.read_data(&tool_query).await;
    assert_eq!(
        during_resume["AgentToolCall"][0]["lifecycle_state"], "running",
        "AgentToolCall must still be running after resuming working"
    );

    phase.store(2, Ordering::SeqCst);
    rows_when(&access, "AgentToolCall", &tool_query, |rows| {
        rows["AgentToolCall"][0]["lifecycle_state"] == "completed"
    })
    .await;

    let final_mailbox = access.read_data(&mailbox_query).await;
    assert_eq!(final_mailbox["MailboxItem"].as_array().unwrap().len(), 1);
    assert_eq!(final_mailbox["MailboxItem"][0]["status"], "dismissed");

    fixture.shutdown(server).await;
}

#[nuclei::test]
async fn mcp_2026_task_cancel_sends_tasks_cancel_closes_mailbox_and_settles_cancelled() {
    let cancelled_calls = Arc::new(Mutex::new(Vec::<(String, Option<String>)>::new()));
    let cancelled_srv = Arc::clone(&cancelled_calls);
    let created_srv = now_rfc3339();
    let (port, server) = spawn_mcp_2026_http_server(move |req| match req.method.as_str() {
        "tools/call" => json!({
            "jsonrpc": "2.0",
            "id": req.id,
            "result": {
                "resultType": "task",
                "taskId": "task-cancel-42",
                "status": "input_required",
                "statusMessage": "Waiting for operator approval",
                "createdAt": created_srv,
                "lastUpdatedAt": created_srv,
                "ttlMs": 60000,
                "pollIntervalMs": 100
            }
        }),
        "tasks/get" => json!({
            "jsonrpc": "2.0",
            "id": req.id,
            "result": {
                "resultType": "complete",
                "taskId": "task-cancel-42",
                "status": "input_required",
                "statusMessage": "Waiting for operator approval",
                "createdAt": created_srv,
                "lastUpdatedAt": now_rfc3339(),
                "ttlMs": 60000,
                "pollIntervalMs": 100
            }
        }),
        "tasks/cancel" => {
            if let Some(task_id) = req.params["taskId"].as_str() {
                cancelled_srv
                    .lock()
                    .expect("cancelled_calls")
                    .push((task_id.to_owned(), req.mcp_name.clone()));
            }
            json!({
                "jsonrpc": "2.0",
                "id": req.id,
                "result": { "resultType": "complete" }
            })
        }
        _ => {
            json!({ "jsonrpc": "2.0", "id": req.id, "error": { "code": -32601, "message": "unknown" } })
        }
    })
    .await;

    let fixture = McpTaskFixture::start(
        "mcp-2026-task-cancel-and-close-mailbox",
        "mcp-cancel-req",
        "wrasse",
        port,
    )
    .await;
    let (tool_doc, result) = fixture.run_foreground_deploy("mcp-cancel-call").await;
    assert!(matches!(result, ForegroundResult::Backgrounded(_)));

    let access = fixture.hook.actor_access().unwrap();
    let mailbox_query = format!(
        r#"{{ MailboxItem(filter: {{ cause_doc_id: {{ _eq: "{}" }} }}) {{ _docID status }} }}"#,
        gents_store::graphql::escape_graphql_string(&tool_doc),
    );
    rows_when(&access, "MailboxItem", &mailbox_query, |rows| {
        rows["MailboxItem"]
            .as_array()
            .is_some_and(|items| items.len() == 1 && items[0]["status"] == "open")
    })
    .await;

    let node = fixture.agent_home.store.node.clone();
    let mut loaded = crate::call::lifecycle::ToolCallLifecycle::load_as(
        node.clone(),
        fixture.hook.actor.clone().unwrap(),
        &fixture.session_id,
        "mcp-cancel-call",
    )
    .await
    .unwrap()
    .expect("promoted background MCP tool call");
    loaded
        .bind_agent_signer(access.managed_agent_signer())
        .unwrap();

    let cancel_outcome = crate::call::control::cancel_loaded_background_tool_call(
        node,
        &fixture.hook.background_executions,
        fixture.hook.session_goals.as_ref(),
        loaded,
        "operator_stop",
    )
    .await
    .unwrap();
    assert_eq!(
        cancel_outcome,
        crate::call::control::CancelBackgroundToolCallOutcome::Cancelled {
            live_execution_cancelled: true
        }
    );

    rows_when(&access, "MailboxItem", &mailbox_query, |rows| {
        rows["MailboxItem"]
            .as_array()
            .is_some_and(|items| items.len() == 1 && items[0]["status"] == "dismissed")
    })
    .await;

    let tool_query = format!(
        r#"{{ AgentToolCall(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ lifecycle_state }} }}"#,
        gents_store::graphql::escape_graphql_string(&tool_doc),
    );
    rows_when(&access, "AgentToolCall", &tool_query, |rows| {
        rows["AgentToolCall"][0]["lifecycle_state"] == "cancelled"
    })
    .await;

    assert_eq!(
        *cancelled_calls.lock().expect("cancelled_calls"),
        vec![(
            "task-cancel-42".to_owned(),
            Some("task-cancel-42".to_owned())
        )],
        "cancelling a backgrounded MCP task must send tasks/cancel with Mcp-Name to the MCP server"
    );

    fixture.shutdown(server).await;
}

#[nuclei::test]
async fn mcp_2026_task_ttl_expiry_sends_tasks_cancel_closes_mailbox_and_settles_timed_out() {
    let expire_now = Arc::new(AtomicBool::new(false));
    let cancelled_ids = Arc::new(Mutex::new(Vec::<String>::new()));
    let expire_srv = Arc::clone(&expire_now);
    let cancelled_srv = Arc::clone(&cancelled_ids);
    let created_srv = now_rfc3339();

    let (port, server) = spawn_mcp_2026_http_server(move |req| match req.method.as_str() {
        "tools/call" => json!({
            "jsonrpc": "2.0",
            "id": req.id,
            "result": {
                "resultType": "task",
                "taskId": "task-ttl-1",
                "status": "input_required",
                "statusMessage": "Awaiting time-bounded approval",
                "createdAt": created_srv,
                "lastUpdatedAt": created_srv,
                "ttlMs": 60000,
                "pollIntervalMs": 100
            }
        }),
        "tasks/get" => {
            let (effective_created, ttl_ms) = if expire_srv.load(Ordering::SeqCst) {
                (
                    (chrono::Utc::now() - chrono::Duration::seconds(10)).to_rfc3339(),
                    1000,
                )
            } else {
                (created_srv.clone(), 60000)
            };
            json!({
                "jsonrpc": "2.0",
                "id": req.id,
                "result": {
                    "resultType": "complete",
                    "taskId": "task-ttl-1",
                    "status": "input_required",
                    "statusMessage": "Awaiting time-bounded approval",
                    "createdAt": effective_created,
                    "lastUpdatedAt": now_rfc3339(),
                    "ttlMs": ttl_ms,
                    "pollIntervalMs": 100
                }
            })
        }
        "tasks/cancel" => {
            if let Some(task_id) = req.params["taskId"].as_str() {
                cancelled_srv
                    .lock()
                    .expect("cancelled_ids")
                    .push(task_id.to_owned());
            }
            json!({
                "jsonrpc": "2.0",
                "id": req.id,
                "result": { "resultType": "complete" }
            })
        }
        _ => {
            json!({ "jsonrpc": "2.0", "id": req.id, "error": { "code": -32601, "message": "unknown" } })
        }
    })
    .await;

    let fixture =
        McpTaskFixture::start("mcp-2026-task-ttl-expiry", "mcp-ttl-req", "wrasse", port).await;
    let (tool_doc, result) = fixture.run_foreground_deploy("mcp-ttl-call").await;
    assert!(matches!(result, ForegroundResult::Backgrounded(_)));

    let access = fixture.hook.actor_access().unwrap();
    let mailbox_query = format!(
        r#"{{ MailboxItem(filter: {{ cause_doc_id: {{ _eq: "{}" }} }}) {{ _docID status }} }}"#,
        gents_store::graphql::escape_graphql_string(&tool_doc),
    );
    rows_when(&access, "MailboxItem", &mailbox_query, |rows| {
        rows["MailboxItem"]
            .as_array()
            .is_some_and(|items| items.len() == 1 && items[0]["status"] == "open")
    })
    .await;

    expire_now.store(true, Ordering::SeqCst);

    let tool_query = format!(
        r#"{{ AgentToolCall(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ lifecycle_state }} }}"#,
        gents_store::graphql::escape_graphql_string(&tool_doc),
    );
    rows_when(&access, "AgentToolCall", &tool_query, |rows| {
        rows["AgentToolCall"][0]["lifecycle_state"] == "timedOut"
    })
    .await;

    rows_when(&access, "MailboxItem", &mailbox_query, |rows| {
        rows["MailboxItem"]
            .as_array()
            .is_some_and(|items| items.len() == 1 && items[0]["status"] == "dismissed")
    })
    .await;

    assert_eq!(
        *cancelled_ids.lock().expect("cancelled_ids"),
        vec!["task-ttl-1".to_owned()],
        "TTL expiry must send best-effort tasks/cancel"
    );

    fixture.shutdown(server).await;
}

#[nuclei::test]
async fn mcp_2026_task_id_mismatch_cancels_remote_task_and_settles_failed() {
    let cancelled_ids = Arc::new(Mutex::new(Vec::<String>::new()));
    let cancelled_srv = Arc::clone(&cancelled_ids);
    let created_srv = now_rfc3339();

    let (port, server) = spawn_mcp_2026_http_server(move |req| match req.method.as_str() {
        "tools/call" => json!({
            "jsonrpc": "2.0",
            "id": req.id,
            "result": {
                "resultType": "task",
                "taskId": "task-orig-1",
                "status": "working",
                "createdAt": created_srv,
                "lastUpdatedAt": created_srv,
                "ttlMs": 60000,
                "pollIntervalMs": 100
            }
        }),
        "tasks/get" => json!({
            "jsonrpc": "2.0",
            "id": req.id,
            "result": {
                "resultType": "complete",
                "taskId": "task-wrong-999",
                "status": "working",
                "createdAt": created_srv,
                "lastUpdatedAt": now_rfc3339(),
                "ttlMs": 60000,
                "pollIntervalMs": 100
            }
        }),
        "tasks/cancel" => {
            if let Some(task_id) = req.params["taskId"].as_str() {
                cancelled_srv
                    .lock()
                    .expect("cancelled_ids")
                    .push(task_id.to_owned());
            }
            json!({
                "jsonrpc": "2.0",
                "id": req.id,
                "result": { "resultType": "complete" }
            })
        }
        _ => {
            json!({ "jsonrpc": "2.0", "id": req.id, "error": { "code": -32601, "message": "unknown" } })
        }
    })
    .await;

    let fixture = McpTaskFixture::start(
        "mcp-2026-task-id-mismatch",
        "mcp-mismatch-req",
        "wrasse",
        port,
    )
    .await;
    let (tool_doc, result) = fixture.run_foreground_deploy("mcp-mismatch-call").await;
    assert!(matches!(result, ForegroundResult::Backgrounded(_)));

    let access = fixture.hook.actor_access().unwrap();
    let tool_query = format!(
        r#"{{ AgentToolCall(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ lifecycle_state }} }}"#,
        gents_store::graphql::escape_graphql_string(&tool_doc),
    );
    rows_when(&access, "AgentToolCall", &tool_query, |rows| {
        rows["AgentToolCall"][0]["lifecycle_state"] == "failed"
    })
    .await;

    assert_eq!(
        *cancelled_ids.lock().expect("cancelled_ids"),
        vec!["task-orig-1".to_owned()],
        "fatal taskId mismatch must send best-effort tasks/cancel for the original task"
    );

    fixture.shutdown(server).await;
}

#[nuclei::test]
async fn mcp_2026_already_terminal_create_task_settles_inline_without_background_promotion() {
    let call_num = Arc::new(AtomicUsize::new(0));
    let get_calls = Arc::new(AtomicUsize::new(0));
    let call_num_srv = Arc::clone(&call_num);
    let get_calls_srv = Arc::clone(&get_calls);
    let created_srv = now_rfc3339();
    let (port, server) = spawn_mcp_2026_http_server(move |req| match req.method.as_str() {
        "tools/call" => match call_num_srv.fetch_add(1, Ordering::SeqCst) + 1 {
            1 => json!({
                "jsonrpc": "2.0",
                "id": req.id,
                "result": {
                    "resultType": "task",
                    "taskId": "task-instant-ok",
                    "status": "completed",
                    "statusMessage": "Finished immediately",
                    "createdAt": created_srv,
                    "lastUpdatedAt": created_srv,
                    "ttlMs": null,
                    "result": {
                        "resultType": "complete",
                        "content": [{ "type": "text", "text": "instant done" }],
                        "isError": false
                    }
                }
            }),
            2 => json!({
                "jsonrpc": "2.0",
                "id": req.id,
                "result": {
                    "resultType": "task",
                    "taskId": "task-instant-fail",
                    "status": "failed",
                    "statusMessage": "quota exceeded",
                    "createdAt": created_srv,
                    "lastUpdatedAt": created_srv,
                    "ttlMs": null
                }
            }),
            _ => json!({
                "jsonrpc": "2.0",
                "id": req.id,
                "result": {
                    "resultType": "task",
                    "taskId": "task-instant-cancel",
                    "status": "cancelled",
                    "statusMessage": "rejected by policy",
                    "createdAt": created_srv,
                    "lastUpdatedAt": created_srv,
                    "ttlMs": null
                }
            }),
        },
        "tasks/get" => {
            get_calls_srv.fetch_add(1, Ordering::SeqCst);
            json!({ "jsonrpc": "2.0", "id": req.id, "error": { "code": -32000, "message": "unexpected tasks/get" } })
        }
        _ => json!({ "jsonrpc": "2.0", "id": req.id, "error": { "code": -32601, "message": "unknown" } }),
    })
    .await;

    let fixture = McpTaskFixture::start(
        "mcp-2026-inline-terminal-task",
        "mcp-inline-req",
        "wrasse",
        port,
    )
    .await;

    let (ok_doc, ok_res) = fixture.run_foreground_deploy("mcp-inline-ok").await;
    match ok_res {
        ForegroundResult::Settled(ToolOutcome::Completed(text)) => assert_eq!(text, "instant done"),
        ForegroundResult::Settled(other) => panic!("expected Settled(Completed), got {other:?}"),
        ForegroundResult::Backgrounded(receipt) => panic!("unexpected Backgrounded({receipt})"),
    }

    let (_, fail_res) = fixture.run_foreground_deploy("mcp-inline-fail").await;
    match fail_res {
        ForegroundResult::Settled(ToolOutcome::Failed { text, .. }) => {
            assert!(text.contains("quota exceeded"), "{text}");
        }
        ForegroundResult::Settled(other) => panic!("expected Settled(Failed), got {other:?}"),
        ForegroundResult::Backgrounded(receipt) => panic!("unexpected Backgrounded({receipt})"),
    }

    let (_, cancel_res) = fixture.run_foreground_deploy("mcp-inline-cancel").await;
    match cancel_res {
        ForegroundResult::Settled(ToolOutcome::Failed { text, .. }) => {
            assert!(
                text.contains("was cancelled") && text.contains("rejected by policy"),
                "{text}"
            );
        }
        ForegroundResult::Settled(other) => panic!("expected Settled(Failed), got {other:?}"),
        ForegroundResult::Backgrounded(receipt) => panic!("unexpected Backgrounded({receipt})"),
    }

    let access = fixture.hook.actor_access().unwrap();
    let ok_row = access
        .read_data(&format!(
            r#"{{ AgentToolCall(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ await_mode }} }}"#,
            gents_store::graphql::escape_graphql_string(&ok_doc),
        ))
        .await;
    assert_eq!(ok_row["AgentToolCall"][0]["await_mode"], "foreground");
    assert_eq!(
        get_calls.load(Ordering::SeqCst),
        0,
        "already-terminal CreateTaskResult with inline result must never poll tasks/get"
    );

    fixture.shutdown(server).await;
}
