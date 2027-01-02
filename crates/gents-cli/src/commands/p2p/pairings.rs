use anyhow::Result;
use chrono::Utc;
use gents_host::p2p_status::{fetch_connected_peer_ids, fetch_peer_replications};
use gents_protocol::enrollment::AuthorizationLeaseState;
use gents_protocol::operations::p2p::{Pairing, PairingLease};
use gents_service::enrollment_admin::load_enrollment_members;
use gents_service::home_state::{resolve_graphql_endpoint, resolve_home_dir};
use serde_json::json;

use super::{print_table, yes_no};
use crate::cli::args::P2pPairingsListArgs;
use crate::cli::output_format::TableJsonOutputFormat;
use crate::print_json;

pub(super) async fn p2p_pairings_list(args: P2pPairingsListArgs) -> Result<()> {
    let home = resolve_home_dir(args.home.as_deref());
    let graphql = resolve_graphql_endpoint(args.graphql.as_deref(), args.home.as_deref()).await?;
    let members = load_enrollment_members(&home, graphql.url()).await?;
    let connected = fetch_connected_peer_ids(&graphql).await?;
    let replications = fetch_peer_replications(&graphql).await?;
    let pairings =
        gents_p2p::operations::peers::pairings(&members, &connected, &replications, Utc::now());
    if let Some(warning) = renewal_warning(&pairings) {
        eprintln!("{warning}");
    }
    match args.output {
        TableJsonOutputFormat::Json => print_json(&json!({
            "status": "ok",
            "home": home,
            "pairings": pairings,
            "count": pairings.len(),
        })),
        TableJsonOutputFormat::Table => print_table(
            [
                "PEER",
                "DID",
                "PROFILE",
                "COLLECTIONS",
                "ADMITTED",
                "CONNECTED",
                "REPLICATING",
                "LEASE",
            ],
            &pairings.iter().map(pairing_row).collect::<Vec<_>>(),
        ),
    }
}

/// One stderr line naming every enrolled peer whose lease is inside the
/// renewal window or already gone, with the renewal procedure.
fn renewal_warning(rows: &[Pairing]) -> Option<String> {
    let due = rows
        .iter()
        .filter_map(|row| {
            let lease = &row.authorization_lease;
            lease.needs_renewal().then(|| {
                format!(
                    "{} ({}, {}d left, expires {})",
                    row.peer_id,
                    serde_json::to_value(lease.state)
                        .ok()
                        .and_then(|state| state.as_str().map(str::to_owned))
                        .unwrap_or_default(),
                    lease.remaining_days,
                    row.authorization_expires_at,
                )
            })
        })
        .collect::<Vec<_>>();
    (!due.is_empty()).then(|| {
        format!(
            "warning: {} enrollment authorization(s) need renewal: {}. Renew by re-enrolling each peer: \
             this node's p2p enrollment offer, the peer's enrollment request, then \
             `gents runtime p2p enrollment approve <request-id> --level <level>` here; the new generation supersedes the old one.",
            due.len(),
            due.join("; "),
        )
    })
}

fn pairing_row(pairing: &Pairing) -> [String; 8] {
    [
        pairing.peer_id.clone(),
        pairing.peer_did.clone(),
        pairing.profile.clone(),
        if pairing.collections.is_empty() {
            "-".to_string()
        } else {
            pairing.collections.join(",")
        },
        yes_no(pairing.admitted),
        yes_no(pairing.connected),
        yes_no(pairing.replicating),
        lease_cell(&pairing.authorization_lease),
    ]
}

fn lease_cell(lease: &PairingLease) -> String {
    match lease.state {
        AuthorizationLeaseState::Current => format!("{}d", lease.remaining_days),
        AuthorizationLeaseState::RenewalDue => format!("{}d renew", lease.remaining_days),
        AuthorizationLeaseState::Expired => "expired".to_string(),
        AuthorizationLeaseState::Invalid => "invalid".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairing(
        peer_id: &str,
        state: AuthorizationLeaseState,
        remaining_days: i64,
        expires_at: &str,
    ) -> Pairing {
        Pairing {
            peer_id: peer_id.to_owned(),
            peer_did: format!("did:key:{peer_id}"),
            network_id: "network".to_owned(),
            profile: "client".to_owned(),
            collections: Vec::new(),
            authorization_sequence: 1,
            authorization_expires_at: expires_at.to_owned(),
            authorization_lease: PairingLease {
                state,
                remaining_days,
            },
            admitted: false,
            connected: false,
            replicating: false,
        }
    }

    #[test]
    fn leases_inside_the_renewal_window_are_named_with_the_renewal_procedure() {
        let pairings = [
            pairing(
                "peer-current",
                AuthorizationLeaseState::Current,
                7,
                "2026-11-29T19:07:47Z",
            ),
            pairing(
                "peer-due",
                AuthorizationLeaseState::RenewalDue,
                6,
                "2026-11-28T22:19:13Z",
            ),
            pairing(
                "peer-expired",
                AuthorizationLeaseState::Expired,
                0,
                "2026-11-20T00:00:00Z",
            ),
        ];
        let leases = pairings
            .iter()
            .map(|pairing| lease_cell(&pairing.authorization_lease))
            .collect::<Vec<_>>();
        assert_eq!(leases, ["7d", "6d renew", "expired"]);

        let warning = renewal_warning(&pairings).expect("renewal warning");
        assert!(warning.contains("2 enrollment authorization(s) need renewal"));
        assert!(warning.contains("peer-due (renewal_due, 6d left, expires 2026-11-28T22:19:13Z)"));
        assert!(warning.contains("peer-expired (expired"));
        assert!(!warning.contains("peer-current"));
        assert!(
            warning.contains("`gents runtime p2p enrollment approve <request-id> --level <level>`")
        );
        assert!(renewal_warning(&pairings[..1]).is_none());
    }
}
