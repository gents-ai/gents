use gents_host::readiness::load_live_node_readiness;
use gents_store::config_client::GraphqlEndpoint;
use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use gents_protocol::row::{
    decode_node_readiness_snapshot, project_node_readiness_summary, ProjectedNodeReadinessSummary,
};
use serde_json::{json, Value};

use std::io::IsTerminal as _;

use crate::access::current_keychain_wait;
use crate::args::{StatusArgs, TextJsonOutputFormat};
use crate::report::print_json;
use gents_service::home_state::read_runtime_state;
use gents_service::home_state::resolve_graphql_endpoint;
use gents_service::home_state::resolve_home_dir;
use gents_service::home_state::resolve_node_did;
use gents_store::config_client::ConfigAccess;

pub async fn status(args: StatusArgs) -> Result<()> {
    let format = match args.output {
        Some(format) => format,
        None if std::io::stdout().is_terminal() => TextJsonOutputFormat::Text,
        None => TextJsonOutputFormat::Json,
    };
    let graphql = resolve_graphql_endpoint(args.graphql.as_deref(), args.home.as_deref())
        .await
        .map_err(|error| {
            if is_endpoint_unreachable(&error) {
                error.context("check the runtime address or run `gents` to set up this home and start its runtime, then retry `gents status`")
            } else {
                error
            }
        })?;
    let node_did = resolve_node_did(args.home.as_deref(), args.node_did.as_deref())?;
    let output = load_runtime_status_output(args.home.as_deref(), &graphql, &node_did)
        .await
        .map_err(|error| {
            attach_local_keychain_wait(error, args.graphql.is_none(), || {
                gents_service::native_service::user_home()
                    .ok()
                    .as_deref()
                    .and_then(current_keychain_wait)
            })
        })?;
    if format == TextJsonOutputFormat::Json {
        return print_json(&output);
    }
    let home_flag = args
        .home
        .as_deref()
        .map(|home| match home.display().to_string() {
            home if home.contains(char::is_whitespace) => format!(" --home '{home}'"),
            home => format!(" --home {home}"),
        })
        .unwrap_or_default();
    for line in status_summary(&output, &home_flag) {
        println!("{line}");
    }
    Ok(())
}

/// The terminal summary of `load_runtime_status_output`; `home_flag` is the
/// ` --home H` suffix the next calls repeat, empty for the default home.
fn status_summary(output: &Value, home_flag: &str) -> Vec<String> {
    let text = |field: &str| output[field].as_str().unwrap_or("unknown").to_owned();
    let readiness = text("readiness_status");
    let node_name = output["runtime_state"]["node_name"]
        .as_str()
        .unwrap_or("unknown");
    let ready = output["runnable_agent_count"].as_u64().unwrap_or(0);
    let off: Vec<&str> = output["off_agents"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let unavailable = output["unavailable_agent_count"]
        .as_u64()
        .unwrap_or(0)
        .saturating_sub(off.len() as u64);
    let backends = output["backend_probes"]
        .as_object()
        .map(|probes| {
            probes
                .iter()
                .map(|(backend, probe)| {
                    format!("{backend} {}", probe["state"].as_str().unwrap_or("unknown"))
                })
                .collect::<Vec<_>>()
                .join(", ")
        })
        .filter(|line| !line.is_empty())
        .unwrap_or_else(|| "not reported".to_owned());
    let mut lines = vec![
        format!("readiness  {readiness}"),
        format!("node       {node_name} ({})", text("node_did")),
        format!("home       {}", text("home")),
        format!("endpoint   {}", text("graphql")),
        match off.len() {
            0 => format!("agents     {ready} of {} ready", ready + unavailable),
            off => format!(
                "agents     {ready} of {} ready, {off} off",
                ready + unavailable
            ),
        },
        format!("backends   {backends}"),
    ];
    if let Some(p2p_line) = p2p_summary_line(output) {
        lines.push(p2p_line);
    }
    if readiness == "unknown" {
        let reason = output["node_readiness"]["reason"]
            .as_str()
            .unwrap_or("not reported")
            .replace('_', " ");
        lines.push(format!("why        {reason}"));
    }
    if let Some(agents) = output["unavailable_agents"].as_object() {
        lines.extend(
            agents
                .iter()
                .filter(|(agent, _)| !off.contains(&agent.as_str()))
                .map(|(agent, reason)| {
                    format!("  {agent}: {}", reason.as_str().unwrap_or_default())
                }),
        );
    }
    if let Some(recovery) = output
        .get(gents_protocol::startup_recovery::STARTUP_RECOVERY_STATUS_FIELD)
        .filter(|value| !value.is_null())
    {
        if let Ok(report) = serde_json::from_value::<
            gents_protocol::startup_recovery::StartupRecoveryReport,
        >(recovery.clone())
        {
            if report.should_notify() {
                lines.push(format!("recovery   {}", report.summary));
            }
        }
    }
    if let Some(requests) = output
        .pointer("/liveness/requests")
        .and_then(Value::as_array)
        .filter(|requests| !requests.is_empty())
    {
        lines.push(format!("requests   {} active", requests.len()));
        for request in requests {
            let id = request
                .get("request_id")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let progress = match (
                request.get("progress_observation").and_then(Value::as_str),
                request.get("last_progress_age_ms").and_then(Value::as_i64),
            ) {
                (Some("observed"), Some(age_ms)) => {
                    format!("last progress {}s ago", age_ms.max(0) / 1_000)
                }
                _ => "progress unknown".to_owned(),
            };
            lines.push(format!("  {id}: {progress}"));
        }
    }
    if readiness != "ready" {
        lines.push(format!("Next: gents runtime diagnose{home_flag}"));
    }
    lines.push(format!(
        "Every field: gents status{home_flag} --output json"
    ));
    lines
}

fn p2p_summary_line(output: &Value) -> Option<String> {
    let error = output["p2p_error"]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let transport = output["p2p_transport"].as_str();
    let broadcast_state = output["p2p_broadcast_state"].as_str();
    if error.is_none() && transport.is_none() && broadcast_state.is_none() {
        return None;
    }
    if let Some(error) = error {
        return Some(match transport {
            Some(transport) => format!("p2p        {transport} (unavailable: {error})"),
            None => format!("p2p        unavailable ({error})"),
        });
    }
    let transport = transport.unwrap_or("unknown");
    match broadcast_state {
        Some("disabled") => Some(format!("p2p        disabled (transport: {transport})")),
        Some("idle_no_peers") => Some(format!(
            "p2p        {transport} (no peers; periodic heartbeats idle, ready to accept peers)"
        )),
        Some("starting") => Some(format!(
            "p2p        {transport} (starting; periodic heartbeats pending)"
        )),
        Some("standby") => Some(format!(
            "p2p        {transport} (standby; periodic heartbeats start on promotion)"
        )),
        Some("awaits_transport_grants") => Some(format!(
            "p2p        {transport} (awaiting transport grants; periodic heartbeats idle)"
        )),
        Some("observation_unavailable") => Some(format!(
            "p2p        {transport} (audience observation unavailable)"
        )),
        Some("active") => {
            let fmt_count = |value: &Value| {
                value
                    .as_u64()
                    .map_or_else(|| "?".to_owned(), |count| count.to_string())
            };
            let connected = output["p2p_connected_peers"].as_array().map_or(0, Vec::len);
            let enrolled = fmt_count(&output["p2p_enrolled_peer_count"]);
            let replicators = fmt_count(&output["p2p_replicator_count"]);
            let hubs = fmt_count(&output["p2p_hub_count"]);
            Some(format!(
                "p2p        {transport} (active: {connected} connected, {enrolled} enrolled, {replicators} replicators, {hubs} hubs)"
            ))
        }
        _ if transport == "none" => Some("p2p        disabled (transport: none)".to_owned()),
        _ => Some(format!("p2p        {transport}")),
    }
}

pub async fn load_runtime_status_output(
    home: Option<&Path>,
    graphql: &GraphqlEndpoint,
    node_did: &str,
) -> Result<Value> {
    let node_readiness_row = load_live_node_readiness(graphql, node_did).await?;
    let lifecycle = node_readiness_row
        .as_ref()
        .and_then(|row| decode_node_readiness_snapshot(row, node_did).ok());
    let (node_readiness, readiness_status, runnable_agent_count, unavailable_agents, off_agents) =
        match project_node_readiness_summary(node_readiness_row.as_ref(), node_did) {
            ProjectedNodeReadinessSummary::Observed(summary) => {
                let unavailable = summary
                    .unavailable_agents
                    .iter()
                    .map(|(agent_did, reason)| {
                        (agent_did.clone(), reason.public_message().to_string())
                    })
                    .collect::<BTreeMap<_, _>>();
                let status = if summary.is_ready() {
                    "ready"
                } else {
                    "degraded"
                };
                let off = summary
                    .unavailable_agents
                    .iter()
                    .filter(|(_, reason)| !reason.degrades_node())
                    .map(|(agent_did, _)| agent_did.clone())
                    .collect::<Vec<_>>();
                (
                    serde_json::to_value(&summary.snapshot).unwrap_or(Value::Null),
                    status,
                    summary.ready_count,
                    unavailable,
                    off,
                )
            }
            ProjectedNodeReadinessSummary::Unknown(reason) => (
                json!({ "state": "unknown", "reason": reason }),
                "unknown",
                0,
                BTreeMap::new(),
                Vec::new(),
            ),
        };
    let runtime_row = ConfigAccess::Graphql(graphql.clone())
        .read_view(&gents_store::views::runtime::NodeRuntimeList::new(node_did).limit(1))
        .await?
        .into_iter()
        .next()
        .map(serde_json::to_value)
        .transpose()?
        .unwrap_or(Value::Null);
    let runtime_status = fetch_runtime_status(graphql).await.ok();
    let liveness_value = liveness_value(runtime_status.as_ref(), graphql, node_did).await;
    let backend_probes = runtime_status
        .as_ref()
        .map(|status| json!(runtime_backend_probes(status, node_did)))
        .unwrap_or(Value::Null);
    let home_dir = resolve_home_dir(home);
    let runtime_state = read_runtime_state(&home_dir)?;
    let startup_recovery = match runtime_status
        .as_ref()
        .and_then(|status| {
            status
                .get(gents_protocol::startup_recovery::STARTUP_RECOVERY_STATUS_FIELD)
                .cloned()
        })
        .filter(|value| !value.is_null())
        .filter(|value| {
            value
                .get("node_did")
                .and_then(Value::as_str)
                .is_none_or(|did| did == node_did)
        }) {
        Some(value) => value,
        None => {
            let fallback_home = home_dir.clone();
            let expected_node_did = node_did.to_owned();
            nuclei::task::spawn_blocking(move || {
                gents_protocol::startup_recovery::read_startup_recovery_report(&fallback_home)
                    .ok()
                    .flatten()
                    .filter(|report| report.node_did == expected_node_did)
                    .and_then(|report| serde_json::to_value(report).ok())
            })
            .await
            .unwrap_or(Value::Null)
        }
    };
    let p2p_status = match runtime_status
        .as_ref()
        .and_then(|status| status.get("p2p"))
        .filter(|p2p| p2p.is_object() && p2p.get("enabled").is_some())
        .cloned()
    {
        Some(p2p) => p2p,
        None => gents_host::p2p_status::load_live_http_p2p_status(Some(&home_dir), graphql).await,
    };
    let background_completion =
        match gents_session::background_diagnostics::load_background_completion_diagnostics(
            &ConfigAccess::Graphql(graphql.clone()),
            node_did,
        )
        .await
        {
            Ok(diagnostics) => serde_json::to_value(diagnostics).unwrap_or(Value::Null),
            Err(error) => json!({
                "state": "unavailable",
                "error": error.to_string(),
            }),
        };
    let mut output = json!({
        "home": home_dir,
        "graphql": graphql,
        "node_did": node_did,
        "runtime_state": runtime_state,
        "runtime": runtime_row,
        "liveness": liveness_value,
        "backend_probes": backend_probes,
        "p2p": p2p_status,
        "background_completion": background_completion,
        "startup_recovery": startup_recovery,
        "node_readiness": node_readiness,
        "readiness_status": readiness_status,
        "runnable_agent_count": runnable_agent_count,
        "unavailable_agent_count": unavailable_agents.len(),
        "unavailable_agents": unavailable_agents,
        "off_agents": off_agents,
    });
    if let Some(map) = output.as_object_mut() {
        for field in [
            "reconcile_phase",
            "agent_executor_capacity",
            "agent_executor_queue_depth",
            "last_reconcile_result",
            "last_reconcile_error",
            "last_reconcile_completed_at",
        ] {
            map.insert(
                field.to_string(),
                runtime_row.get(field).cloned().unwrap_or(Value::Null),
            );
        }
        for (field, value) in [
            (
                "process_state",
                lifecycle
                    .as_ref()
                    .map(|snapshot| json!(snapshot.process_state))
                    .unwrap_or(Value::Null),
            ),
            (
                "active_generation",
                lifecycle
                    .as_ref()
                    .map(|snapshot| json!(snapshot.active_generation))
                    .unwrap_or(Value::Null),
            ),
            (
                "router_generation",
                lifecycle
                    .as_ref()
                    .map(|snapshot| json!(snapshot.router_generation))
                    .unwrap_or(Value::Null),
            ),
            (
                "default_agent_did",
                lifecycle
                    .as_ref()
                    .map(|snapshot| json!(snapshot.default_agent_did))
                    .unwrap_or(Value::Null),
            ),
        ] {
            map.insert(field.to_string(), value);
        }
        let agent_executors = runtime_row
            .get("agent_executor_status_json")
            .and_then(Value::as_str)
            .and_then(|json| serde_json::from_str::<Value>(json).ok())
            .unwrap_or(Value::Null);
        map.insert("agent_executors".to_string(), agent_executors);
        let p2p_value = map.get("p2p").cloned().unwrap_or(Value::Null);
        gents_host::p2p_status::flatten_p2p_fields(map, &p2p_value);
    }
    Ok(output)
}

pub async fn load_liveness_value(graphql: &GraphqlEndpoint, node_did: &str) -> Value {
    let runtime_status = fetch_runtime_status(graphql).await.ok();
    liveness_value(runtime_status.as_ref(), graphql, node_did).await
}

/// The runtime's liveness when its answer carries one; otherwise the store's,
/// with the native executors the runtime reported beside it when it answered
/// (`tla/RuntimeStatusLiveness.tla`).
async fn liveness_value(
    runtime_status: Option<&Value>,
    graphql: &GraphqlEndpoint,
    node_did: &str,
) -> Value {
    if let Some(liveness) = runtime_status.and_then(|status| status.get("liveness")) {
        return liveness.clone();
    }
    let Ok(data) =
        gents_host::http::prometheus::store::load_metrics_query_data(graphql, node_did).await
    else {
        return Value::Null;
    };
    let executors = runtime_status
        .and_then(|status| status.get(gents_host::http::router::NATIVE_EXECUTORS_STATUS_FIELD))
        .and_then(|executors| serde_json::from_value(executors.clone()).ok());
    let liveness = match executors {
        Some(executors) => {
            gents_host::http::liveness::with_active_native_executors(data.liveness, executors)
        }
        None => data.liveness,
    };
    serde_json::to_value(&liveness).unwrap_or(Value::Null)
}

/// The runtime's measured backend probes keyed by backend ID, only when the
/// runtime serving `graphql` is `node_did`'s: probes carry no owner scope.
pub async fn load_runtime_backend_probes(
    graphql: &GraphqlEndpoint,
    node_did: &str,
) -> BTreeMap<String, Value> {
    match fetch_runtime_status(graphql).await {
        Ok(status) => runtime_backend_probes(&status, node_did),
        Err(_) => BTreeMap::new(),
    }
}

fn runtime_backend_probes(status: &Value, node_did: &str) -> BTreeMap<String, Value> {
    if status.get("node_did").and_then(Value::as_str) != Some(node_did) {
        return BTreeMap::new();
    }
    status
        .get(gents_host::http::router::BACKEND_PROBES_STATUS_FIELD)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|probe| {
            let backend_id = probe.get("backend_id")?.as_str()?;
            Some((backend_id.to_string(), probe.clone()))
        })
        .collect()
}

/// Waits for the runtime's answer, which the runtime bounds by its own
/// budgets; a total timeout here dropped a live runtime's answer on a loaded
/// host (`tla/RuntimeStatusLiveness.tla`, `ClientWindow`).
pub async fn fetch_runtime_status(graphql: &GraphqlEndpoint) -> Result<Value> {
    let status_url = gents_host::readiness::runtime_status_url(graphql)?;
    let client = gents_protocol::graphql::store_http_client_builder()
        .and_then(net::http::ClientBuilder::build)
        .context("building runtime status client")?;
    graphql
        .send_resolving(|graphql| graphql.authorize(client.get(&status_url)))
        .await?
        .and_then(net::http::Response::error_for_status)
        .with_context(|| format!("reading runtime status from {status_url}"))?
        .json()
        .await
        .with_context(|| format!("decoding runtime status from {status_url}"))
}

fn is_endpoint_unreachable(error: &anyhow::Error) -> bool {
    gents_store::client_error::BridgeError::carried_by(error).is_some_and(|cause| {
        cause.code == gents_store::client_error::BridgeErrorCode::EndpointUnreachable
    }) || gents_protocol::graphql::graphql_transport_source(error.as_ref())
        .is_some_and(|cause| cause.is_connect() || cause.is_timeout())
}

fn attach_local_keychain_wait<F>(
    error: anyhow::Error,
    local_home: bool,
    wait_message: F,
) -> anyhow::Error
where
    F: FnOnce() -> Option<String>,
{
    if !local_home || !is_endpoint_unreachable(&error) {
        return error;
    }
    match wait_message() {
        Some(message) => error.context(message),
        None => error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_unreachable_status_attaches_keychain_wait_and_remote_does_not() {
        let unreachable = anyhow::Error::from(
            gents_store::client_error::BridgeError::endpoint_unreachable(
                "http://127.0.0.1:9191",
                "connection refused",
            ),
        );
        let local = attach_local_keychain_wait(unreachable, true, || {
            Some("waiting on Keychain".to_owned())
        });
        assert!(local.to_string().contains("waiting on Keychain"));

        let remote_err = anyhow::Error::from(
            gents_store::client_error::BridgeError::endpoint_unreachable(
                "http://remote.example:9191",
                "connection refused",
            ),
        );
        let remote = attach_local_keychain_wait(remote_err, false, || {
            Some("waiting on Keychain".to_owned())
        });
        assert!(!remote.to_string().contains("waiting on Keychain"));
    }

    #[test]
    fn runtime_backend_probes_belong_to_the_status_node() {
        let status = json!({
            "node_did": "did:key:owner",
            "backend_probes": [
                {"backend_id": "claude", "state": "degraded", "last_error": "404"},
                {"state": "healthy"},
            ],
        });
        let probes = runtime_backend_probes(&status, "did:key:owner");
        assert_eq!(probes.len(), 1);
        assert_eq!(probes["claude"]["last_error"], "404");
        assert!(runtime_backend_probes(&status, "did:key:other").is_empty());
    }

    #[test]
    fn a_degraded_summary_names_the_unavailable_agent_and_the_next_call() {
        let output = json!({
            "home": "/h",
            "graphql": "http://127.0.0.1:9191/api/v0/graphql",
            "node_did": "did:key:node",
            "runtime_state": {"node_name": "default"},
            "readiness_status": "degraded",
            "runnable_agent_count": 1,
            "unavailable_agent_count": 1,
            "unavailable_agents": {"did:key:agent": "behavior is disabled"},
            "backend_probes": {"claude": {"state": "healthy"}},
        });
        let lines = status_summary(&output, " --home /h");
        assert_eq!(
            lines,
            [
                "readiness  degraded",
                "node       default (did:key:node)",
                "home       /h",
                "endpoint   http://127.0.0.1:9191/api/v0/graphql",
                "agents     1 of 2 ready",
                "backends   claude healthy",
                "  did:key:agent: behavior is disabled",
                "Next: gents runtime diagnose --home /h",
                "Every field: gents status --home /h --output json",
            ]
        );
    }

    #[test]
    fn status_summary_shows_recovery_line_only_when_noteworthy() {
        let mut output = json!({
            "home": "/h",
            "graphql": "http://127.0.0.1:9191/api/v0/graphql",
            "node_did": "did:key:node",
            "runtime_state": {"node_name": "default"},
            "readiness_status": "ready",
            "runnable_agent_count": 1,
            "unavailable_agent_count": 0,
            "unavailable_agents": {},
            "backend_probes": {"claude": {"state": "healthy"}},
            "startup_recovery": {
                "node_did": "did:key:node",
                "recorded_at": "2026-12-20T00:00:00Z",
                "previous_exit": "clean_shutdown",
                "previous_run_unclean": false,
                "recovered_any": false,
                "recovery_failed": false,
                "notice_emitted": false,
                "counts": {
                    "tool_calls_recovered": 0,
                    "requests_recovered": 0,
                    "background_wakes_redriven": 0,
                    "responses_recovered": 0,
                    "inference_calls_recovered": 0,
                    "task_hooks_recovered": 0,
                },
                "summary": "Clean startup after graceful shutdown; no stuck work found.",
            },
        });
        let clean_lines = status_summary(&output, "");
        assert!(
            !clean_lines.iter().any(|line| line.starts_with("recovery")),
            "clean no-op startup should not clutter status summary: {clean_lines:?}"
        );

        output["startup_recovery"] = json!({
            "node_did": "did:key:node",
            "recorded_at": "2026-12-20T00:00:00Z",
            "previous_exit": "unclean",
            "previous_run_unclean": true,
            "recovered_any": false,
            "recovery_failed": false,
            "notice_emitted": true,
            "counts": {
                "tool_calls_recovered": 0,
                "requests_recovered": 0,
                "background_wakes_redriven": 0,
                "responses_recovered": 0,
                "inference_calls_recovered": 0,
                "task_hooks_recovered": 0,
            },
            "summary": "Previous runtime exited uncleanly (last process state: ready). No stuck work found.",
        });
        let unclean_lines = status_summary(&output, "");
        assert!(
            unclean_lines.iter().any(|line| {
                line == "recovery   Previous runtime exited uncleanly (last process state: ready). No stuck work found."
            }),
            "unclean startup should surface recovery line: {unclean_lines:?}"
        );
    }

    #[test]
    fn summary_reports_p2p_disabled_idle_no_peers_and_active_states() {
        let base = |extra: Value| {
            let mut output = json!({
                "home": "/h",
                "graphql": "http://127.0.0.1:9191/api/v0/graphql",
                "node_did": "did:key:node",
                "runtime_state": {"node_name": "default"},
                "readiness_status": "ready",
                "runnable_agent_count": 1,
                "unavailable_agent_count": 0,
                "backend_probes": {"claude": {"state": "healthy"}},
            });
            for (k, v) in extra.as_object().unwrap() {
                output[k] = v.clone();
            }
            status_summary(&output, "")
        };

        assert!(base(json!({
            "p2p_transport": "none",
            "p2p_broadcast_state": "disabled",
        }))
        .iter()
        .any(|line| line == "p2p        disabled (transport: none)"));

        assert!(base(json!({
            "p2p_transport": "pinc",
            "p2p_broadcast_state": "idle_no_peers",
        }))
        .iter()
        .any(|line| {
            line == "p2p        pinc (no peers; periodic heartbeats idle, ready to accept peers)"
        }));

        assert!(base(json!({
            "p2p_transport": "pinc",
            "p2p_broadcast_state": "active",
            "p2p_connected_peers": ["peer-1"],
            "p2p_enrolled_peer_count": 1,
            "p2p_replicator_count": 2,
            "p2p_hub_count": 0,
        }))
        .iter()
        .any(|line| {
            line == "p2p        pinc (active: 1 connected, 1 enrolled, 2 replicators, 0 hubs)"
        }));

        assert!(base(json!({
            "p2p_transport": "pinc",
            "p2p_broadcast_state": "standby",
        }))
        .iter()
        .any(|line| {
            line == "p2p        pinc (standby; periodic heartbeats start on promotion)"
        }));

        assert!(base(json!({
            "p2p_transport": "pinc",
            "p2p_broadcast_state": "awaits_transport_grants",
        }))
        .iter()
        .any(|line| {
            line == "p2p        pinc (awaiting transport grants; periodic heartbeats idle)"
        }));

        assert!(base(json!({
            "p2p_transport": "pinc",
            "p2p_broadcast_state": "idle_no_peers",
            "p2p_error": "connection refused",
        }))
        .iter()
        .any(|line| line == "p2p        pinc (unavailable: connection refused)"));
    }

    #[test]
    fn summary_shows_progress_unknown_for_unobserved_active_requests() {
        let output = json!({
            "home": "/h",
            "graphql": "http://127.0.0.1:9191/api/v0/graphql",
            "node_did": "did:key:node",
            "runtime_state": {"node_name": "default"},
            "readiness_status": "ready",
            "runnable_agent_count": 1,
            "unavailable_agent_count": 0,
            "backend_probes": {"claude": {"state": "healthy"}},
            "liveness": {
                "requests": [
                    {
                        "request_id": "req-unobserved",
                        "claimed_at": "2026-12-23T20:20:00Z",
                        "last_progress_at": null,
                        "last_progress_age_ms": null,
                        "progress_observation": "unavailable",
                    },
                    {
                        "request_id": "req-observed",
                        "claimed_at": "2026-12-23T20:20:00Z",
                        "last_progress_at": "2026-12-23T22:30:51Z",
                        "last_progress_age_ms": 9_000,
                        "progress_observation": "observed",
                    }
                ]
            }
        });
        let lines = status_summary(&output, "");
        assert!(
            lines.iter().any(|line| line == "requests   2 active"),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line == "  req-unobserved: progress unknown"),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line == "  req-observed: last progress 9s ago"),
            "{lines:?}"
        );
    }
}
