use std::path::PathBuf;

use clap::{Subcommand, ValueEnum};

use crate::cli::output_format::TableJsonOutputFormat;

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
    #[cfg(feature = "vera")]
    #[command(about = "Recover a shared Vera home on its surviving backup")]
    RecoverDevice(RecoverDeviceArgs),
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
    /// Pair an intended new device with a stopped shared Vera home.
    #[cfg(feature = "vera")]
    #[command(
        after_help = "Start join-shared on the new device first and use the candidate DID it prints. Copy the offer JSON line to join-shared, then copy each subsequent JSON line to the other command when it appears. Keep both commands running until they confirm completion."
    )]
    PairShared(PairSharedArgs),
    /// Join a fresh home through the account-approved sealed pairing exchange.
    #[cfg(feature = "vera")]
    #[command(
        after_help = "Give the printed candidate DID to the active home's pair-shared command. Copy each subsequent JSON line to the other command when it appears. Keep the joining command running so its one-time sealing key stays in memory. If interrupted before initialization, restart both commands with the same home, account and active device. Exchange fresh messages from the beginning. If the home was already initialized, reopen it and check enrollment before attempting recovery."
    )]
    JoinShared(JoinSharedArgs),
    /// Certify a hybrid transport key and, for a backup, its voter key.
    #[cfg(feature = "vera")]
    CertifyValidator(CertifyValidatorArgs),
    /// Grant a device membership in the account's Vera transport group.
    AdmitDevice(DeviceGroupMemberArgs),
    /// Withdraw a device's membership in the account's Vera transport group.
    RemoveDevice(DeviceGroupMemberArgs),
    #[command(about = "Mint a signed authenticated enrollment offer from this running runtime")]
    Offer(P2pAccessArgs),
    #[command(
        about = "Submit a signed enrollment request for an offer token from this running runtime"
    )]
    Request(P2pEnrollmentRequestArgs),
    #[command(about = "List fresh pending authenticated enrollment requests")]
    Pending(P2pAccessArgs),
    #[command(about = "Grant a pending client its access without approving it")]
    Grant(P2pEnrollmentGrantArgs),
    #[command(about = "Approve a pending request with a bounded lease")]
    Approve(P2pEnrollmentApproveArgs),
    #[command(about = "Deny a pending request")]
    Deny(P2pEnrollmentDecisionArgs),
    #[command(about = "Revoke the current authorization for a request")]
    Revoke(P2pEnrollmentDecisionArgs),
}

#[cfg(feature = "vera")]
#[derive(clap::Args)]
pub(crate) struct PairSharedArgs {
    /// The stopped active home whose account key is held by this client.
    #[arg(long)]
    pub(crate) home: PathBuf,
    /// The joining device's Node DID, obtained through a trusted channel.
    #[arg(long)]
    pub(crate) candidate: identity::Did,
    /// The active device's reachable PINC address, with a fixed port.
    #[arg(long)]
    pub(crate) p2p_listen: std::net::SocketAddr,
}

#[cfg(feature = "vera")]
#[derive(clap::Args)]
pub(crate) struct JoinSharedArgs {
    /// A fresh directory or one prepared by an interrupted join for this account and active device.
    #[arg(long)]
    pub(crate) home: PathBuf,
    /// The intended home's account DID, obtained through a trusted channel.
    #[arg(long)]
    pub(crate) account: identity::Did,
    /// The intended active device's Node DID, obtained through a trusted channel.
    #[arg(long)]
    pub(crate) active: identity::Did,
    /// The joining device's reachable PINC address, with a fixed port.
    #[arg(long)]
    pub(crate) p2p_listen: std::net::SocketAddr,
    /// The joining device's reachable Vera consensus listen address.
    #[arg(long)]
    pub(crate) vera_listen: std::net::SocketAddr,
    /// Custody of the new home's persistent encryption key.
    #[arg(long, value_enum)]
    pub(crate) store_key_custody: Option<gents_host::args::StoreKeyCustodyArg>,
}

#[cfg(feature = "vera")]
#[derive(clap::Args)]
pub(crate) struct CertifyValidatorArgs {
    /// Active device or paired backup's Vera transport identity in hexadecimal.
    pub(crate) device: String,
    /// Active Vera home to open locally.
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
}

#[cfg(feature = "vera")]
#[derive(clap::Args)]
pub(crate) struct RecoverDeviceArgs {
    /// Choose the client home holding the account key.
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    /// Connect to the surviving backup's GraphQL endpoint.
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    /// Recover a stopped backup on this machine without starting the app.
    #[arg(long, conflicts_with = "graphql")]
    pub(crate) offline: bool,
    /// Expected deployment genesis digest (hex, optional 0x prefix) to verify before signing.
    #[arg(long)]
    pub(crate) expected_genesis: Option<String>,
    /// Expected backup device transport key (hex, optional 0x prefix) to verify before signing.
    #[arg(long)]
    pub(crate) expected_holder: Option<String>,
    /// Confirm the active device is lost and any changes the backup missed may be lost.
    #[arg(long)]
    pub(crate) confirm_data_loss: bool,
}

#[derive(clap::Args)]
pub(crate) struct DeviceGroupMemberArgs {
    /// Document ID returned in transport_group.group when the host was initialized.
    pub(crate) group: String,
    /// Signing DID of the device being admitted or removed.
    pub(crate) device: identity::Did,
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub(crate) enum P2pEnrollmentLevelArg {
    /// Join this Node's network and sync with it, and nothing else: no Agent, no Node access.
    Peer,
    /// Use this Node's Agents in sessions of its own, and nothing else (requires the runtime's embedded `p2p` tool; refused over HTTP CLI).
    Participant,
    /// Administer this Node.
    Operator,
}

#[derive(Debug, clap::Args)]
pub(crate) struct P2pEnrollmentLevelArgs {
    /// What to admit the member as (`peer` or `operator` over HTTP CLI; use the runtime's embedded `p2p` tool for `participant`).
    #[arg(long, value_enum)]
    pub(crate) level: P2pEnrollmentLevelArg,
    /// Agent a participant may use, by DID or name (repeatable; only valid with `--level participant` via the embedded `p2p` tool).
    #[arg(long = "agent", value_name = "AGENT")]
    pub(crate) agents: Vec<String>,
}

#[derive(Debug, clap::Args)]
pub(crate) struct P2pEnrollmentApproveArgs {
    #[command(flatten)]
    pub(crate) decision: P2pEnrollmentDecisionArgs,
    #[command(flatten)]
    pub(crate) level: P2pEnrollmentLevelArgs,
}

#[derive(Debug, clap::Args)]
pub(crate) struct P2pEnrollmentRequestArgs {
    /// Signed enrollment offer token minted by the offering node (`p2p enrollment offer`).
    pub(crate) offer_token: String,
    /// Optional display name bound into the signed enrollment request.
    #[arg(long)]
    pub(crate) name: Option<String>,
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
}

#[derive(Debug, clap::Args)]
pub(crate) struct P2pEnrollmentGrantArgs {
    /// Immutable enrollment request ID shown by the operator pending queue.
    pub(crate) request_id: String,
    #[command(flatten)]
    pub(crate) level: P2pEnrollmentLevelArgs,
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
    #[arg(
        long,
        value_name = "NETWORK_ID",
        value_parser = gents_host::args::parse_network_id
    )]
    pub(crate) network_id: Option<String>,
}

#[derive(clap::Args)]
pub(crate) struct P2pNetworkListArgs {
    #[arg(long)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long)]
    pub(crate) graphql: Option<String>,
    #[arg(long, value_enum, default_value_t = TableJsonOutputFormat::Table)]
    pub(crate) output: TableJsonOutputFormat,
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
    #[arg(long, value_enum, default_value_t = TableJsonOutputFormat::Table)]
    pub(crate) output: TableJsonOutputFormat,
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
    #[arg(long, value_enum, default_value_t = TableJsonOutputFormat::Table)]
    pub(crate) output: TableJsonOutputFormat,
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
