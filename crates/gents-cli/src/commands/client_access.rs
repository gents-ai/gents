use anyhow::{Context, Result};
use gents_protocol::client_access::{ClientAccessDecision, ClientAccessReceipt};
use gents_store::config_client::{ConfigAccess, GraphqlEndpoint};
use gents_store::identity::client_access::list_requests;
use serde_json::json;

use super::shell::sharing::{execute_plan, plan_for_device, state_name};
use crate::cli::args::{
    ClientAccessCommand, ClientAccessDecideArgs, ClientAccessListArgs, ManifestNodeDidBindingArg,
};
use crate::cli::output_format::OutputFormat;
use crate::{close_offline_access, print_json, resolve_config_access};

pub(crate) async fn dispatch(command: ClientAccessCommand) -> Result<()> {
    match command {
        ClientAccessCommand::List(args) => list(args).await,
        ClientAccessCommand::Approve(args) => decide(args, ClientAccessDecision::Approve).await,
        ClientAccessCommand::Deny(args) => decide(args, ClientAccessDecision::Reject).await,
        ClientAccessCommand::Revoke(args) => decide(args, ClientAccessDecision::Revoke).await,
    }
}

fn render_table(requests: &[ClientAccessReceipt]) -> String {
    let headers = ["REQUEST_ID", "CLIENT_DID", "STATE"];
    let rows: Vec<[&str; 3]> = requests
        .iter()
        .map(|row| {
            [
                row.request_id.as_str(),
                row.client_did.as_str(),
                state_name(row.state),
            ]
        })
        .collect();
    let mut widths = headers.map(str::len);
    for row in &rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let line = |cells: [&str; 3]| {
        let formatted = cells
            .iter()
            .zip(widths)
            .map(|(cell, width)| format!("{cell:<width$}"))
            .collect::<Vec<_>>()
            .join("  ");
        format!("{}\n", formatted.trim_end())
    };
    let separators = widths.map(|width| "-".repeat(width));
    let mut out = line(headers);
    out.push_str(&line([
        separators[0].as_str(),
        separators[1].as_str(),
        separators[2].as_str(),
    ]));
    for row in rows {
        out.push_str(&line(row));
    }
    out
}

fn live_binding_if_remote(
    node_did: Option<&str>,
    graphql: Option<&str>,
) -> Option<ManifestNodeDidBindingArg> {
    (node_did.is_none() && graphql.is_some()).then_some(ManifestNodeDidBindingArg::Live)
}

async fn list(args: ClientAccessListArgs) -> Result<()> {
    let output = args.output.ensure_supported(
        "runtime client-access list",
        &[OutputFormat::Table, OutputFormat::Json],
    )?;
    let (access, _) = resolve_config_access(args.home.as_deref(), args.graphql.as_deref())
        .await
        .context("resolving access for runtime client-access list")?;
    let result = async {
        let node_did = crate::commands::config::binding::resolve_target_node_did(
            args.node_did.as_deref(),
            live_binding_if_remote(args.node_did.as_deref(), args.graphql.as_deref()),
            args.home.as_deref(),
            args.graphql.as_deref(),
            Some(&access),
        )
        .await?;
        let requests = list_requests(&access, &node_did).await?;
        Ok::<_, anyhow::Error>((node_did, requests))
    }
    .await;
    close_offline_access(access).await;
    let (node_did, requests) = result?;

    match output {
        OutputFormat::Json => print_json(&json!({
            "node_did": node_did,
            "count": requests.len(),
            "requests": requests,
        })),
        OutputFormat::Table => {
            print!("{}", render_table(&requests));
            Ok(())
        }
        _ => unreachable!("ensure_supported restricts client-access list output formats"),
    }
}

fn resolve_device_plan(
    requests: &[ClientAccessReceipt],
    target: &str,
    decision: ClientAccessDecision,
) -> Result<(String, Vec<(String, ClientAccessDecision)>)> {
    let target = target.trim();
    anyhow::ensure!(
        !target.is_empty(),
        "request ID or client DID must not be empty"
    );
    let mut by_request_devices: Vec<&str> = requests
        .iter()
        .filter(|row| row.request_id == target)
        .map(|row| row.client_did.as_str())
        .collect();
    by_request_devices.sort_unstable();
    by_request_devices.dedup();
    let matches_device = requests.iter().any(|row| row.client_did == target);
    let device_did = match (by_request_devices.as_slice(), matches_device) {
        ([single], false) => (*single).to_owned(),
        ([single], true) if *single == target => target.to_owned(),
        ([_, ..], _) => anyhow::bail!(
            "target {target:?} is ambiguous across multiple client devices; pass the client DID from `gents runtime client-access list`"
        ),
        ([], true) => target.to_owned(),
        ([], false) => anyhow::bail!(
            "no client access request found for {target:?}; run `gents runtime client-access list`"
        ),
    };
    let plan = plan_for_device(requests, &device_did, decision);
    anyhow::ensure!(
        !plan.is_empty(),
        "client {device_did} has no matching requests for this action; run `gents runtime client-access list`"
    );
    Ok((device_did, plan))
}

async fn apply_decision(
    endpoint: &GraphqlEndpoint,
    access: &ConfigAccess,
    node_did: &str,
    target: &str,
    decision: ClientAccessDecision,
) -> Result<(String, Vec<ClientAccessReceipt>)> {
    let requests = list_requests(access, node_did).await?;
    let (device_did, plan) = resolve_device_plan(&requests, target, decision)?;
    let receipts = execute_plan(endpoint, node_did, plan).await?;
    Ok((device_did, receipts))
}

async fn decide(args: ClientAccessDecideArgs, decision: ClientAccessDecision) -> Result<()> {
    let verb = match decision {
        ClientAccessDecision::Approve => "approve",
        ClientAccessDecision::Reject => "deny",
        ClientAccessDecision::Revoke => "revoke",
    };
    let output = args.output.ensure_supported(
        &format!("runtime client-access {verb}"),
        &[OutputFormat::Json, OutputFormat::Text],
    )?;
    let endpoint = gents_service::home_state::resolve_graphql_endpoint(
        args.graphql.as_deref(),
        args.home.as_deref(),
    )
    .await
    .with_context(|| format!("resolving live runtime for runtime client-access {verb}"))?;
    let access = ConfigAccess::Graphql(endpoint.clone());
    let node_did = crate::commands::config::binding::resolve_target_node_did(
        args.node_did.as_deref(),
        live_binding_if_remote(args.node_did.as_deref(), args.graphql.as_deref()),
        args.home.as_deref(),
        args.graphql.as_deref(),
        Some(&access),
    )
    .await?;
    let (client_did, receipts) =
        apply_decision(&endpoint, &access, &node_did, &args.target, decision).await?;
    match output {
        OutputFormat::Json => print_json(&json!({
            "node_did": node_did,
            "client_did": client_did,
            "count": receipts.len(),
            "receipts": receipts,
        })),
        OutputFormat::Text => {
            for receipt in &receipts {
                println!(
                    "{} {} {}",
                    receipt.request_id,
                    receipt.client_did,
                    state_name(receipt.state)
                );
            }
            Ok(())
        }
        _ => unreachable!("ensure_supported restricts client-access decide output formats"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_protocol::client_access::ClientAccessState;

    #[test]
    fn resolve_device_plan_always_runs_device_access_model_and_rejects_ambiguity() {
        let receipts = vec![
            ClientAccessReceipt {
                request_id: "req-1".into(),
                node_did: "did:key:node".into(),
                client_did: "did:key:device-a".into(),
                state: ClientAccessState::Pending,
            },
            ClientAccessReceipt {
                request_id: "req-2".into(),
                node_did: "did:key:node".into(),
                client_did: "did:key:device-a".into(),
                state: ClientAccessState::Pending,
            },
        ];
        assert_eq!(
            resolve_device_plan(&receipts, "req-2", ClientAccessDecision::Approve).unwrap(),
            (
                "did:key:device-a".to_owned(),
                vec![
                    ("req-1".to_owned(), ClientAccessDecision::Approve),
                    ("req-2".to_owned(), ClientAccessDecision::Reject),
                ],
            )
        );
        assert_eq!(
            resolve_device_plan(&receipts, "did:key:device-a", ClientAccessDecision::Approve)
                .unwrap(),
            (
                "did:key:device-a".to_owned(),
                vec![
                    ("req-1".to_owned(), ClientAccessDecision::Approve),
                    ("req-2".to_owned(), ClientAccessDecision::Reject),
                ],
            )
        );
        let ambiguous = vec![
            ClientAccessReceipt {
                request_id: "did:key:device-b".into(),
                node_did: "did:key:node".into(),
                client_did: "did:key:device-a".into(),
                state: ClientAccessState::Pending,
            },
            ClientAccessReceipt {
                request_id: "req-other".into(),
                node_did: "did:key:node".into(),
                client_did: "did:key:device-b".into(),
                state: ClientAccessState::Pending,
            },
        ];
        let error = resolve_device_plan(
            &ambiguous,
            "did:key:device-b",
            ClientAccessDecision::Approve,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("ambiguous"), "{error}");

        let missing = resolve_device_plan(&receipts, "req-missing", ClientAccessDecision::Approve)
            .unwrap_err()
            .to_string();
        assert!(
            missing.contains("gents runtime client-access list"),
            "{missing}"
        );
    }

    #[nuclei::test(threads = 4)]
    async fn client_access_cli_owner_lists_approves_revokes_and_denies() {
        use gents_store::identity::NodeIdentity;

        let user = std::sync::Arc::new(gents_host::test_support::cli_user().await.clone());
        let runtime =
            gents::client_test_support::ServedRuntimeHome::start_unpublished_for(user).await;
        runtime.publish_node(serde_json::json!({})).await;
        let bare = tempfile::tempdir().unwrap();
        let endpoint = gents_service::home_state::remote_graphql_endpoint(
            bare.path(),
            runtime.node_did(),
            runtime.graphql(),
        )
        .await
        .unwrap();
        let access = ConfigAccess::Graphql(endpoint.clone());

        let ask = |label: &'static str| {
            let node_did = runtime.node_did().to_owned();
            let graphql = runtime.graphql().to_owned();
            async move {
                let dir = tempfile::tempdir().unwrap();
                let key = dir.path().join("device.key");
                let device = nuclei::task::spawn_blocking(move || {
                    gents_store::identity::KeyIdentity::load_or_create(key, None).unwrap()
                })
                .await;
                let capability = device.client_signing_capability().unwrap();
                let endpoints =
                    gents_store::config_client::runtime_endpoints::RuntimeEndpoints::new(
                        capability,
                    );
                let client_ep = endpoints.endpoint(&node_did, &graphql).unwrap();
                let request_id = uuid::Uuid::new_v4().to_string();
                let request = client_ep
                    .prepare_runtime_access_request(&node_did, request_id.clone(), label.to_owned())
                    .await
                    .unwrap();
                client_ep.request_runtime_access(&request).await.unwrap();
                (request_id, device.did().to_owned())
            }
        };

        let (first_id, first_did) = ask("laptop-1").await;
        let listed = list_requests(&access, runtime.node_did()).await.unwrap();
        assert!(
            listed
                .iter()
                .any(|row| row.request_id == first_id && row.state == ClientAccessState::Pending),
            "{listed:?}"
        );
        let table = render_table(&listed);
        assert!(table.contains("REQUEST_ID"), "{table}");
        assert!(table.contains(&first_id), "{table}");

        let (client_did, approved) = apply_decision(
            &endpoint,
            &access,
            runtime.node_did(),
            &first_id,
            ClientAccessDecision::Approve,
        )
        .await
        .unwrap();
        assert_eq!(client_did, first_did);
        assert_eq!(approved.len(), 1);
        assert_eq!(approved[0].state, ClientAccessState::Approved);

        let (_, revoked) = apply_decision(
            &endpoint,
            &access,
            runtime.node_did(),
            &first_did,
            ClientAccessDecision::Revoke,
        )
        .await
        .unwrap();
        assert_eq!(revoked.len(), 1);
        assert_eq!(revoked[0].state, ClientAccessState::Revoked);

        let (second_id, _) = ask("laptop-2").await;
        let (_, denied) = apply_decision(
            &endpoint,
            &access,
            runtime.node_did(),
            &second_id,
            ClientAccessDecision::Reject,
        )
        .await
        .unwrap();
        assert_eq!(denied.len(), 1);
        assert_eq!(denied[0].state, ClientAccessState::Rejected);

        runtime.shutdown().await;
    }
}
