use gents_loop::tool::Tool;
use gents_loop::tool::ToolDefinition;
use serde::Deserialize;

use crate::mcp::health::HealthStatus;

use super::shared::{format_health_status, MetaToolContext, MetaToolError};

#[derive(Debug, Deserialize)]
pub struct DiscoverToolsArgs {
    #[serde(default)]
    pub(super) query: Option<String>,
}

#[derive(Clone)]
pub struct DiscoverToolsTool {
    ctx: MetaToolContext,
    /// Services whose own tools could not be listed when these were built.
    unlisted: Vec<String>,
}

impl DiscoverToolsTool {
    #[cfg(test)]
    pub(crate) fn new(ctx: MetaToolContext) -> Self {
        Self::with_unlisted(ctx, Vec::new())
    }

    pub(crate) fn with_unlisted(ctx: MetaToolContext, unlisted: Vec<String>) -> Self {
        Self { ctx, unlisted }
    }
}

impl Tool for DiscoverToolsTool {
    const NAME: &'static str = "discover_tools";

    type Error = MetaToolError;
    type Args = DiscoverToolsArgs;
    type Output = String;

    async fn definition(&self, _prompt: String) -> ToolDefinition {
        let mut description =
            "Browse or search available MCP data service tools. Returns a compact \
                index of services and their tools (name + one-line description). Call with \
                no query to list all services, or provide a search query to filter. Use \
                describe_tool to get the compact required/optional argument contract before \
                calling a tool; request raw_schema only when exact JSON Schema is needed. \
                Native direct tools such as file or bash tools are not data services and are \
                described by their own tool definitions."
                .to_string();
        if !self.unlisted.is_empty() {
            description.push_str(&format!(
                " These selected services did not answer when your tools were prepared, so \
                 their tools are not listed individually: {}. Call discover_tools to see \
                 whether one is back, then describe_tool and call_tool to use it.",
                self.unlisted.join(", ")
            ));
        }
        ToolDefinition {
            name: Self::NAME.to_string(),
            description,
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Optional search query to filter services and tools."
                    }
                }
            }),
        }
    }

    async fn call(
        &self,
        args: Self::Args,
        _context: &gents_loop::tool::ToolCallEnvelope,
    ) -> Result<Self::Output, Self::Error> {
        let services = crate::mcp::registry::configured_mcp_services_on(
            &gents_store::config_client::ConfigAccess::local_as(
                self.ctx.node.clone(),
                self.ctx.actor.clone(),
            ),
            &self.ctx.node_did,
        )
        .await
        .map_err(anyhow::Error::from)?
        .into_iter()
        .filter(|service| {
            service.enabled && self.ctx.service_selection(&service.service_id).is_some()
        })
        .collect::<Vec<_>>();
        if services.is_empty() {
            return Ok(if self.ctx.allowed_mcp_service_ids.is_empty() {
                "No MCP services are allowed for this agent.".to_string()
            } else {
                format!(
                    "No allowed data services are currently online. Allowed services: {}.",
                    self.ctx.allowed_mcp_service_ids.join(", ")
                )
            });
        }
        let query = args.query.as_deref().unwrap_or_default().to_lowercase();
        let has_query = !query.trim().is_empty();
        let results = futures::future::join_all(services.iter().map(|service| async {
            let sid = &service.service_id;
            let route = match super::shared::lookup_service(&self.ctx, sid).await {
                Ok(route) => route,
                Err(error) => return Err(error),
            };
            let health = self.ctx.health.get(sid).await;
            let unreachable = matches!(
                health.as_ref().map(|h| h.status),
                Some(HealthStatus::Unreachable)
            );
            let catalog = if unreachable {
                None
            } else {
                self.ctx.list_tools(sid, &route).await.ok()
            };
            let names = catalog
                .map(|catalog| {
                    catalog
                        .tools
                        .into_iter()
                        .filter(|tool| self.ctx.is_tool_allowed(sid, tool.name.as_ref()))
                        .map(|tool| {
                            (
                                tool.name.to_string(),
                                tool.description.unwrap_or_default().to_string(),
                            )
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            Ok((health, unreachable, names))
        }))
        .await;
        let mut output = String::new();
        let mut unavailable_skipped = 0usize;
        for (service, result) in services.iter().zip(results) {
            let sid = &service.service_id;
            let name = service.display_name.as_deref().unwrap_or(sid);
            let description = service.description.as_deref().unwrap_or_default();
            match result {
                Err(error) => {
                    if has_query {
                        let haystack = format!("{sid} {name} {description}").to_lowercase();
                        if !query.split_whitespace().all(|word| haystack.contains(word)) {
                            unavailable_skipped += 1;
                            continue;
                        }
                    }
                    output.push_str(&format!(
                        "## {name} ({sid})\nStatus: unavailable: {error:#}\n\n"
                    ));
                }
                Ok((health, unreachable, names)) => {
                    if has_query {
                        let haystack = format!(
                            "{sid} {name} {description} {}",
                            names
                                .iter()
                                .map(|(name, description)| format!("{name} {description}"))
                                .collect::<Vec<_>>()
                                .join(" ")
                        )
                        .to_lowercase();
                        if !query.split_whitespace().all(|word| haystack.contains(word)) {
                            continue;
                        }
                    }
                    output.push_str(&format!(
                        "## {name} ({sid})\nStatus: {}\n{description}\n\nTools:\n",
                        format_health_status(health.as_ref())
                    ));
                    if unreachable {
                        output.push_str("  (not contacted — service is unreachable)\n");
                    }
                    for (name, description) in names {
                        output.push_str(&format!("  - {name}: {description}\n"));
                    }
                    output.push_str("Next: call describe_tool with this service_id and a tool_name before call_tool.\n\n");
                }
            }
        }
        Ok(if output.is_empty() {
            if unavailable_skipped > 0 {
                format!(
                    "No services matched query {query:?}. {} service(s) are enabled ({unavailable_skipped} unavailable).",
                    services.len()
                )
            } else {
                format!(
                    "No services matched query {query:?}. {} service(s) are enabled.",
                    services.len()
                )
            }
        } else {
            output
        })
    }
}

#[cfg(test)]
mod benchmark;
#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::mcp::health::ServiceHealthMap;
    use crate::mcp::pool::McpPool;

    #[nuclei::test]
    async fn discover_filters_out_disallowed_registry_services() {
        let (db, _runtime) = super::super::tests::test_node().await;
        let node = db.node.clone();
        super::super::tests::seed_registry_service(&node, "observability-mcp", "localhost", 1)
            .await;
        let mut context = test_context(node, McpPool::new(), ServiceHealthMap::new());
        context.allowed_mcp_service_ids = vec!["x-data".to_string()];
        context.remote_tools =
            super::super::tests::remote_selection(&["x-data"], &["search_posts"]);
        let tool = DiscoverToolsTool::new(context);

        let output = tool
            .call(
                DiscoverToolsArgs { query: None },
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .expect("discover should return model-readable text");

        assert_eq!(
            output,
            "No allowed data services are currently online. Allowed services: x-data."
        );
        assert!(!output.contains("observability-mcp"));
    }

    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use chrono::Utc;
    use gents_protocol::mcp::{ListToolsResult, Tool as McpTool};

    use crate::mcp::health::{HealthStatus, ServiceHealth};

    use super::super::tests::seed_registry_service;

    fn stub_tool(name: &str) -> McpTool {
        let schema = serde_json::json!({ "type": "object", "properties": {} })
            .as_object()
            .expect("object schema")
            .clone();
        McpTool::new(name.to_string(), format!("{name} tool"), schema)
    }

    fn test_context(
        node: Arc<defra_node::Node>,
        mcp_pool: McpPool,
        health: ServiceHealthMap,
    ) -> MetaToolContext {
        let node_did = node.node_identity_did().unwrap().to_owned();
        MetaToolContext {
            configuration: gents_inference::resolved::ResolvedConfiguration::Static,
            actor: identity::Did::new(&node_did).unwrap(),
            node,
            mcp_pool,
            health,
            local_hostname: "studio-1".to_string(),
            local_subnet: None,
            node_did,
            allowed_mcp_service_ids: vec![
                "x-data".to_string(),
                "hf-data".to_string(),
                "web-research-mcp".to_string(),
            ],
            remote_tools: super::super::tests::remote_selection(
                &["x-data", "hf-data", "web-research-mcp"],
                &["search_posts"],
            ),
        }
    }

    #[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
    async fn discover_stays_bounded_when_a_service_endpoint_blackholes() {
        let (db, _runtime) = super::super::tests::test_node().await;
        let node = db.node.clone();
        seed_registry_service(&node, "x-data", "elsewhere", 9198).await;
        seed_registry_service(&node, "hf-data", "strangenas", 9200).await;

        // Both services must finish their native route reads before the clock
        // pauses: a paused clock auto-advances past the storage watchdog while
        // DefraDB work runs off the runtime.
        let blackholed = Arc::new(nuclei::sync::Notify::new());
        let answered = Arc::new(nuclei::sync::Notify::new());
        let (handler_entered, handler_answered) = (Arc::clone(&blackholed), Arc::clone(&answered));
        let pool = McpPool::new_with_list_tools_handler(move |service_id, _endpoint| {
            let handler_entered = Arc::clone(&handler_entered);
            let handler_answered = Arc::clone(&handler_answered);
            async move {
                if service_id == "hf-data" {
                    handler_entered.notify_one();
                    std::future::pending::<()>().await;
                }
                handler_answered.notify_one();
                Ok(ListToolsResult::with_all_items(vec![stub_tool(
                    "search_posts",
                )]))
            }
        });

        let tool = DiscoverToolsTool::new(test_context(node, pool, ServiceHealthMap::new()));
        let discovery = nuclei::spawn(async move {
            tool.call(
                DiscoverToolsArgs { query: None },
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
        });
        nuclei::time::timeout(Duration::from_secs(30), async {
            nuclei::join!(blackholed.notified(), answered.notified())
        })
        .await
        .expect("discovery reaches both endpoints after their native reads");
        nuclei::time::pause();
        let output = nuclei::time::timeout(Duration::from_secs(3600), discovery)
            .await
            .expect("discover_tools must stay bounded when a service endpoint blackholes")
            .expect("discover returns model-readable text");
        nuclei::time::resume();

        assert!(
            output.contains("search_posts"),
            "healthy service tools must still be listed: {output}"
        );
        assert!(
            output.contains("hf-data"),
            "the unreachable service must still appear in the index: {output}"
        );
    }

    #[nuclei::test]
    async fn discover_contact_decisions_match_lean_preflight_health_gate() {
        let (db, _runtime) = super::super::tests::test_node().await;
        let node = db.node.clone();
        seed_registry_service(&node, "x-data", "elsewhere", 9198).await;

        for case in
            gents_lean_vocab::families::contracts_tool_preflight_discover::cases::<String, String>()
        {
            let contacted = Arc::new(AtomicBool::new(false));
            let contacted_in_handler = Arc::clone(&contacted);
            let pool = McpPool::new_with_list_tools_handler(move |_service_id, _endpoint| {
                let contacted = Arc::clone(&contacted_in_handler);
                async move {
                    contacted.store(true, Ordering::SeqCst);
                    Ok(ListToolsResult::with_all_items(vec![stub_tool(
                        "search_posts",
                    )]))
                }
            });

            let health = ServiceHealthMap::new();
            health
                .set_for_test(
                    "x-data",
                    ServiceHealth {
                        status: match case.input.health.as_str() {
                            "healthy" => HealthStatus::Healthy,
                            "stale" => HealthStatus::Stale,
                            "unreachable" => HealthStatus::Unreachable,
                            other => panic!("unknown Lean health status {other:?}"),
                        },
                        last_seen: Utc::now(),
                        last_error: (case.input.health == "unreachable")
                            .then(|| "probe timed out".to_string()),
                    },
                )
                .await;

            let tool = DiscoverToolsTool::new(test_context(Arc::clone(&node), pool, health));
            let output = tool
                .call(
                    DiscoverToolsArgs { query: None },
                    &gents_loop::tool::ToolCallEnvelope::default(),
                )
                .await
                .expect("discover returns model-readable text");

            let contacted = contacted.load(Ordering::SeqCst);
            assert!(
                output.contains("x-data"),
                "service must appear in the index regardless of health: {output}"
            );
            case.check(if contacted { "dispatch" } else { "block" }.to_string());
        }
    }

    /// Each service's list_tools waits until the other has also been
    /// contacted, so a serial fan-out can never complete. Discovery reads
    /// storage through DefraDB workers, so this runs on the real clock.
    #[nuclei::test]
    async fn discover_fans_out_to_services_concurrently() {
        let (db, _runtime) = super::super::tests::test_node().await;
        let node = db.node.clone();
        seed_registry_service(&node, "x-data", "elsewhere", 9198).await;
        seed_registry_service(&node, "web-research-mcp", "studio-2", 9213).await;

        let rendezvous = Arc::new(nuclei::sync::Barrier::new(2));
        let pool = McpPool::new_with_list_tools_handler(move |_service_id, _endpoint| {
            let rendezvous = Arc::clone(&rendezvous);
            async move {
                rendezvous.wait().await;
                Ok(ListToolsResult::with_all_items(vec![stub_tool(
                    "search_posts",
                )]))
            }
        });

        let tool = DiscoverToolsTool::new(test_context(node, pool, ServiceHealthMap::new()));

        let output = tool
            .call(
                DiscoverToolsArgs { query: None },
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .expect("discover returns model-readable text");

        assert!(output.contains("x-data") && output.contains("web-research-mcp"));
        assert_eq!(
            output.matches("  - search_posts:").count(),
            2,
            "per-service list_tools must fan out concurrently; a serial \
             fan-out leaves the first service waiting for the second: {output}"
        );
    }

    #[nuclei::test]
    async fn discover_surfaces_lookup_service_failure_instead_of_blaming_empty_query() {
        let (db, _runtime) = super::super::tests::test_node().await;
        let node = db.node.clone();
        seed_registry_service(&node, "x-data", "elsewhere", 9198).await;

        let mut context = test_context(Arc::clone(&node), McpPool::new(), ServiceHealthMap::new());
        context.configuration = gents_inference::resolved::ResolvedConfiguration::Documents(
            gents_inference::resolved::SelectedConfiguration {
                node: Arc::clone(&node),
                actor: context.actor.clone(),
                documents: Vec::new(),
                summary_inference_doc_ids: Vec::new(),
            },
        );
        let tool = DiscoverToolsTool::new(context);

        let output = tool
            .call(
                DiscoverToolsArgs { query: None },
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .expect("discover returns model-readable text");

        assert!(
            output.contains(
                "## x-data (x-data)\nStatus: unavailable: MCP configuration chain is unavailable"
            ),
            "lookup_service error must surface per service: {output}"
        );
        assert!(
            !output.contains("No services matched query"),
            "empty query must never be blamed for a lookup_service error: {output}"
        );

        let unrelated_query = tool
            .call(
                DiscoverToolsArgs {
                    query: Some("nonexistent".to_string()),
                },
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .expect("discover returns model-readable text");
        assert_eq!(
            unrelated_query,
            r#"No services matched query "nonexistent". 1 service(s) are enabled (1 unavailable)."#,
            "unrelated query must not dump an unmatched unavailable service: {unrelated_query}"
        );

        let matching_query = tool
            .call(
                DiscoverToolsArgs {
                    query: Some("x-data".to_string()),
                },
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .expect("discover returns model-readable text");
        assert!(
            matching_query.contains(
                "## x-data (x-data)\nStatus: unavailable: MCP configuration chain is unavailable"
            ),
            "query matching an unavailable service must surface its lookup_service error: {matching_query}"
        );

        let resolved_tool = DiscoverToolsTool::new(test_context(
            Arc::clone(&node),
            McpPool::new_with_list_tools_handler(|_service_id, _endpoint| async move {
                Ok(ListToolsResult::with_all_items(vec![stub_tool(
                    "search_posts",
                )]))
            }),
            ServiceHealthMap::new(),
        ));
        let unmatched = resolved_tool
            .call(
                DiscoverToolsArgs {
                    query: Some("nonexistent".to_string()),
                },
                &gents_loop::tool::ToolCallEnvelope::default(),
            )
            .await
            .expect("discover returns model-readable text");
        assert_eq!(
            unmatched, r#"No services matched query "nonexistent". 1 service(s) are enabled."#,
            "non-empty query with no resolved matches should report no match: {unmatched}"
        );
    }
}
