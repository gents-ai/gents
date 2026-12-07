use std::path::PathBuf;

use clap::{Subcommand, ValueEnum};

use crate::cli::output_format::OutputFormat;

#[derive(Subcommand)]
pub(crate) enum P2pCommand {
    #[command(about = "Show live P2P connectivity for the running runtime")]
    Status(P2pAccessArgs),
    #[command(about = "List connected peers for the running runtime")]
    Peers(P2pAccessArgs),
    #[command(about = "Run P2P HTTP endpoint diagnostics")]
    Diagnose(P2pAccessArgs),
    #[command(
        about = "Inspect authenticated enrollment-owned P2P pairings",
        after_help = "\
Pairing documents are authored only by authenticated enrollment. This command \
is observational and cannot grant, replace, or revoke enrollment authority."
    )]
    Pairings {
        #[command(subcommand)]
        command: P2pPairingsCommand,
    },
    #[command(about = "Operate authenticated enrollment authority")]
    Enrollment {
        #[command(subcommand)]
        command: P2pEnrollmentCommand,
    },
    #[command(
        about = "Register into and inspect the peer discovery registry",
        after_help = "\
The peer registry (PeerRegistry collection) is informational discovery metadata. \
It cannot authorize enrollment or materialize P2P routes.\n\
\n\
`p2p network register` — write this node's row (idempotent / upsert).\n\
`p2p network list`     — read all PeerRegistry rows with liveness and pairing annotations.\n\
`p2p network rm`       — deregister this node (delete its PeerRegistry row)."
    )]
    Network {
        #[command(subcommand)]
        command: P2pNetworkCommand,
    },
    #[command(
        about = "Low-level live P2P admin for diagnostics and repair",
        after_help = "\
These commands mutate live P2P state on the running runtime directly. The \
enrollment reconciler does not treat those changes as durable authority. Use \
them only for diagnostics, break-glass repair, \
and one-off document fetches. Authenticated enrollment is the sole route authority."
    )]
    Admin {
        #[command(subcommand)]
        command: P2pAdminCommand,
    },
    #[command(
        about = "Inspect the built-in scope-template catalog",
        after_help = "\
Scope templates are named pairing intents that bundle a fixed collection set, \
a per-collection scoping policy, and a delivery \
mode (push or replicate). Enrollment approvals select the authoritative route scope."
    )]
    Templates {
        #[command(subcommand)]
        command: P2pTemplatesCommand,
    },
}

#[derive(Subcommand)]
pub(crate) enum P2pNetworkCommand {
    #[command(about = "Register this node into the peer discovery registry (idempotent upsert)")]
    Register(P2pNetworkRegisterArgs),
    #[command(about = "List PeerRegistry rows with liveness and pairing annotations")]
    List(P2pNetworkListArgs),
    #[command(
        name = "rm",
        about = "Deregister this node from the peer discovery registry"
    )]
    Rm(P2pAccessArgs),
}

#[derive(Subcommand)]
pub(crate) enum P2pEnrollmentCommand {
    /// Export the running Vera host's deployment anchor for pairing.
    #[cfg(feature = "vera")]
    VeraAnchor {
        #[arg(long)]
        home: Option<PathBuf>,
    },
    /// Stage a new home's local Vera keys and print a signed join request.
    #[cfg(feature = "vera")]
    StageVeraJoin(StageVeraJoinArgs),
    /// Prove possession of the staged key for the active home's challenge.
    #[cfg(feature = "vera")]
    ProveVeraJoin(ProveVeraJoinArgs),
    /// Grant a device membership in the account's Vera transport group.
    AdmitDevice(DeviceGroupMemberArgs),
    /// Withdraw a device's membership in the account's Vera transport group.
    RemoveDevice(DeviceGroupMemberArgs),
    #[command(about = "List fresh pending authenticated enrollment requests")]
    Pending(P2pAccessArgs),
    #[command(about = "Grant a pending client Node administration explicitly")]
    Grant(P2pEnrollmentGrantArgs),
    #[command(about = "Approve a pending request with a bounded lease")]
    Approve(P2pEnrollmentDecisionArgs),
    #[command(about = "Deny a pending request")]
    Deny(P2pEnrollmentDecisionArgs),
    #[command(about = "Revoke the current authorization for a request")]
    Revoke(P2pEnrollmentDecisionArgs),
}

#[cfg(feature = "vera")]
#[derive(clap::Args)]
pub(crate) struct StageVeraJoinArgs {
    /// Vera deployment anchor exported by the active home.
    #[arg(long, value_name = "FILE")]
    pub(crate) vera_anchor: PathBuf,
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    /// Custody for the joining home's store key.
    #[arg(long, value_enum)]
    pub(crate) store_key_custody: Option<gents_host::args::StoreKeyCustodyArg>,
}

#[cfg(feature = "vera")]
#[derive(clap::Args)]
pub(crate) struct ProveVeraJoinArgs {
    /// Challenge returned by the active home's admit-device command.
    #[arg(long, value_name = "FILE")]
    pub(crate) challenge: PathBuf,
    /// Write the binary proof to this file.
    #[arg(long, value_name = "FILE")]
    pub(crate) output: PathBuf,
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
}

#[derive(clap::Args)]
pub(crate) struct DeviceGroupMemberArgs {
    /// Document ID returned in transport_group.group when the host was initialized.
    pub(crate) group: String,
    /// Signing DID of the device being admitted or removed.
    pub(crate) device: identity::Did,
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    /// Signed Vera join request from the device.
    #[arg(long, value_name = "FILE")]
    pub(crate) vera_join: Option<PathBuf>,
    /// Device's signed ML-DSA enrollment for the active admission challenge.
    #[arg(long, requires = "vera_join", value_name = "FILE")]
    pub(crate) vera_enrollment: Option<PathBuf>,
    /// Active Vera peer address reachable from the joining device.
    #[arg(long, requires = "vera_enrollment")]
    pub(crate) vera_active: Option<std::net::SocketAddr>,
    /// Vera consensus listener to configure on the joining device.
    #[arg(long, requires = "vera_enrollment")]
    pub(crate) vera_listen: Option<std::net::SocketAddr>,
    /// The active home's RPC route as reached from the joining device.
    #[arg(long, requires = "vera_enrollment")]
    pub(crate) vera_rpc: Option<String>,
}

#[derive(Debug, clap::Args)]
pub(crate) struct P2pEnrollmentGrantArgs {
    /// Immutable enrollment request ID shown by the operator pending queue.
    pub(crate) request_id: String,
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
}

#[derive(clap::Args)]
pub(crate) struct P2pNetworkRegisterArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    /// Human-readable display name for this node in the registry.
    #[arg(long, value_name = "NAME")]
    pub(crate) display_name: Option<String>,
    /// Scope template this node offers (repeatable). A node advertises the
    /// templates it is willing to replicate; a discovering peer materializes a
    /// scoped pairing from one of them. Defaults to `conversation` (filtered
    /// push of the peer's session slice) when none are given.
    #[arg(long = "template", value_name = "TEMPLATE")]
    pub(crate) templates: Vec<String>,
    /// Network / fleet id. Defaults to "default".
    #[arg(long = "network", value_name = "NETWORK_ID")]
    pub(crate) network_id: Option<String>,
}

#[derive(clap::Args)]
pub(crate) struct P2pNetworkListArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
    pub(crate) output: OutputFormat,
}

#[derive(Debug, clap::Args)]
pub(crate) struct P2pEnrollmentDecisionArgs {
    /// Immutable enrollment request ID shown by the operator pending queue.
    pub(crate) request_id: String,
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    /// Approval lease in seconds; ignored for deny/revoke.
    #[arg(long, default_value_t = gents_protocol::enrollment::DEFAULT_ENROLLMENT_AUTHORIZATION_LEASE_SECONDS)]
    pub(crate) lease_seconds: u64,
}

#[derive(Subcommand)]
pub(crate) enum P2pTemplatesCommand {
    #[command(about = "List all built-in scope templates")]
    List(P2pTemplatesListArgs),
}

#[derive(clap::Args)]
pub(crate) struct P2pTemplatesListArgs {
    #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
    pub(crate) output: OutputFormat,
}

#[derive(Subcommand)]
pub(crate) enum P2pAdminCommand {
    #[command(about = "Connect the running runtime to another peer")]
    Connect(P2pConnectArgs),
    #[command(about = "Manage live push replicators on the running runtime")]
    Replicators {
        #[command(subcommand)]
        command: P2pReplicatorsCommand,
    },
}

#[derive(clap::Args)]
pub(crate) struct P2pAccessArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
}

#[derive(clap::Args)]
pub(crate) struct P2pConnectArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long)]
    pub(crate) peer: String,
}

#[derive(Subcommand)]
pub(crate) enum P2pReplicatorsCommand {
    #[command(about = "List configured P2P replicators")]
    List(P2pAccessArgs),
    #[command(about = "Configure a peer replicator for collections or profiles")]
    Add(P2pReplicatorAddArgs),
    #[command(about = "Remove a peer replicator for collections or profiles")]
    Remove(P2pReplicatorRemoveArgs),
}

#[derive(Subcommand)]
pub(crate) enum P2pPairingsCommand {
    #[command(about = "List enrollment-owned pairings annotated with live health")]
    List(P2pPairingsListArgs),
    #[command(about = "List visible pairing document IDs for reader grants")]
    ReaderTargets(P2pAccessArgs),
    #[command(about = "Grant an Agent read access to one pairing observation")]
    GrantReader(P2pPairingsReaderArgs),
    #[command(about = "Revoke one reason an Agent can read a pairing observation")]
    RevokeReader(P2pPairingsReaderArgs),
    #[command(
        about = "List application-collection pairings Agents opted into on this node",
        after_help = "\
Each row is one Agent's opt-in to replicate application collections toward one \
enrolled peer, with its status (active, or inactive and why). Judging an \
author's grant needs permission to explain node grants, which the node's owner \
holds; without it a row reads `unverifiable`. \
`gents runtime p2p pairings remove <PEER_ID>` deletes one as you."
    )]
    Applications(P2pPairingsListArgs),
    #[command(
        about = "Remove the application-collection pairing toward one peer",
        after_help = "\
Deletes the pairing as you, under native document access control: the Node's \
user owner may remove any Agent's pairing. New data stops at the next \
reconcile; documents already delivered stay on the peer. An author that still \
holds the P2P mutation grant can apply the pairing again, so a durable stop \
also withdraws that Agent's grant (its Tools `enable_p2p_mutations`)."
    )]
    Remove(P2pPairingsRemoveArgs),
}

#[derive(clap::Args)]
pub(crate) struct P2pPairingsRemoveArgs {
    #[arg(help = "Transport peer ID the pairing replicates toward")]
    pub(crate) peer_id: String,
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum PairingObservationArg {
    Desired,
    Applied,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum PairingReadReasonArg {
    RouteAdmission,
    ToolView,
}

#[derive(clap::Args)]
pub(crate) struct P2pPairingsReaderArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long, value_enum)]
    pub(crate) observation: PairingObservationArg,
    #[arg(long, help = "Physical document ID of the pairing observation")]
    pub(crate) doc_id: String,
    #[arg(long, value_enum)]
    pub(crate) reason: PairingReadReasonArg,
    #[arg(long)]
    pub(crate) agent_did: String,
}

#[derive(clap::Args)]
pub(crate) struct P2pPairingsListArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long, value_enum, default_value_t = OutputFormat::Table)]
    pub(crate) output: OutputFormat,
}

#[derive(clap::Args)]
pub(crate) struct P2pReplicatorAddArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long)]
    pub(crate) peer: String,
    #[arg(long = "collection", value_name = "COLLECTION")]
    pub(crate) collections: Vec<String>,
    #[arg(long = "profile", value_enum, value_name = "PROFILE")]
    pub(crate) profiles: Vec<P2pCollectionProfileArg>,
    /// Per-collection field-equality filter for filtered replication (repeatable).
    /// Format: `<collection>:<field>=<value>`, e.g.
    /// `AgentRequest:node_did=did:key:alice`. Forwarded to the node as the
    /// replicator's `Filters`, which installs a filtered (push-only) replicator
    /// that sends only matching documents. The filter field must be `@immutable`.
    #[arg(long = "filter", value_name = "COLLECTION:FIELD=VALUE")]
    pub(crate) filters: Vec<String>,
}

#[derive(clap::Args)]
pub(crate) struct P2pReplicatorRemoveArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long)]
    pub(crate) peer: String,
    #[arg(long = "collection", value_name = "COLLECTION")]
    pub(crate) collections: Vec<String>,
    #[arg(long = "profile", value_enum, value_name = "PROFILE")]
    pub(crate) profiles: Vec<P2pCollectionProfileArg>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum P2pCollectionProfileArg {
    Discovery,
}
