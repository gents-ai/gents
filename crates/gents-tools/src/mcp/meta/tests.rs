use super::shared::{MetaToolError, StructuredToolError};

fn make_call_result(texts: &[&str]) -> gents_protocol::mcp::CallToolResult {
    use gents_protocol::mcp::{CallToolResult, Content};

    let content = texts.iter().map(|t| Content::text(*t)).collect();

    CallToolResult::success(content)
}

#[test]
fn structured_meta_tool_error_becomes_a_typed_dispatch_failure() {
    let error = StructuredToolError::invalid_tool_arguments(
        "x-data",
        "query",
        "/arguments/limit",
        "limit must be an integer",
    );
    let dispatch_error = MetaToolError::structured(error).into_dispatch_error();
    let outcome = gents_loop::tool_call_lifecycle::ToolOutcome::from_dispatch(
        "call_tool",
        Err(dispatch_error),
    );

    match outcome {
        gents_loop::tool_call_lifecycle::ToolOutcome::Failed { class, text, .. } => {
            assert_eq!(
                class,
                gents_loop::tool_call_lifecycle::FailureClass::ArgumentInvalid
            );
            let value: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(value["ok"], false);
            assert_eq!(value["failure_class"], "invalid_tool_arguments");
        }
        other => panic!("structured meta-tool error must be typed failed, got {other:?}"),
    }
}

pub(super) fn remote_selection(services: &[&str], names: &[&str]) -> gents_documents::RemoteTools {
    gents_documents::RemoteTools {
        services: services
            .iter()
            .map(|service| gents_documents::RemoteServiceTools {
                mcp_service_id: service.to_string(),
                tool_names: names.iter().map(|name| name.to_string()).collect(),
                ..Default::default()
            })
            .collect(),
    }
}

use super::{CallToolArgs, CallToolTool, MetaToolContext};
use gents_documents::RemoteToolStyle;
use gents_loop::tool::Tool;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

pub(crate) async fn test_node() -> (
    gents_store::test_support::TestStore,
    gents_store::identity::KeyIdentity,
) {
    use gents_store::identity::NodeIdentity;
    let db = gents_store::test_support::TestStore::start(
        "mcp-node",
        gents_session::test_support::no_lifecycle_plugins(),
    )
    .await;
    let node = db.node.clone();
    let runtime = gents_store::test_support::held_runtime_identity(db.node_identity.did());
    let access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(runtime.did()).unwrap(),
    );
    let did = gents_store::graphql::escape_graphql_string(runtime.did());
    access
        .write(
            "test.mcp.node",
            &format!(r#"mutation {{ create_Node(input: {{node_did: "{did}"}}) {{_docID}} }}"#),
        )
        .await
        .unwrap();
    (db, runtime)
}

pub(crate) async fn seed_registry_service(
    node: &Arc<defra_node::Node>,
    service_id: &str,
    hostname: &str,
    port: u16,
) {
    seed_service(node, service_id, hostname, port, true).await;
}

pub(super) async fn seed_service(
    node: &Arc<defra_node::Node>,
    service_id: &str,
    hostname: &str,
    port: u16,
    enabled: bool,
) {
    use gents_documents::apply_desired_state_plan;
    use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
    let did = node.node_identity_did().unwrap();
    let access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(did).unwrap(),
    );
    let value = serde_json::json!({"node_did":did,"service_id":service_id,"display_name":service_id,"description":format!("test service {service_id}"),"hostname":hostname,"mcp_port":port,"mcp_path":"/mcp","enabled":enabled});
    let plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
        collection: gents_store::collection::Collection::ToolServiceRegistry,
        add: value.clone(),
        update: value,
    }])
    .unwrap();
    access
        .transact_write("test.mcp.service", |txn| {
            let plan = &plan;
            Box::pin(async move {
                apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .unwrap();
}

async fn remote_node() -> (Arc<defra_node::Node>, gents_store::identity::KeyIdentity) {
    let (db, runtime) = test_node().await;
    let node = db.node.clone();
    seed_registry_service(&node, "shared", "remote", 8080).await;
    (node, runtime)
}

fn catalog() -> gents_protocol::mcp::ListToolsResult {
    gents_protocol::mcp::ListToolsResult::with_all_items(["selected", "hidden"].into_iter().map(|name| {
        gents_protocol::mcp::Tool::new(name, name, serde_json::json!({"type":"object", "properties":{"value":{"type":"integer"}}, "required":["value"]}).as_object().unwrap().clone())
    }).collect())
}

pub(super) fn remote_context(
    node: Arc<defra_node::Node>,
    pool: crate::mcp::pool::McpPool,
) -> MetaToolContext {
    let node_did = node.node_identity_did().unwrap().to_owned();
    MetaToolContext {
        configuration: gents_inference::resolved::ResolvedConfiguration::Static,
        actor: identity::Did::new(&node_did).unwrap(),
        node,
        mcp_pool: pool.for_agent(&node_did),
        health: crate::mcp::health::ServiceHealthMap::new(),
        local_hostname: "local".into(),
        local_subnet: None,
        node_did,
        allowed_mcp_service_ids: vec!["shared".into()],
        remote_tools: remote_selection(&["shared"], &["selected"]),
    }
}

#[nuclei::test]
async fn service_enablement_at_use_matches_model() {
    let (node, _runtime) = remote_node().await;
    let access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(node.node_identity_did().unwrap()).unwrap(),
    );
    let rows = access
        .execute(r#"{ ToolServiceRegistry(filter: { service_id: { _eq: "shared" } }) { _docID } }"#)
        .await
        .unwrap();
    let doc_id = rows["data"]["ToolServiceRegistry"][0]["_docID"]
        .as_str()
        .unwrap();
    let doc_id = gents_store::graphql::escape_graphql_string(doc_id);
    let ctx = remote_context(node.clone(), crate::mcp::pool::McpPool::new());
    let cases = nuclei::task::spawn_blocking(|| {
        gents_lean_vocab::families::household_mcp_service_lookup::cases()
    })
    .await;
    for case in cases {
        let enabled = case.input.enabled;
        access.write("test.mcp.enablement", &format!(r#"mutation {{ update_ToolServiceRegistry(docID: "{doc_id}", input: {{ enabled: {enabled} }}) {{ _docID }} }}"#)).await.unwrap();
        let mut current = ctx.clone();
        if !case.input.selected {
            current.allowed_mcp_service_ids.clear();
        }
        if !case.input.same_actor {
            current.configuration = gents_inference::resolved::ResolvedConfiguration::Documents(
                gents_inference::resolved::SelectedConfiguration::new(
                    node.clone(),
                    identity::Did::new(gents_store::test_support::fixture_agent_did(
                        gents_store::test_support::FIXTURE_AGENT_NONCE,
                    ))
                    .unwrap(),
                    vec![],
                ),
            );
        }
        case.check(
            super::shared::lookup_service(&current, "shared")
                .await
                .is_ok(),
        );
    }
    node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn endpoint_rebind_during_preflight_does_not_dispatch_to_either_route() {
    let (node, _runtime) = remote_node().await;
    let access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(node.node_identity_did().unwrap()).unwrap(),
    );
    let rows = access
        .execute(r#"{ ToolServiceRegistry(filter: { service_id: { _eq: "shared" } }) { _docID } }"#)
        .await
        .unwrap();
    let doc_id = rows["data"]["ToolServiceRegistry"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let pool = crate::mcp::pool::McpPool::new_with_tool_handlers(
        move |_, _| {
            let access = access.clone();
            let doc_id = doc_id.clone();
            async move {
                let doc_id = gents_store::graphql::escape_graphql_string(&doc_id);
                access.write("test.mcp.rebind", &format!(r#"mutation {{ update_ToolServiceRegistry(docID: "{doc_id}", input: {{ mcp_port: 8081 }}) {{ _docID }} }}"#)).await?;
                Ok(catalog())
            }
        },
        move |_| {
            let count = count.clone();
            async move {
                count.fetch_add(1, Ordering::SeqCst);
                Ok(make_call_result(&["unexpected"]))
            }
        },
    );
    let tool = CallToolTool::new(remote_context(node.clone(), pool));
    let error = tool
        .call(
            CallToolArgs {
                service_id: "shared".into(),
                tool_name: "selected".into(),
                arguments: serde_json::json!({"value": 1}),
            },
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("route changed"));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn a_failed_discovery_is_shared_by_every_flat_tool_for_one_request() {
    let (node, _runtime) = remote_node().await;
    let attempts = Arc::new(AtomicUsize::new(0));
    let lists = attempts.clone();
    let pool = crate::mcp::pool::McpPool::new_with_list_tools_handler(move |_, _| {
        let initial = lists.fetch_add(1, Ordering::SeqCst) == 0;
        async move {
            anyhow::ensure!(initial, "discovery unavailable");
            Ok(catalog())
        }
    });
    let mut context = remote_context(node, pool);
    context.remote_tools = remote_selection(&["shared"], &["selected", "hidden"]);
    context.remote_tools.services[0].style = RemoteToolStyle::Flat;
    let tools = super::build_meta_tools(context.clone()).await.unwrap();
    assert_eq!(tools.len(), 2);
    context.mcp_pool.remove("shared").await;
    let envelope = gents_loop::tool::ToolCallEnvelope::default();
    let one = gents_loop::loop_stream::tool_definitions(&tools[..1], "", &envelope).await;
    let first = attempts.load(Ordering::SeqCst);
    assert!(first > 1);
    let both = gents_loop::loop_stream::tool_definitions(&tools, "", &envelope).await;
    assert_eq!(one[0], both[0]);
    assert!(both
        .iter()
        .all(|tool| tool.description.contains("unavailable")));
    assert_eq!(attempts.load(Ordering::SeqCst) - first, first - 1);
    context.node.shutdown().await.unwrap();
}

#[test]
fn presentation_matches_lean() {
    gents_lean_vocab::families::proofs_mcp_health_recovery_presentation::replay(
        |input: &gents_lean_vocab::families::proofs_mcp_health_recovery_presentation::Input<
            super::Listing,
        >| super::presentation(input.required, input.listing),
    );
}

/// The surface is built while the service is down and never rebuilt.
#[nuclei::test]
async fn an_optional_flat_service_down_at_build_is_named_and_used_once_it_returns() {
    let (node, _runtime) = remote_node().await;
    let up = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let serving = up.clone();
    let pool = crate::mcp::pool::McpPool::new_with_tool_handlers(
        move |_, _| {
            let serving = serving.load(Ordering::SeqCst);
            async move {
                anyhow::ensure!(serving, "service is down");
                Ok(catalog())
            }
        },
        |_| async { Ok(make_call_result(&["executed"])) },
    );
    let mut context = remote_context(node, pool);
    context.remote_tools.services[0].style = RemoteToolStyle::Flat;
    let tools = super::build_meta_tools(context.clone()).await.unwrap();
    let names: Vec<_> = tools.iter().map(|tool| tool.name()).collect();
    assert_eq!(names, ["discover_tools", "describe_tool", "call_tool"]);
    let note = tools[0].definition(String::new()).await.description;
    assert!(
        note.contains("did not answer") && note.contains("shared"),
        "{note}"
    );

    up.store(true, Ordering::SeqCst);
    let envelope = gents_loop::tool::ToolCallEnvelope::default();
    let listed = tools[0].call("{}".into(), &envelope).await.unwrap();
    assert!(
        listed.contains("selected") && !listed.contains("hidden"),
        "{listed}"
    );
    let call = |tool: &str| {
        serde_json::json!({"service_id": "shared", "tool_name": tool, "arguments": {"value": 1}})
            .to_string()
    };
    assert_eq!(
        tools[2].call(call("selected"), &envelope).await.unwrap(),
        "executed"
    );
    assert!(tools[2].call(call("hidden"), &envelope).await.is_err());

    up.store(false, Ordering::SeqCst);
    context.mcp_pool.remove("shared").await;
    context.remote_tools.services[0].required = true;
    assert!(super::build_meta_tools(context.clone()).await.is_err());

    context.remote_tools.services[0].required = false;
    let access = gents_store::config_client::ConfigAccess::local_as(
        context.node.clone(),
        context.actor.clone(),
    );
    access
        .write("test.mcp.disable", r#"mutation { update_ToolServiceRegistry(filter: { service_id: { _eq: "shared" } }, input: { enabled: false }) { _docID } }"#)
        .await
        .unwrap();
    assert!(super::build_meta_tools(context.clone())
        .await
        .unwrap()
        .is_empty());
    context.node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn flat_definitions_follow_the_connection_without_rebuilding_the_slot() {
    let (node, _runtime) = remote_node().await;
    let count = Arc::new(AtomicUsize::new(0));
    let lists = count.clone();
    let pool = crate::mcp::pool::McpPool::new_with_tool_handlers(
        move |_, endpoint| {
            let mut result = catalog();
            if endpoint == "http://remote:8081/mcp" {
                result.tools[0].description = Some("rebound".into());
            }
            if lists.fetch_add(1, Ordering::SeqCst) > 0 {
                result.tools[0].input_schema.get_mut("properties").unwrap()["session_id"] =
                    serde_json::json!({"type":"string"});
            }
            async move { Ok(result) }
        },
        |_| async { Ok(make_call_result(&["ok"])) },
    );
    let mut context = remote_context(node, pool);
    context.remote_tools.services[0].style = RemoteToolStyle::Flat;
    let tools = super::build_meta_tools(context.clone()).await.unwrap();
    assert_eq!(tools.len(), 1);
    let first = tools[0].definition(String::new()).await;
    assert!(first.parameters["properties"].get("session_id").is_none());
    assert_eq!(count.load(Ordering::SeqCst), 1);
    context.mcp_pool.remove("shared").await;
    let changed = tools[0].definition(String::new()).await;
    assert_eq!(changed.name, first.name);
    assert_eq!(
        changed.parameters["properties"]["session_id"]["type"],
        "string"
    );
    let access = gents_store::config_client::ConfigAccess::local_as(
        context.node.clone(),
        context.actor.clone(),
    );
    let rows = access
        .execute(r#"{ ToolServiceRegistry(filter: { service_id: { _eq: "shared" } }) { _docID } }"#)
        .await
        .unwrap();
    let id = gents_store::graphql::escape_graphql_string(
        rows["data"]["ToolServiceRegistry"][0]["_docID"]
            .as_str()
            .unwrap(),
    );
    access.write("test.mcp.flat_rebind", &format!(r#"mutation {{ update_ToolServiceRegistry(docID: "{id}", input: {{ mcp_port: 8081 }}) {{ _docID }} }}"#)).await.unwrap();
    let rebound = tools[0].definition(String::new()).await;
    assert!(rebound.description.contains("rebound"), "{rebound:?}");
    context.node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn scoped_discovery_and_flat_dispatch_have_identical_permissions() {
    let (node, _runtime) = remote_node().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let pool = crate::mcp::pool::McpPool::new_with_tool_handlers(
        |_, endpoint| async move {
            assert_eq!(endpoint, "http://remote:8080/mcp");
            Ok(catalog())
        },
        move |params| {
            let count = count.clone();
            async move {
                assert_eq!(params.name, "selected");
                count.fetch_add(1, Ordering::SeqCst);
                Ok(make_call_result(&["executed"]))
            }
        },
    );
    let ctx = remote_context(node.clone(), pool.clone());
    let discovered = super::DiscoverToolsTool::new(ctx.clone())
        .call(
            super::discover::DiscoverToolsArgs { query: None },
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap();
    assert!(discovered.contains("selected"));
    assert!(!discovered.contains("hidden"));
    for style in [RemoteToolStyle::Discovery, RemoteToolStyle::Flat] {
        let mut context = ctx.clone();
        context.remote_tools.services[0].style = style;
        let dispatcher = CallToolTool::new(context.clone());
        let denial = dispatcher
            .call(
                CallToolArgs {
                    service_id: "shared".into(),
                    tool_name: "hidden".into(),
                    arguments: serde_json::json!({"value":1}),
                },
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .unwrap_err();
        assert!(denial.to_string().contains("tool_not_allowed"));
        let admission = Tool::admit(
            &dispatcher,
            &CallToolArgs {
                service_id: "shared".into(),
                tool_name: "hidden".into(),
                arguments: serde_json::json!({"value":1}),
            },
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .unwrap_err();
        assert!(admission.to_string().contains("tool_not_allowed"));
        let flat = super::flat::FlatRemoteTool {
            name: "test".into(),
            service_id: "shared".into(),
            tool_name: "hidden".into(),
            context: context.clone(),
        };
        let denial = gents_loop::tool::ToolDyn::call(
            &flat,
            "{}".into(),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap_err();
        assert!(matches!(
            denial,
            gents_loop::tool::ToolError::ReportedFailure {
                class: gents_loop::tool_call_lifecycle::FailureClass::PolicyDenied,
                ..
            }
        ));
        let admission = gents_loop::tool::ToolDyn::admit(
            &flat,
            "{}",
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .unwrap_err();
        assert!(matches!(
            admission,
            gents_loop::tool::ToolError::ReportedFailure {
                class: gents_loop::tool_call_lifecycle::FailureClass::PolicyDenied,
                ..
            }
        ));
        let built = super::build_meta_tools(super::MetaToolContext {
            node: node.clone(),
            mcp_pool: pool.clone(),
            local_hostname: "local".into(),
            local_subnet: None,
            configuration: gents_inference::resolved::ResolvedConfiguration::Static,
            ..context
        })
        .await
        .unwrap();
        match style {
            RemoteToolStyle::Discovery => {
                assert_eq!(built.len(), 3);
                assert_eq!(
                    dispatcher
                        .call(
                            CallToolArgs {
                                service_id: "shared".into(),
                                tool_name: "selected".into(),
                                arguments: serde_json::json!({"value":1})
                            },
                            &gents_loop::tool::ToolCallEnvelope::default()
                        )
                        .await
                        .unwrap(),
                    "executed"
                );
            }
            RemoteToolStyle::Flat => {
                assert_eq!(built.len(), 1);
                assert_eq!(built[0].name(), super::flat_tool_name("shared", "selected"));
                assert_eq!(
                    built[0].definition(String::new()).await.parameters["required"],
                    serde_json::json!(["value"])
                );
                assert_eq!(
                    built[0]
                        .call(
                            "{\"value\":1}".into(),
                            &gents_loop::tool::ToolCallEnvelope::default()
                        )
                        .await
                        .unwrap(),
                    "executed"
                );
            }
        }
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[nuclei::test]
async fn disabled_and_duplicate_registry_identity_fail_before_dispatch() {
    let (node, _runtime) = remote_node().await;
    let context = remote_context(node.clone(), crate::mcp::pool::McpPool::new());
    let access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(node.node_identity_did().unwrap()).unwrap(),
    );
    access.write("test.mcp.disable", r#"mutation { update_ToolServiceRegistry(filter: { service_id: {_eq: "shared"}}, input: {enabled: false}) {_docID} }"#).await.unwrap();
    assert!(super::shared::lookup_service(&context, "shared")
        .await
        .is_err());
    let did = gents_store::graphql::escape_graphql_string(node.node_identity_did().unwrap());
    let result = access.write("test.mcp.duplicate", &format!(r#"mutation {{ create_ToolServiceRegistry(input: {{node_did: "{did}", service_id: "shared", hostname: "other", mcp_port: 9000}}) {{_docID}} }}"#)).await;
    assert!(
        result.is_err(),
        "the canonical unique owner/service identity must reject duplicate rows"
    );
}

/// Dispatch reads storage through DefraDB workers, so timeouts run on the real
/// clock: a paused clock would auto-advance past the storage watchdog.
#[nuclei::test]
async fn configured_discovery_timeout_cannot_fall_through_to_mutating_dispatch() {
    let (node, _runtime) = remote_node().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let pool = crate::mcp::pool::McpPool::new_with_tool_handlers(
        |_, _| async {
            std::future::pending::<()>().await;
            Ok(catalog())
        },
        move |_| {
            let count = count.clone();
            async move {
                count.fetch_add(1, Ordering::SeqCst);
                Ok(make_call_result(&["unexpected"]))
            }
        },
    );
    let mut context = remote_context(node, pool);
    context.remote_tools.services[0].discovery_timeout_secs = Some(2);
    let started = std::time::Instant::now();
    let error = CallToolTool::new(context)
        .call(
            CallToolArgs {
                service_id: "shared".into(),
                tool_name: "selected".into(),
                arguments: serde_json::json!({"value":1}),
            },
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap_err();
    let elapsed = started.elapsed();
    let text = format!("{error:#}");
    assert!(text.contains("service_unavailable"), "{text}");
    assert!(
        text.contains("timed out after 2s"),
        "the configured discovery limit must bound preflight: {text}"
    );
    assert!(elapsed >= std::time::Duration::from_secs(2), "{elapsed:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

/// Dispatch reads storage through DefraDB workers, so timeouts run on the real
/// clock: a paused clock would auto-advance past the storage watchdog.
#[nuclei::test]
async fn stale_limit_intersects_normal_call_timeout() {
    let (node, _runtime) = remote_node().await;
    for (normal, stale, expected) in [(3, 10, 3), (10, 2, 2)] {
        let pool = crate::mcp::pool::McpPool::new_with_tool_handlers(
            |_, _| async { Ok(catalog()) },
            |_| async {
                std::future::pending::<()>().await;
                Ok(make_call_result(&["unexpected"]))
            },
        );
        let mut context = remote_context(node.clone(), pool);
        context.remote_tools.services[0].timeout_secs = Some(normal);
        context.remote_tools.services[0].stale_timeout_secs = Some(stale);
        context
            .health
            .set_for_test(
                "shared",
                crate::mcp::health::ServiceHealth {
                    status: crate::mcp::health::HealthStatus::Stale,
                    last_seen: chrono::Utc::now(),
                    last_error: None,
                },
            )
            .await;
        let start = std::time::Instant::now();
        let result = CallToolTool::new(context)
            .call(
                CallToolArgs {
                    service_id: "shared".into(),
                    tool_name: "selected".into(),
                    arguments: serde_json::json!({"value":1}),
                },
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await;
        let elapsed = start.elapsed();
        let text = format!("{:#}", result.unwrap_err());
        assert!(
            text.contains(&format!("timed out after {expected}s")),
            "normal {normal}s and stale {stale}s must select {expected}s: {text}"
        );
        assert!(
            elapsed >= std::time::Duration::from_secs(expected),
            "{elapsed:?}"
        );
    }
}

#[nuclei::test]
async fn call_tool_retries_only_when_preflight_annotations_certify_replay_safety() {
    let (node, _runtime) = remote_node().await;

    let idempotent_calls = Arc::new(AtomicUsize::new(0));
    let idempotent_calls_for_fn = Arc::clone(&idempotent_calls);
    let mut idempotent_tool = gents_protocol::mcp::Tool::new(
        "selected",
        "idempotent read",
        serde_json::json!({"type":"object", "properties":{"value":{"type":"integer"}}, "required":["value"]})
            .as_object()
            .unwrap()
            .clone(),
    );
    idempotent_tool.annotations = Some(gents_protocol::mcp::ToolAnnotations {
        idempotent_hint: Some(true),
        ..Default::default()
    });
    let idempotent_catalog =
        gents_protocol::mcp::ListToolsResult::with_all_items(vec![idempotent_tool]);
    let idempotent_pool = crate::mcp::pool::McpPool::new_with_tool_handlers(
        move |_, _| {
            let catalog = idempotent_catalog.clone();
            async move { Ok(catalog) }
        },
        move |_| {
            let calls = Arc::clone(&idempotent_calls_for_fn);
            async move {
                if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    anyhow::bail!("connection reset by peer");
                }
                Ok(make_call_result(&["retried-ok"]))
            }
        },
    );

    let output = CallToolTool::new(remote_context(node.clone(), idempotent_pool))
        .call(
            CallToolArgs {
                service_id: "shared".into(),
                tool_name: "selected".into(),
                arguments: serde_json::json!({"value": 1}),
            },
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect("tool with idempotentHint=true must retry once on transport drop");
    assert_eq!(output, "retried-ok");
    assert_eq!(idempotent_calls.load(Ordering::SeqCst), 2);

    let unannotated_calls = Arc::new(AtomicUsize::new(0));
    let unannotated_calls_for_fn = Arc::clone(&unannotated_calls);
    let unannotated_pool = crate::mcp::pool::McpPool::new_with_tool_handlers(
        |_, _| async { Ok(catalog()) },
        move |_| {
            let calls = Arc::clone(&unannotated_calls_for_fn);
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Err::<gents_protocol::mcp::CallToolResponse, _>(anyhow::anyhow!(
                    "connection reset by peer"
                ))
            }
        },
    );

    let error = CallToolTool::new(remote_context(node.clone(), unannotated_pool))
        .call(
            CallToolArgs {
                service_id: "shared".into(),
                tool_name: "selected".into(),
                arguments: serde_json::json!({"value": 1}),
            },
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect_err("tool without retry annotations must fail permanently");
    assert!(format!("{error:#}").contains("connection reset"));
    assert_eq!(unannotated_calls.load(Ordering::SeqCst), 1);

    node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn call_tool_end_to_end_fails_closed_for_input_required_and_unsolicited_task() {
    use gents_loop::tool_call_lifecycle::{FailureClass, ToolOutcome};
    use gents_protocol::mcp::{
        CallToolResponse, CreateTaskResult, InputRequiredResult, TaskStatus, TASKS_EXTENSION_ID,
    };

    let (db, _runtime) = test_node().await;
    let node = db.node.clone();
    seed_registry_service(&node, "shared", "127.0.0.1", 9200).await;

    let mut input_requests = serde_json::Map::new();
    input_requests.insert(
        "approve".to_owned(),
        serde_json::json!({ "method": "elicitation/create" }),
    );
    let mrtr_pool = crate::mcp::pool::McpPool::new_with_tool_handlers(
        |_, _| async { Ok(catalog()) },
        move |_| {
            let input_requests = input_requests.clone();
            async move {
                Ok(CallToolResponse::InputRequired(InputRequiredResult {
                    result_type: "input_required".to_owned(),
                    input_requests: Some(input_requests),
                    request_state: Some("opaque-secret-token".to_owned()),
                    meta: None,
                }))
            }
        },
    );
    let mrtr_err = CallToolTool::new(remote_context(node.clone(), mrtr_pool))
        .call(
            CallToolArgs {
                service_id: "shared".into(),
                tool_name: "selected".into(),
                arguments: serde_json::json!({"value": 1}),
            },
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect_err("input_required must fail closed through CallToolTool");
    match ToolOutcome::from_dispatch("call_tool", Err(mrtr_err.into_dispatch_error())) {
        ToolOutcome::Failed { class, text, .. } => {
            assert_eq!(class, FailureClass::External);
            assert!(text.contains("mcp_input_required_unsupported"), "{text}");
            assert!(text.contains("approve"), "{text}");
            assert!(!text.contains("opaque-secret-token"), "{text}");
        }
        other => panic!("expected Failed outcome, got {other:?}"),
    }

    let task_pool = crate::mcp::pool::McpPool::new_with_tool_handlers(
        |_, _| async { Ok(catalog()) },
        |_| async {
            Ok(CallToolResponse::Task(CreateTaskResult {
                result_type: "task".to_owned(),
                task_id: "task-unsolicited-1".to_owned(),
                status: TaskStatus::Working,
                status_message: None,
                created_at: "2026-07-28T10:00:00Z".to_owned(),
                last_updated_at: "2026-07-28T10:00:00Z".to_owned(),
                ttl_ms: None,
                poll_interval_ms: Some(1000),
                input_requests: None,
                result: None,
                error: None,
                meta: None,
            }))
        },
    );
    let task_err = CallToolTool::new(remote_context(node.clone(), task_pool))
        .call(
            CallToolArgs {
                service_id: "shared".into(),
                tool_name: "selected".into(),
                arguments: serde_json::json!({"value": 1}),
            },
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .expect_err("unsolicited task must fail closed through CallToolTool");
    match ToolOutcome::from_dispatch("call_tool", Err(task_err.into_dispatch_error())) {
        ToolOutcome::Failed { class, text, .. } => {
            assert_eq!(class, FailureClass::External);
            assert!(text.contains("mcp_unsolicited_task"), "{text}");
            assert!(text.contains("task-unsolicited-1"), "{text}");
            assert!(text.contains(TASKS_EXTENSION_ID), "{text}");
        }
        other => panic!("expected Failed outcome, got {other:?}"),
    }

    node.shutdown().await.unwrap();
}
