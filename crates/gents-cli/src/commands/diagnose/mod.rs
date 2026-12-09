mod backends;
mod plugin_jobs;
mod schema;
mod tool_ceiling;

use anyhow::Result;
use gents_protocol::row::{project_node_readiness_summary, ProjectedNodeReadinessSummary};
use serde_json::{json, Value};

use crate::cli::args::DiagnoseArgs;
use crate::{
    build_config_export_bundle, graphql_endpoint_available, print_json, resolve_config_access_for,
};
use gents_host::args::P2pTransportArg;
use gents_service::home_state::read_init_config;
use gents_service::home_state::read_runtime_state;
use gents_service::home_state::resolve_home_dir;
use gents_service::home_state::resolve_node_did;

use backends::diagnose_backends;
use plugin_jobs::diagnose_plugin_jobs;
use schema::{diagnose_schema_presence, load_runtime_row};
use tool_ceiling::diagnose_tool_ceiling;

/// The one call that fixes an unavailable Agent, or the check that finds out
/// what is wrong when no single call does. The node home goes into the grant so
/// it applies here: several nodes run on one machine, and a bare `gents` acts on
/// the default home.
fn reason_next_step(
    reason: gents_protocol::node_readiness::AgentReadinessUnavailableReason,
    home: &std::path::Path,
) -> Option<String> {
    use gents_protocol::node_readiness::AgentReadinessUnavailableReason as Reason;
    match reason {
        Reason::ToolSurfaceUnavailable => {
            Some("Check installed plugins and Tools configuration on the node.".to_owned())
        }
        // The root is not known here, so the step is the call that shows each
        // root with its readers; the grant it names is the fix.
        Reason::WorkspaceRootReaderMissing => Some(format!(
            "Find the root whose readers lack the agent with `{}`, then grant it with `gents config workspace-root grant-reader --path <root> --agent-did <agent-did> --home {}`",
            gents_protocol::node_readiness::workspace_root_list_call(home),
            home.display()
        )),
        _ => None,
    }
}

pub(crate) async fn diagnose(args: DiagnoseArgs) -> Result<()> {
    let home_dir = resolve_home_dir(args.home.as_deref());
    let init_config = read_init_config(&home_dir)?;
    let mut runtime_state = read_runtime_state(&home_dir)?;
    let mut graphql = args
        .graphql
        .clone()
        .or_else(|| runtime_state.as_ref().map(|state| state.graphql.clone()));
    let mut graphql_reachable = match graphql.as_deref() {
        Some(endpoint) => graphql_endpoint_available(endpoint).await,
        None => false,
    };
    let access = match resolve_config_access_for(
        args.home.as_deref(),
        args.graphql.as_deref(),
        Some("gents runtime diagnose"),
    )
    .await
    {
        Ok((access, _)) => access,
        Err(error)
            if args.graphql.is_some()
                && gents_store::client_error::BridgeError::carried_by(&error).is_some_and(
                    |cause| {
                        cause.code
                            == gents_store::client_error::BridgeErrorCode::EndpointUnreachable
                    },
                ) =>
        {
            let matching = runtime_state
                .as_ref()
                .filter(|state| Some(&state.graphql) == graphql.as_ref());
            let p2p = gents_host::p2p_status::persisted_p2p_status(matching);
            let mut report = json!({
                "status": "degraded", "access_mode": "graphql", "graphql": graphql, "graphql_reachable": false,
                "error": error.to_string(), "p2p": p2p, "checks": {
                    "p2p": { "transport": p2p["p2p_transport"], "peer_id": p2p["p2p_peer_id"] }
                }
            });
            if let Some(map) = report.as_object_mut() {
                gents_host::p2p_status::flatten_p2p_fields(map, &p2p);
            }
            return print_json(&report);
        }
        Err(error) => return Err(error),
    };
    // Access resolution may have waited for a starting runtime to publish its
    // endpoint; refresh the observed endpoint state from the resolved access.
    if let gents_store::config_client::ConfigAccess::Graphql(endpoint) = &access {
        runtime_state = read_runtime_state(&home_dir)?;
        graphql = Some(endpoint.url().to_owned());
        graphql_reachable = graphql_endpoint_available(endpoint.url()).await;
    }
    let node_did = resolve_node_did(args.home.as_deref(), args.node_did.as_deref())?;

    let (schema_checks, bundle_result, runtime_row, readiness_row, accounts) = nuclei::join!(
        diagnose_schema_presence(&access),
        build_config_export_bundle(&access, &node_did),
        load_runtime_row(&access, &node_did),
        gents_host::readiness::load_node_readiness(&access, &node_did),
        gents_inference::auth::credential::list_accounts(&access, &node_did),
    );
    let config_load_error = bundle_result.as_ref().err().map(ToString::to_string);
    let bundle = bundle_result.ok();
    let runtime_row = match runtime_row {
        Ok(Some(row)) => row,
        Ok(None) => Value::Null,
        Err(error) => json!({
            "error": error.to_string(),
        }),
    };
    let live_runtime = graphql_reachable && runtime_row.get("node_did").is_some();
    let (runtime_node_readiness, runtime_node_readiness_check) = match readiness_row {
        Ok(row) => match project_node_readiness_summary(row.as_ref(), &node_did) {
            ProjectedNodeReadinessSummary::Observed(summary) => {
                let unavailable = summary
                    .unavailable_agents
                    .iter()
                    .map(|(agent_did, reason)| {
                        json!({
                            "agent_did": agent_did,
                            "reason": reason,
                            "message": reason.public_message(),
                            "next_step": reason_next_step(*reason, &home_dir),
                        })
                    })
                    .collect::<Vec<_>>();
                let observed_ready = summary.is_ready();
                (
                    serde_json::to_value(&summary.snapshot).unwrap_or(Value::Null),
                    json!({
                        "ok": !live_runtime || observed_ready,
                        "required": live_runtime,
                        "status": if observed_ready { "ready" } else { "degraded" },
                        "ready_agent_count": summary.ready_count,
                        "unavailable_agents": unavailable,
                    }),
                )
            }
            ProjectedNodeReadinessSummary::Unknown(reason) => (
                json!({ "state": "unknown", "reason": reason }),
                json!({
                    "ok": !live_runtime,
                    "required": live_runtime,
                    "status": "unknown",
                    "reason": reason,
                }),
            ),
        },
        Err(error) => (
            json!({ "state": "unknown", "error": error.to_string() }),
            json!({
                "ok": !live_runtime,
                "required": live_runtime,
                "status": "unknown",
                "error": error.to_string(),
            }),
        ),
    };
    let runtime_node_readiness_ok = runtime_node_readiness_check
        .get("ok")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let agent_dids = bundle
        .as_ref()
        .into_iter()
        .flat_map(|bundle| &bundle.config.agents)
        .map(|agent| agent.agent_did.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    let default_agent_did = bundle
        .as_ref()
        .and_then(|bundle| bundle.config.default_agent_selection.as_ref())
        .and_then(|selection| selection.selected());
    let default_agent_check = match default_agent_did {
        Some(agent_did) if agent_dids.contains(agent_did) => json!({
            "ok": true,
            "default_agent_did": agent_did,
        }),
        Some(agent_did) => json!({
            "ok": false,
            "default_agent_did": agent_did,
            "error": format!("default agent {} is not present in Agent documents", agent_did),
        }),
        None => json!({
            "ok": false,
            "error": format!("Node {} is missing or has no default agent selection", node_did),
        }),
    };
    let tool_ceiling_check = diagnose_tool_ceiling(init_config.as_ref());
    let runtime_probes = match &access {
        gents_store::config_client::ConfigAccess::Graphql(endpoint) => {
            crate::commands::status::load_runtime_backend_probes(endpoint, &node_did).await
        }
        _ => Default::default(),
    };
    let backend_reports = match bundle.as_ref() {
        Some(bundle) => {
            diagnose_backends(
                &access,
                bundle,
                accounts.as_deref().unwrap_or_default(),
                &runtime_probes,
            )
            .await
        }
        None => Vec::new(),
    };
    let matching_runtime_state = runtime_state.as_ref().filter(|state| {
        graphql
            .as_deref()
            .is_some_and(|endpoint| endpoint == state.graphql)
    });
    let p2p_status = match graphql.as_deref().filter(|_| graphql_reachable) {
        Some(endpoint) => {
            let endpoint = gents_service::home_state::resolve_graphql_endpoint(
                Some(endpoint),
                args.home.as_deref(),
            )
            .await?;
            gents_host::p2p_status::load_live_http_p2p_status(Some(&home_dir), &endpoint).await
        }
        None => gents_host::p2p_status::persisted_p2p_status(matching_runtime_state),
    };
    let p2p_transport = p2p_status
        .get("p2p_transport")
        .and_then(Value::as_str)
        .unwrap_or(P2pTransportArg::None.as_str());
    let p2p_peer_id = p2p_status
        .get("p2p_peer_id")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let p2p_connected_peers = p2p_status
        .get("p2p_connected_peers")
        .and_then(Value::as_array)
        .map(|rows| rows.len())
        .unwrap_or(0);
    let p2p_error = p2p_status
        .get("p2p_error")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let p2p_ok = if p2p_transport == P2pTransportArg::None.as_str() {
        true
    } else {
        p2p_peer_id.is_some() && p2p_error.is_none()
    };
    let schemas_ok = schema_checks
        .iter()
        .filter(|check| check.get("required_for_config").and_then(Value::as_bool) == Some(true))
        .all(|check| check.get("ok").and_then(Value::as_bool) == Some(true));
    let backends_ok = backend_reports
        .iter()
        .all(|check| check.get("ok").and_then(Value::as_bool) == Some(true));
    let default_agent_ok = default_agent_check
        .get("ok")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let tool_ceiling_ok = tool_ceiling_check
        .get("ok")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let plugin_jobs_check = diagnose_plugin_jobs(&home_dir, bundle.as_ref());
    let plugin_jobs_ok = plugin_jobs_check
        .get("ok")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let principal_present = bundle.is_some();

    let chatgpt_provider = gents_inference::clients::chatgpt_codex::CHATGPT_CODEX_PROVIDER;
    let xai_provider = gents_inference::clients::xai_grok::XAI_OAUTH_PROVIDER;
    let claude_provider = gents_inference::auth::claude::CLAUDE_OAUTH_PROVIDER;
    let google_provider = gents_inference::auth::google_refresh::GOOGLE_AI_ULTRA_PROVIDER;
    let credential = |provider| {
        gents_inference::auth::credential::resolve_oauth_credential(
            &access,
            &node_did,
            provider,
            gents_inference::auth::credential::AccountPick::ProviderDefault,
        )
    };
    let (chatgpt_credential, xai_credential, claude_credential, google_credential) = nuclei::join!(
        credential(chatgpt_provider),
        credential(xai_provider),
        credential(claude_provider),
        credential(google_provider),
    );
    let access_mode = access.mode();
    crate::close_offline_access(access).await;
    let mut chatgpt_auth_check = match chatgpt_credential {
        Ok(Some(credential))
            if gents_inference::auth::credential::token_is_fresh(
                credential.access_token_expires_at,
            ) =>
        {
            json!({
                "ok": true,
                "credential_id": credential.credential_id,
                "provider": credential.provider,
                "account_id": credential.account_id,
                "chatgpt_plan_type": credential.chatgpt_plan_type,
                "expires_at": credential.access_token_expires_at,
            })
        }
        Ok(Some(credential)) => json!({
            "ok": false,
            "credential_id": credential.credential_id,
            "provider": credential.provider,
            "expires_at": credential.access_token_expires_at,
            "guidance": gents_inference::auth::credential::classify_chatgpt_auth_error(
                &node_did,
                chatgpt_provider,
                &gents_inference::auth::credential::OAuthAuthProblem::Expired,
            ),
        }),
        Ok(None) => json!({
            "ok": false,
            "provider": chatgpt_provider,
            "guidance": gents_inference::auth::credential::classify_chatgpt_auth_error(
                &node_did,
                chatgpt_provider,
                &gents_inference::auth::credential::OAuthAuthProblem::Missing,
            ),
        }),
        Err(error) => json!({
            "ok": false,
            "provider": chatgpt_provider,
            "error": error.to_string(),
        }),
    };

    let mut xai_auth_check = match xai_credential {
        Ok(Some(credential))
            if gents_inference::auth::credential::token_is_fresh(
                credential.access_token_expires_at,
            ) =>
        {
            json!({
                "ok": true,
                "credential_id": credential.credential_id,
                "provider": credential.provider,
                "expires_at": credential.access_token_expires_at,
            })
        }
        Ok(Some(credential)) => json!({
            "ok": false,
            "credential_id": credential.credential_id,
            "provider": credential.provider,
            "expires_at": credential.access_token_expires_at,
            "guidance": gents_inference::clients::xai_grok::classify_xai_auth_error(
                &node_did,
                xai_provider,
                &gents_inference::auth::credential::OAuthAuthProblem::Expired,
            ),
        }),
        Ok(None) => json!({
            "ok": false,
            "provider": xai_provider,
            "guidance": gents_inference::clients::xai_grok::classify_xai_auth_error(
                &node_did,
                xai_provider,
                &gents_inference::auth::credential::OAuthAuthProblem::Missing,
            ),
        }),
        Err(error) => json!({
            "ok": false,
            "provider": xai_provider,
            "error": error.to_string(),
        }),
    };

    let mut claude_auth_check = match claude_credential {
        Ok(Some(credential))
            if gents_inference::auth::credential::token_is_fresh(
                credential.access_token_expires_at,
            ) =>
        {
            json!({
                "ok": true,
                "credential_id": credential.credential_id,
                "provider": credential.provider,
                "expires_at": credential.access_token_expires_at,
            })
        }
        Ok(Some(credential)) => json!({
            "ok": false,
            "credential_id": credential.credential_id,
            "provider": credential.provider,
            "expires_at": credential.access_token_expires_at,
            "guidance": gents_inference::auth::claude::classify_claude_auth_error(
                &node_did,
                claude_provider,
                &gents_inference::auth::credential::OAuthAuthProblem::Expired,
            ),
        }),
        Ok(None) => json!({
            "ok": false,
            "provider": claude_provider,
            "guidance": gents_inference::auth::claude::classify_claude_auth_error(
                &node_did,
                claude_provider,
                &gents_inference::auth::credential::OAuthAuthProblem::Missing,
            ),
        }),
        Err(error) => json!({
            "ok": false,
            "provider": claude_provider,
            "error": error.to_string(),
        }),
    };

    let mut google_auth_check = match google_credential {
        Ok(Some(credential))
            if gents_inference::auth::credential::token_is_fresh(
                credential.access_token_expires_at,
            ) =>
        {
            json!({
                "ok": true,
                "credential_id": credential.credential_id,
                "provider": credential.provider,
                "expires_at": credential.access_token_expires_at,
            })
        }
        Ok(Some(credential)) => json!({
            "ok": false,
            "credential_id": credential.credential_id,
            "provider": credential.provider,
            "expires_at": credential.access_token_expires_at,
            "guidance": gents_inference::auth::google_refresh::classify_google_auth_error(
                &node_did,
                google_provider,
                &gents_inference::auth::credential::OAuthAuthProblem::Expired,
            ),
        }),
        Ok(None) => json!({
            "ok": false,
            "provider": google_provider,
            "guidance": gents_inference::auth::google_refresh::classify_google_auth_error(
                &node_did,
                google_provider,
                &gents_inference::auth::credential::OAuthAuthProblem::Missing,
            ),
        }),
        Err(error) => json!({
            "ok": false,
            "provider": google_provider,
            "error": error.to_string(),
        }),
    };

    for (check, provider, classify) in [
        (
            &mut chatgpt_auth_check,
            chatgpt_provider,
            gents_inference::auth::credential::classify_chatgpt_auth_error
                as fn(&str, &str, &gents_inference::auth::credential::OAuthAuthProblem) -> String,
        ),
        (
            &mut xai_auth_check,
            xai_provider,
            gents_inference::clients::xai_grok::classify_xai_auth_error,
        ),
        (
            &mut claude_auth_check,
            claude_provider,
            gents_inference::auth::claude::classify_claude_auth_error,
        ),
        (
            &mut google_auth_check,
            google_provider,
            gents_inference::auth::google_refresh::classify_google_auth_error,
        ),
    ] {
        check["accounts"] = match &accounts {
            Ok(accounts) => accounts_json(
                &accounts
                    .iter()
                    .filter(|account| account.provider == provider)
                    .collect::<Vec<_>>(),
                &node_did,
                provider,
                classify,
            ),
            Err(error) => json!({ "error": error.to_string() }),
        };
    }

    let chatgpt_backend_configured = backend_reports.iter().any(|report| {
        report.get("provider_kind").and_then(Value::as_str)
            == Some(gents_inference::backends::provider::BackendProviderKind::ChatGptCodex.as_str())
            && report.get("enabled").and_then(Value::as_bool) == Some(true)
    });
    let chatgpt_auth_ok = !chatgpt_backend_configured
        || chatgpt_auth_check.get("ok").and_then(Value::as_bool) == Some(true);

    let xai_backend_configured = backend_reports.iter().any(|report| {
        report.get("provider_kind").and_then(Value::as_str)
            == Some(gents_inference::backends::provider::BackendProviderKind::XaiGrokOAuth.as_str())
            && report.get("enabled").and_then(Value::as_bool) == Some(true)
    });
    let xai_auth_ok =
        !xai_backend_configured || xai_auth_check.get("ok").and_then(Value::as_bool) == Some(true);

    let claude_backend_configured = backend_reports.iter().any(|report| {
        report.get("provider_kind").and_then(Value::as_str)
            == Some(
                gents_inference::backends::provider::BackendProviderKind::ClaudeCliSubscription
                    .as_str(),
            )
            && report.get("enabled").and_then(Value::as_bool) == Some(true)
    });
    let claude_auth_ok = claude_auth_gate(claude_backend_configured, &claude_auth_check);

    let google_backend_configured = backend_reports.iter().any(|report| {
        report.get("provider_kind").and_then(Value::as_str)
            == Some(
                gents_inference::backends::provider::BackendProviderKind::GoogleAiUltra.as_str(),
            )
            && report.get("enabled").and_then(Value::as_bool) == Some(true)
    });
    let google_auth_ok = claude_auth_gate(google_backend_configured, &google_auth_check);

    let status = if schemas_ok
        && principal_present
        && default_agent_ok
        && tool_ceiling_ok
        && plugin_jobs_ok
        && backends_ok
        && chatgpt_auth_ok
        && xai_auth_ok
        && claude_auth_ok
        && google_auth_ok
        && p2p_ok
        && runtime_node_readiness_ok
        && config_load_error.is_none()
    {
        "ok"
    } else {
        "degraded"
    };

    let mut output = json!({
        "status": status,
        "home": home_dir,
        "node_did": node_did,
        "access_mode": access_mode,
        "graphql": graphql,
        "graphql_reachable": graphql_reachable,
        "runtime": runtime_row,
        "runtime_node_readiness": runtime_node_readiness,
        "p2p": p2p_status,
        "checks": {
            "schemas": schema_checks,
            "config_documents_loadable": {
                "ok": config_load_error.is_none(),
                "error": config_load_error,
            },
            "node_present": principal_present,
            "default_agent": default_agent_check,
            "runtime_node_readiness": runtime_node_readiness_check,
            "tool_ceiling": tool_ceiling_check,
            "plugin_jobs": plugin_jobs_check,
            "chatgpt_auth": chatgpt_auth_check,
            "xai_auth": xai_auth_check,
            "claude_auth": claude_auth_check,
            "google_auth": google_auth_check,
            "backends": backend_reports,
            "p2p": {
                "ok": p2p_ok,
                "transport": p2p_transport,
                "peer_id": p2p_peer_id,
                "connected_peer_count": p2p_connected_peers,
                "error": p2p_error,
            },
        },
        "config_counts": bundle.as_ref().map(|bundle| {
            gents_store::collection::Collection::ALL.into_iter().map(|collection| {
                let count = bundle.docs_for_collection(collection)?.len();
                Ok((collection.to_string(), count))
            }).collect::<Result<std::collections::BTreeMap<_, _>>>()
        }).transpose()?,
    });
    if let Some(map) = output.as_object_mut() {
        let p2p_value = map.get("p2p").cloned().unwrap_or(Value::Null);
        gents_host::p2p_status::flatten_p2p_fields(map, &p2p_value);
    }
    print_json(&output)?;
    Ok(())
}

fn accounts_json(
    accounts: &[&gents_inference::auth::credential::AccountSummary],
    node_did: &str,
    provider: &str,
    classify: fn(&str, &str, &gents_inference::auth::credential::OAuthAuthProblem) -> String,
) -> Value {
    use gents_inference::auth::credential::OAuthAuthProblem;
    accounts
        .iter()
        .map(|account| {
            let problem = if !account.enabled {
                Some(OAuthAuthProblem::WrongMode {
                    found_mode: "disabled".into(),
                })
            } else if !gents_inference::auth::credential::token_is_fresh(
                account.access_token_expires_at,
            ) {
                Some(OAuthAuthProblem::Expired)
            } else {
                None
            };
            json!({
                "label": account.label,
                "ok": problem.is_none(),
                "expires_at": account.access_token_expires_at,
                "guidance": problem.map(|problem| classify(node_did, provider, &problem)),
            })
        })
        .collect()
}

fn claude_auth_gate(backend_configured: bool, check: &Value) -> bool {
    !backend_configured || check.get("credential_id").is_some()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{accounts_json, claude_auth_gate, reason_next_step};
    use gents_inference::auth::credential::AccountSummary;
    use gents_protocol::node_readiness::AgentReadinessUnavailableReason;

    /// Every reason a diagnose entry states has a step an operator can take; the
    /// reader cause names the grant, against this node's home.
    #[test]
    fn the_reader_cause_gives_a_next_step_with_the_grant_on_this_home() {
        let home = std::path::Path::new("/Users/someone/.gents-one");
        let step = reason_next_step(
            AgentReadinessUnavailableReason::WorkspaceRootReaderMissing,
            home,
        )
        .expect("the reader cause names a step");
        assert!(
            step.contains("workspace-root list --home /Users/someone/.gents-one"),
            "{step}"
        );
        assert!(step.contains("grant-reader --path"), "{step}");
        assert!(
            step.contains("--home /Users/someone/.gents-one"),
            "both calls name this node's home: {step}"
        );
        assert_eq!(
            reason_next_step(
                AgentReadinessUnavailableReason::ToolSurfaceUnavailable,
                home,
            )
            .as_deref(),
            Some("Check installed plugins and Tools configuration on the node.")
        );
        assert_eq!(
            AgentReadinessUnavailableReason::ALL
                .into_iter()
                .filter(|reason| matches!(
                    reason,
                    AgentReadinessUnavailableReason::WorkspaceRootReaderMissing
                        | AgentReadinessUnavailableReason::ToolSurfaceUnavailable
                ))
                .count(),
            2,
            "exactly the two causes with a single call of their own"
        );
    }

    fn account(label: &str, enabled: bool, expires_in_minutes: i64) -> AccountSummary {
        AccountSummary {
            credential_id: format!("claude-subscription:did:key:z6MkT:{label}"),
            provider: "claude-subscription".into(),
            account_ref: Some(label.into()),
            label: label.into(),
            identity: Some("identity-private".into()),
            plan: None,
            enabled,
            default: false,
            access_token_expires_at: chrono::Utc::now()
                + chrono::Duration::minutes(expires_in_minutes),
            connected_at: None,
        }
    }

    fn claude_accounts(accounts: &[AccountSummary]) -> serde_json::Value {
        accounts_json(
            &accounts.iter().collect::<Vec<_>>(),
            "did:key:z6MkT",
            "claude-subscription",
            gents_inference::auth::claude::classify_claude_auth_error,
        )
    }

    #[test]
    fn each_account_reports_its_own_state() {
        let accounts = [
            account("Claude", true, 60),
            account("Work", false, 60),
            account("Claude 3", true, -1),
        ];
        let json = claude_accounts(&accounts);
        let entries = json.as_array().expect("an array");
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0]["label"], "Claude");
        assert_eq!(entries[0]["ok"], true);
        assert_eq!(entries[1]["label"], "Work");
        assert_eq!(entries[1]["ok"], false);
        assert!(entries[1]["guidance"]
            .as_str()
            .unwrap()
            .contains("accounts login claude"));
        assert_eq!(entries[2]["ok"], false);
        assert!(entries[2]["guidance"].as_str().unwrap().contains("expired"));
        assert!(entries
            .iter()
            .all(|entry| entry.get("expires_at").is_some()));
        let text = json.to_string();
        assert!(
            !text.contains("identity-private") && !text.contains("SECRET"),
            "{text}"
        );
    }

    #[test]
    fn a_stale_standby_never_degrades_status() {
        let mut check = json!({"ok": true, "credential_id": "claude-subscription:did:key:z6MkT"});
        check["accounts"] =
            claude_accounts(&[account("Claude", true, 60), account("Old", true, -1)]);
        assert!(claude_auth_gate(true, &check));
        assert_eq!(check["ok"], true);
    }

    #[test]
    fn claude_auth_degrades_status_only_when_no_credential_can_be_read() {
        let fresh = json!({"ok": true, "credential_id": "claude-subscription:did:key:z6MkT"});
        let stale = json!({
            "ok": false,
            "credential_id": "claude-subscription:did:key:z6MkT",
            "guidance": "expired or revoked",
        });
        let missing = json!({"ok": false, "guidance": "run gents accounts login claude"});
        let read_error = json!({"ok": false, "error": "querying OAuthCredential returned errors"});
        assert!(claude_auth_gate(true, &fresh));
        assert!(
            claude_auth_gate(true, &stale),
            "staleness alone must not degrade: the next request refreshes"
        );
        assert!(!claude_auth_gate(true, &missing));
        assert!(!claude_auth_gate(true, &read_error));
        assert!(
            claude_auth_gate(false, &missing),
            "no enabled Claude backend: the check is not folded in"
        );
    }
}
