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

use std::io::Write as _;

use anyhow::{Context as _, Result};
use gents_host::p2p_status::p2p_http_client;
use serde_json::{json, Value};

use crate::cli::args::{
    P2pAdminCommand, P2pCommand, P2pEnrollmentCommand, P2pNetworkCommand, P2pPairingsCommand,
    P2pReplicatorsCommand,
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
            P2pEnrollmentCommand::Approve(args) => enrollment_admin::approve_enrollment(args).await,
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
            P2pNetworkCommand::List(args) => network::p2p_network_list(args).await,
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

fn yes_no(value: bool) -> String {
    if value { "yes" } else { "no" }.to_string()
}

fn print_table<const N: usize>(headers: [&str; N], rows: &[[String; N]]) -> Result<()> {
    let headers = headers.map(str::to_owned);
    let mut widths = headers.each_ref().map(String::len);
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.len());
        }
    }
    let rule = widths.map(|width| "-".repeat(width));
    let mut stdout = std::io::stdout();
    for row in [&headers, &rule].into_iter().chain(rows) {
        let line = row
            .iter()
            .zip(widths)
            .map(|(cell, width)| format!("{cell:<width$}"))
            .collect::<Vec<_>>()
            .join("  ");
        writeln!(stdout, "{line}").context("writing p2p table row")?;
    }
    stdout.flush().context("flushing p2p table")
}
