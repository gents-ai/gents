use anyhow::Result;
use gents_host::p2p_status::fetch_connected_peer_ids;
use gents_protocol::operations::p2p::NetworkPeer;
use gents_service::enrollment_admin::load_enrollment_members;
use gents_service::home_state::{resolve_graphql_endpoint, resolve_home_dir};
use serde_json::json;

use super::{print_table, yes_no};
use crate::cli::args::P2pNetworkListArgs;
use crate::cli::output_format::TableJsonOutputFormat;
use crate::print_json;

pub(super) async fn p2p_network_list(args: P2pNetworkListArgs) -> Result<()> {
    let home = resolve_home_dir(args.home.as_deref());
    let graphql = resolve_graphql_endpoint(args.graphql.as_deref(), args.home.as_deref()).await?;
    let members = load_enrollment_members(&home, graphql.url()).await?;
    let connected = fetch_connected_peer_ids(&graphql).await?;
    let peers = gents_p2p::operations::peers::network_peers(&members.members, &connected);
    match args.output {
        TableJsonOutputFormat::Json => print_json(&json!({
            "status": "ok",
            "home": home,
            "peers": peers,
            "count": peers.len(),
        })),
        TableJsonOutputFormat::Table => print_table(
            ["PEER", "DID", "NAME", "NETWORK", "ONLINE", "ADMITTED"],
            &peers.iter().map(network_row).collect::<Vec<_>>(),
        ),
    }
}

fn network_row(peer: &NetworkPeer) -> [String; 6] {
    [
        peer.peer_id.clone(),
        peer.node_did.clone(),
        peer.display_name.clone().unwrap_or_else(|| "-".to_string()),
        peer.network_id.clone(),
        yes_no(peer.online),
        yes_no(peer.admitted),
    ]
}
