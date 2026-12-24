use std::net::IpAddr;
use std::path::PathBuf;

#[cfg(feature = "cli")]
use clap::ValueEnum;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "cli", derive(ValueEnum))]
pub enum P2pTransportArg {
    None,
    Pinc,
}

impl P2pTransportArg {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Pinc => "pinc",
        }
    }

    pub fn parse_strict(raw: &str) -> Result<Self, String> {
        match raw {
            "none" => Ok(Self::None),
            "pinc" => Ok(Self::Pinc),
            other => Err(format!(
                "unsupported P2P transport {other:?}; expected \"none\" or \"pinc\""
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "cli", derive(ValueEnum))]
pub enum ToolCeilingArg {
    MetaOnly,
    Readonly,
    Readwrite,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "cli", derive(ValueEnum))]
pub enum ToolPackageArg {
    Minimal,
    Introspection,
    Readonly,
    Write,
    Yolo,
}

#[cfg_attr(feature = "cli", derive(clap::Args))]
pub struct ServiceUpdateArgs {
    #[cfg_attr(feature = "cli", arg(long))]
    pub home: Option<PathBuf>,
    #[cfg_attr(
        feature = "cli",
        arg(
            long,
            help = "Local verified Gents executable to stage; omit for configuration-only updates"
        )
    )]
    pub executable: Option<PathBuf>,
    #[cfg_attr(
        feature = "cli",
        arg(
            long,
            requires = "executable",
            help = "Expected SHA-256 of --executable, obtained from a trusted source"
        )
    )]
    pub sha256: Option<String>,
    #[cfg_attr(
        feature = "cli",
        arg(
            long,
            help = "Idempotency key; reuse the same UUID only for the same update"
        )
    )]
    pub operation_id: Option<uuid::Uuid>,
    #[cfg_attr(feature = "cli", command(flatten))]
    pub network: ServiceNetworkArgs,
    #[cfg_attr(feature = "cli", arg(long))]
    pub environment_file: Option<PathBuf>,
    #[cfg_attr(
        feature = "cli",
        arg(long, default_value_t = 300, value_parser = clap::value_parser!(u64).range(1..=3600))
    )]
    pub drain_timeout_secs: u64,
}

#[derive(Default)]
#[cfg_attr(feature = "cli", derive(clap::Args))]
pub struct ServiceNetworkArgs {
    #[cfg_attr(
        feature = "cli",
        arg(
            long,
            help = "HTTP listen address: loopback or one interface, such as this host's tailnet address. Requests still need a DID-signed bearer the node's access control admits"
        )
    )]
    pub http_addr: Option<IpAddr>,
    #[cfg_attr(feature = "cli", arg(long, help = "HTTP listen port"))]
    pub http_port: Option<u16>,
    #[cfg_attr(
        feature = "cli",
        arg(
            long,
            value_enum,
            help = "P2P transport (`pinc` or `none`). Persists into network.json without changing the service definition"
        )
    )]
    pub p2p_transport: Option<P2pTransportArg>,
    #[cfg_attr(feature = "cli", arg(long, help = "P2P listen address"))]
    pub p2p_bind_addr: Option<IpAddr>,
    #[cfg_attr(
        feature = "cli",
        arg(long, help = "P2P listen port; 0 picks a random port at each start")
    )]
    pub p2p_port: Option<u16>,
    #[cfg_attr(
        feature = "cli",
        arg(
            long = "p2p-public-addr",
            action = clap::ArgAction::Append,
            help = "Advertised public UDP address (IP:PORT) peers reach this node at, e.g. in front of NAT (repeatable)"
        )
    )]
    pub p2p_public_addrs: Option<Vec<std::net::SocketAddr>>,
    #[cfg_attr(
        feature = "cli",
        arg(
            long = "p2p-hub",
            action = clap::ArgAction::Append,
            help = "PINC hub address (<peer_id>@<ip:port>, at most 4, repeatable)"
        )
    )]
    pub p2p_hubs: Option<Vec<String>>,
    #[cfg_attr(
        feature = "cli",
        arg(
            long,
            help = "Clear the persisted network settings before applying the other network flags"
        )
    )]
    pub reset_network: bool,
}

pub enum ServiceAction {
    Install {
        network: ServiceNetworkArgs,
        environment_file: Option<PathBuf>,
    },
    Start {
        enable: bool,
    },
    Stop {
        keep_enabled: bool,
    },
    Restart,
    Enable,
    Disable,
    Status,
    Uninstall,
}
