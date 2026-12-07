use anyhow::{Context, Result};
use gents_protocol::enrollment::EnrollmentOperatorAction;
use gents_service::enrollment_admin::{
    approve_verified_client, decide_verified_client, grant_verified_client,
    load_pending_enrollments,
};
use gents_service::home_state::{resolve_graphql_endpoint, resolve_home_dir};

use crate::cli::args::{
    DeviceGroupMemberArgs, P2pAccessArgs, P2pEnrollmentDecisionArgs, P2pEnrollmentGrantArgs,
};
use crate::print_json;

pub(super) async fn decide_enrollment(
    args: P2pEnrollmentDecisionArgs,
    action: EnrollmentOperatorAction,
) -> Result<()> {
    let request_id = args.request_id.trim();
    anyhow::ensure!(!request_id.is_empty(), "request_id must not be empty");
    let home = resolve_home_dir(args.home.as_deref());
    let graphql = resolve_graphql_endpoint(args.graphql.as_deref(), args.home.as_deref()).await?;
    let body = if action == EnrollmentOperatorAction::Approve {
        approve_verified_client(&home, graphql, request_id, args.lease_seconds, None)
            .await?
            .with_context(|| {
                format!("enrollment request {request_id} is not pending; nothing was granted or approved")
            })?
    } else {
        decide_verified_client(&home, graphql, request_id, action).await?
    };
    print_json(&body)
}

/// Pending enrollment discovery uses a bounded wait on the live runtime.
pub(super) async fn pending_enrollments(args: P2pAccessArgs) -> Result<()> {
    let home = resolve_home_dir(args.home.as_deref());
    let graphql = resolve_graphql_endpoint(args.graphql.as_deref(), args.home.as_deref()).await?;
    let body = load_pending_enrollments(&home, graphql.url()).await?;
    print_json(&body)
}

/// This explicit grant is separate from route admission. Its receipt commits
/// before any tuple is issued, so revoking the enrollment withdraws exactly
/// what it derived (Lean `Identity.EnrollmentGrant`); a failed grant is
/// finished by retrying it.
pub(super) async fn grant_pending_client(args: P2pEnrollmentGrantArgs) -> Result<()> {
    let endpoint = resolve_graphql_endpoint(args.graphql.as_deref(), args.home.as_deref()).await?;
    let home = resolve_home_dir(args.home.as_deref());
    let result = grant_verified_client(&home, endpoint, &args.request_id, None)
        .await?
        .context("expected one verified pending enrollment")?;
    print_json(&result)
}

pub(super) async fn device_membership(args: DeviceGroupMemberArgs, admit: bool) -> Result<()> {
    use gents_protocol::schemas::ACCOUNT_DEVICE_GROUP_NAME;
    use gents_store::config_client::ConfigAccess;

    if let Some(join) = args.vera_join.as_deref() {
        #[cfg(feature = "vera")]
        return vera_device_membership(&args, admit, join).await;
        #[cfg(not(feature = "vera"))]
        {
            let _ = join;
            anyhow::bail!("this build does not support embedded Vera pairing");
        }
    }

    let endpoint = resolve_graphql_endpoint(None, args.home.as_deref()).await?;
    let owner = ConfigAccess::Graphql(endpoint);
    if owner.home_policy_ids().await?
        == gents_protocol::schemas::HomePolicyIds::embedded_vera_transport_v2()
    {
        let node = owner
            .set_shared_device_membership(&args.group, &args.device, admit)
            .await?;
        let mut result = serde_json::json!({
            "group": args.group, "device": args.device.as_str(), "member": admit,
            "publisher_node_id": node,
        });
        if admit {
            result["node_registration"] = owner
                .device_registration_evidence(&args.device, &node)
                .await?;
        }
        return print_json(&result);
    }
    if admit {
        owner
            .add_actor_relationship(
                ACCOUNT_DEVICE_GROUP_NAME,
                &args.group,
                "member",
                &args.device,
            )
            .await?;
    } else {
        owner
            .delete_actor_relationship(
                ACCOUNT_DEVICE_GROUP_NAME,
                &args.group,
                "member",
                &args.device,
            )
            .await?;
    }
    print_json(&serde_json::json!({
        "group": args.group,
        "device": args.device.as_str(),
        "member": admit,
    }))
}

#[cfg(feature = "vera")]
pub(crate) async fn vera_pairing_identities(
    home: &std::path::Path,
) -> Result<(
    std::sync::Arc<dyn gents_store::identity::NodeIdentity>,
    gents_store::config_client::ClientSigningCapability,
)> {
    use gents_service::home_state::{client_identity_for, load_initialized_home_identity};
    use gents_store::config_client::ClientSigningCapability;
    let stored = gents_store::local::home::read_init_config(home)?
        .context("the Vera host home is not initialized")?;
    let node = load_initialized_home_identity(home, &stored)?;
    let account = client_identity_for(home).await?;
    Ok((
        node,
        ClientSigningCapability::from_ed25519_key(account.private_key_bytes())?,
    ))
}

#[cfg(feature = "vera")]
pub(super) async fn vera_anchor(home: Option<&std::path::Path>) -> Result<()> {
    use gents_store::local::document_acp::live_pairing::LivePairingHost;
    let home = resolve_home_dir(home);
    let (node, account) = vera_pairing_identities(&home).await?;
    let host =
        LivePairingHost::for_home(&crate::default_data_dir(&home), node.as_ref(), &account).await?;
    print_json(&serde_json::to_value(host.anchor())?)
}

#[cfg(feature = "vera")]
async fn vera_device_membership(
    args: &DeviceGroupMemberArgs,
    admit: bool,
    join: &std::path::Path,
) -> Result<()> {
    use gents_store::config_client::ConfigAccess;
    use gents_store::local::document_acp::live_pairing::{
        DeviceTransportEnrollment, LivePairingHost, VeraJoinRequest, VeraJoinRoute,
    };

    let home = resolve_home_dir(args.home.as_deref());
    let (node, account) = vera_pairing_identities(&home).await?;
    let host =
        LivePairingHost::for_home(&crate::default_data_dir(&home), node.as_ref(), &account).await?;
    anyhow::ensure!(
        args.group == host.group(),
        "the requested group belongs to another home"
    );
    let request: VeraJoinRequest = serde_json::from_slice(&tokio::fs::read(join).await?)?;
    anyhow::ensure!(
        request.node == args.device,
        "the signed join request names a different Node"
    );

    if admit && args.vera_enrollment.is_none() {
        return print_json(&serde_json::to_value(host.challenge(&request).await?)?);
    }

    let endpoint = resolve_graphql_endpoint(None, args.home.as_deref()).await?;
    let owner = ConfigAccess::Graphql(endpoint);
    let backup = if admit {
        let path = args
            .vera_enrollment
            .as_ref()
            .context("missing Vera enrollment proof")?;
        let proof = DeviceTransportEnrollment::decode(&tokio::fs::read(path).await?)?;
        let route = VeraJoinRoute {
            active: args
                .vera_active
                .context("--vera-active is required to issue a backup admission")?,
            listen: args
                .vera_listen
                .unwrap_or_else(|| std::net::SocketAddr::from(([127, 0, 0, 1], 0))),
            active_rpc: args
                .vera_rpc
                .clone()
                .context("--vera-rpc is required to issue a backup admission")?,
        };
        Some(host.issue(&request, &proof, route).await?)
    } else {
        host.remove(&request).await?;
        None
    };
    let node = owner
        .set_shared_device_membership(&args.group, &args.device, admit)
        .await?;
    let mut result = serde_json::json!({
        "group": args.group,
        "device": args.device.as_str(),
        "member": admit,
        "publisher_node_id": node,
    });
    if let Some(backup) = backup {
        result["node_registration"] = owner
            .device_registration_evidence(&args.device, &node)
            .await?;
        result["embedded_backup"] = serde_json::to_value(backup)?;
    }
    print_json(&result)
}
