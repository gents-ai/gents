use anyhow::{Context, Result};
use gents_protocol::serve_lifecycle::ObservedServeLifecycle;
use gents_session::plugin_approval::workspace::{Support, CONTRACT_VERSION, STATUS_SUPPORT_FIELD};
use serde_json::Value;

use gents_protocol::runtime_connection::RuntimeConnection;

use super::{http::peer_status, serving_runtime};

/// Capabilities belong to the process serving the saved peer, not the client
/// binary. Matching the node and lifecycle prevents a stale home or a different
/// service on the same port from supplying permission settings.
pub async fn workspace_permission_support(record: &RuntimeConnection) -> Result<Option<Support>> {
    let Some(status) = peer_status(record).await? else {
        return Ok(None);
    };
    decode(&status, &record.node_did)
}

fn decode(status: &Value, expected_did: &str) -> Result<Option<Support>> {
    match serving_runtime(status, expected_did)? {
        ObservedServeLifecycle::Ready => {}
        ObservedServeLifecycle::Starting => anyhow::bail!("The runtime is still starting."),
        ObservedServeLifecycle::Outdated { .. } => return Ok(None),
    }
    let Some(support) = status
        .get(STATUS_SUPPORT_FIELD)
        .filter(|value| !value.is_null())
    else {
        return Ok(None);
    };
    if support
        .get("contractVersion")
        .and_then(Value::as_u64)
        .is_some_and(|version| version != u64::from(CONTRACT_VERSION))
    {
        return Ok(None);
    }
    let support: Support = serde_json::from_value(support.clone())
        .context("The runtime returned invalid workspace permission capabilities.")?;
    Ok(Some(support))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn permission_capabilities_require_the_selected_ready_runtime() {
        let node = "did:key:selected";
        let mut status = json!({
            "node_did": node, "lifecycle": "ready",
            "workspace_permissions": {"contractVersion": CONTRACT_VERSION, "workspaceSandbox": false}
        });
        let support = decode(&status, node).unwrap().unwrap();
        assert!(!support.workspace_sandbox);
        assert_eq!(support.contract_version, CONTRACT_VERSION);
        assert!(decode(&status, "did:key:other").is_err());
        status["lifecycle"] = json!("starting");
        assert!(decode(&status, node).is_err());
        status["lifecycle"] = json!("ready");
        status[STATUS_SUPPORT_FIELD]["contractVersion"] = json!(CONTRACT_VERSION + 1);
        assert!(decode(&status, node).unwrap().is_none());
        status[STATUS_SUPPORT_FIELD]["futureCapability"] = json!(true);
        assert!(decode(&status, node).unwrap().is_none());
        status[STATUS_SUPPORT_FIELD] = json!({"workspaceSandbox": true});
        assert!(decode(&status, node).is_err());
        status.as_object_mut().unwrap().remove(STATUS_SUPPORT_FIELD);
        assert!(decode(&status, node).unwrap().is_none());
        status[STATUS_SUPPORT_FIELD] = Value::Null;
        assert!(decode(&status, node).unwrap().is_none());
        status.as_object_mut().unwrap().remove("lifecycle");
        assert!(decode(&status, node).unwrap().is_none());
    }

    #[nuclei::test]
    async fn permission_capabilities_are_read_from_the_saved_peer_without_credentials() {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = seen.clone();
        let router = axum::Router::new().route(
            "/status",
            axum::routing::get(move |headers: axum::http::HeaderMap, body: axum::body::Bytes| {
                captured.lock().unwrap().push((headers, body));
                async {
                    axum::Json(json!({
                        "node_did": "did:key:remote", "lifecycle": "ready",
                        "workspace_permissions": {"contractVersion": CONTRACT_VERSION, "workspaceSandbox": false}
                    }))
                }
            }),
        );
        let (addr, _server) = gents_store::test_support::spawn_test_router(router).await;
        let mut record = gents_protocol::runtime_connection::RuntimeConnection {
            label: ("Remote").to_string(),
            node_did: ("did:key:remote").to_string(),
            graphql: String::new(),
            local_node_home: None,
            access_request: None,
            access_state: None,
        };
        record.graphql = format!("http://{addr}/api/v0/graphql");
        assert!(
            !workspace_permission_support(&record)
                .await
                .unwrap()
                .unwrap()
                .workspace_sandbox
        );
        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(!requests[0].0.contains_key("authorization"));
        assert!(requests[0].1.is_empty());
    }
}
