use std::net::SocketAddr;

use serde::{Deserialize, Serialize};

/// One device of a shared home.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HomeDevice {
    /// The device's transport key, the 32-byte Ed25519 public key in
    /// lowercase hexadecimal. The other devices and term certificates name
    /// the device by it.
    pub key: String,
    /// Where the device's consensus listener is reached while it validates
    /// the home.
    pub address: SocketAddr,
    /// Peer address from enrollment, used only to dial the signed device channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_address_written: Option<u64>,
    /// The device's Node identity.
    pub node: String,
    /// The Node object registered by the account for this device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_document: Option<String>,
    /// The part the device took when it was listed.
    pub part: DevicePart,
    /// The hub an always-on device runs for the account's other devices,
    /// as `<peer id>@<udp address>`; none for a device that runs no hub.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub: Option<String>,
    /// Transport keys earlier pairings gave this device, which the account
    /// removes from the deployment's state once this one is listed
    /// (`DeviceList.removesEarlier`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replaced: Vec<String>,
}

/// Whether a listed device validates the home or follows the one that does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DevicePart {
    Active,
    Backup,
}

/// An address a device holds of another device of the home, with the time
/// that device wrote it, as one device relays it to another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelayedAddress {
    /// The transport key of the device the address reaches.
    pub key: String,
    /// The device's peer address, as its own refresh named it.
    pub address: String,
    /// Where the device's consensus listener is reached.
    pub vera_address: SocketAddr,
    /// When the device wrote the refresh that named the address.
    pub written: u64,
}

/// A switch of this device's part that began and whose outcome the home has
/// not recorded yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "to", rename_all = "lowercase", deny_unknown_fields)]
pub enum PendingSwitch {
    /// A takeover by this device.
    Active,
    /// A handover to, or a follow of, the device with transport key
    /// `holder`, reached at `active`.
    Backup { holder: String, active: SocketAddr },
}

/// An issued handover certificate whose delivery to `holder` has not yet been
/// confirmed. Persisted before transmission and retained across unconfirmed
/// delivery or restarts so the outgoing device remains fenced and redelivers
/// the exact certificate until the successor confirms or takes over.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingHandover {
    pub holder: String,
    pub term: u64,
    pub certificate: serde_json::Value,
}

/// An interrupted pairing's attempt to grant transport membership. This
/// survives both address withdrawal and Vera removal until its ownership
/// can be resolved or the account explicitly removes the device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingPairingGrant {
    pub operation: [u8; 32],
    pub key: String,
    pub candidate: identity::Did,
    pub group: String,
    pub standing: PairingGrant,
}

/// `DeviceList.PairingGrant`; a pairing that never reached its grant is
/// `Absent` and records nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairingGrant {
    Absent,
    Attempted,
    Held,
    Granted,
}
