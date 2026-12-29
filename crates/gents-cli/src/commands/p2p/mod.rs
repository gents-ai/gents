mod access;
#[cfg(feature = "vera")]
mod account_recovery;
#[cfg(feature = "vera")]
mod certify_validator;
mod connect;
pub(crate) mod enrollment_admin;
mod network;
pub(crate) mod pairings;
mod replicators;
#[cfg(feature = "vera")]
mod shared_pairing;
mod templates;

use anyhow::Result;
use gents_host::p2p_status::p2p_http_client;
use serde_json::{json, Value};

use crate::cli::args::{
    P2pAdminCommand, P2pCommand, P2pEnrollmentCommand, P2pNetworkCommand, P2pPairingsCommand,
    P2pReplicatorsCommand, P2pTemplatesCommand,
};

pub(crate) async fn dispatch(command: P2pCommand, edge: &edge::Edge) -> Result<()> {
    #[cfg(not(feature = "vera"))]
    let _ = edge;
    match command {
        P2pCommand::Status(args) => access::p2p_status(args).await,
        P2pCommand::Peers(args) => access::p2p_peers(args).await,
        P2pCommand::Diagnose(args) => connect::p2p_diagnose(args).await,
        P2pCommand::Pairings { command } => match command {
            P2pPairingsCommand::List(args) => pairings::p2p_pairings_list(args).await,
            P2pPairingsCommand::ReaderTargets(args) => pairings::pairing_reader_targets(args).await,
            P2pPairingsCommand::GrantReader(args) => pairings::pairing_reader(args, true).await,
            P2pPairingsCommand::RevokeReader(args) => pairings::pairing_reader(args, false).await,
            P2pPairingsCommand::Applications(args) => pairings::application_pairings(args).await,
            P2pPairingsCommand::Remove(args) => pairings::remove_application_pairing(args).await,
        },
        #[cfg(feature = "vera")]
        P2pCommand::RecoverDevice(args) => account_recovery::recover_device(args, edge).await,
        P2pCommand::Enrollment { command } => match command {
            #[cfg(feature = "vera")]
            P2pEnrollmentCommand::PairShared(args) => shared_pairing::pair(args).await,
            #[cfg(feature = "vera")]
            P2pEnrollmentCommand::JoinShared(args) => shared_pairing::join(args, edge).await,
            #[cfg(feature = "vera")]
            P2pEnrollmentCommand::CertifyValidator(args) => certify_validator::run(args).await,
            P2pEnrollmentCommand::AdmitDevice(args) => {
                enrollment_admin::device_membership(args, true).await
            }
            P2pEnrollmentCommand::RemoveDevice(args) => {
                enrollment_admin::device_membership(args, false).await
            }
            P2pEnrollmentCommand::Offer(args) => enrollment_admin::enrollment_offer(args).await,
            P2pEnrollmentCommand::Request(args) => enrollment_admin::enrollment_request(args).await,
            P2pEnrollmentCommand::Pending(args) => {
                enrollment_admin::pending_enrollments(args).await
            }
            P2pEnrollmentCommand::Grant(args) => enrollment_admin::grant_pending_client(args).await,
            P2pEnrollmentCommand::Approve(args) => {
                enrollment_admin::decide_enrollment(
                    args,
                    gents_protocol::enrollment::EnrollmentOperatorAction::Approve,
                )
                .await
            }
            P2pEnrollmentCommand::Deny(args) => {
                enrollment_admin::decide_enrollment(
                    args,
                    gents_protocol::enrollment::EnrollmentOperatorAction::Deny,
                )
                .await
            }
            P2pEnrollmentCommand::Revoke(args) => {
                enrollment_admin::decide_enrollment(
                    args,
                    gents_protocol::enrollment::EnrollmentOperatorAction::Revoke,
                )
                .await
            }
        },
        P2pCommand::Network { command } => match command {
            P2pNetworkCommand::Register(args) => network::p2p_network_register(args).await,
            P2pNetworkCommand::List(args) => network::p2p_network_list(args).await,
            P2pNetworkCommand::Rm(args) => network::p2p_network_rm(args).await,
        },
        P2pCommand::Templates { command } => match command {
            P2pTemplatesCommand::List(args) => templates::p2p_templates_list(args).await,
        },
        P2pCommand::Admin { command } => match command {
            P2pAdminCommand::Connect(args) => connect::p2p_connect(args).await,
            P2pAdminCommand::Replicators { command } => match command {
                P2pReplicatorsCommand::List(args) => replicators::p2p_replicators_list(args).await,
                P2pReplicatorsCommand::Add(args) => replicators::p2p_replicators_add(args).await,
                P2pReplicatorsCommand::Remove(args) => {
                    replicators::p2p_replicators_remove(args).await
                }
            },
        },
    }
}

pub(super) async fn p2p_probe_get(
    graphql: &gents_store::config_client::GraphqlEndpoint,
    url: &str,
) -> Value {
    let response = match p2p_http_client() {
        Ok(client) => {
            gents_host::http_client::endpoint_get_json::<Value>(graphql, &|graphql| {
                graphql.authorize(client.get(url))
            })
            .await
        }
        Err(error) => Err(error),
    };
    match response {
        Ok(value) => json!({
            "ok": true,
            "value": value,
        }),
        Err(error) => json!({
            "ok": false,
            "error": error.to_string(),
        }),
    }
}
