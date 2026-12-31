use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};

use super::external_vera::{parse_rpc_url, validate_chain_id, validate_consensus_key};
use super::DocumentAcpError;

#[cfg(test)]
mod tests;

/// The trust root of the embedded Vera home another node hosts: the anchor
/// of its committee schedule and its committee of epoch 0, as the host hands
/// them to a client. It comes from the node that runs the home, never from a
/// node asked over the network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VeraHomeTrust {
    pub genesis: [u8; 32],
    pub epoch_length: NonZeroU64,
    /// The deployment's historical group key, in hexadecimal.
    pub historical_key: String,
    pub activation_commitment: [u8; 32],
    /// The encoded committee of epoch 0, in hexadecimal.
    pub committee: String,
    /// The Ed25519 public identity of the device that holds term 0.
    pub creator: [u8; 32],
}

impl VeraHomeTrust {
    /// Check the shape of what is kept: the historical key is a consensus
    /// key and the committee is hexadecimal, each in its canonical spelling.
    pub fn validate(&self) -> Result<(), DocumentAcpError> {
        if validate_consensus_key(&self.historical_key)? != self.historical_key {
            return Err(DocumentAcpError::InvalidClusterTrust {
                reason: "home trust historical_key must be in its canonical spelling".to_owned(),
            });
        }
        bytes("committee", &self.committee).map(drop)
    }
}

#[derive(Debug, thiserror::Error)]
#[error("expected non-empty lowercase hexadecimal")]
struct NotCanonicalHex;

/// The bytes `value` spells in non-empty lowercase hexadecimal.
fn bytes(what: &'static str, value: &str) -> Result<Vec<u8>, DocumentAcpError> {
    let refused = |source: Box<dyn std::error::Error + Send + Sync>| {
        DocumentAcpError::InvalidHomeTrust { what, source }
    };
    let bytes = hex::decode(value).map_err(|error| refused(error.into()))?;
    if bytes.is_empty() || hex::encode(&bytes) != value {
        return Err(refused(NotCanonicalHex.into()));
    }
    Ok(bytes)
}

/// Check what a client keeps of the home it verifies against.
pub(super) fn validate(
    rpc_url: &str,
    deployment: u64,
    home: &VeraHomeTrust,
) -> Result<(), DocumentAcpError> {
    if parse_rpc_url(rpc_url)? != rpc_url {
        return Err(DocumentAcpError::InvalidRpcUrl {
            url: rpc_url.to_owned(),
            reason: "URL must be in its canonical spelling".to_owned(),
        });
    }
    validate_chain_id(deployment)?;
    home.validate()
}

/// The URL a client keeps for a home served at `address`, in the spelling
/// [`validate`] takes.
#[cfg(any(test, feature = "vera"))]
pub(super) fn served_at(address: std::net::SocketAddr) -> Result<String, DocumentAcpError> {
    parse_rpc_url(&format!("http://{address}"))
}

/// Check that the node answering at `rpc_url` runs `deployment`. External
/// premise: `vera_nodeStatus` reports the chain identifier of the node that
/// answers, which no value this client is configured with decides; a
/// provider's own delegation audience repeats the deployment it was
/// configured with.
#[cfg(feature = "vera")]
pub(super) async fn ensure_served(rpc_url: &str, deployment: u64) -> Result<(), DocumentAcpError> {
    super::select_healthy_rpc_url(&[rpc_url.to_owned()], deployment)
        .await
        .map(drop)
}

#[cfg(feature = "vera")]
impl From<&vera::vera_rs::HomeTrust> for VeraHomeTrust {
    fn from(home: &vera::vera_rs::HomeTrust) -> Self {
        Self {
            genesis: home.genesis,
            epoch_length: home.epoch_length,
            historical_key: hex::encode(&home.historical_key),
            activation_commitment: home.activation_commitment,
            committee: hex::encode(&home.committee),
            creator: home.creator,
        }
    }
}

#[cfg(feature = "vera")]
impl VeraHomeTrust {
    /// The trust root the provider verifies under. The committee is checked
    /// against the genesis and the commitment here, before a node is built.
    pub(super) fn verified(&self) -> Result<vera::vera_rs::HomeTrust, DocumentAcpError> {
        let home = vera::vera_rs::HomeTrust {
            genesis: self.genesis,
            epoch_length: self.epoch_length,
            historical_key: bytes("historical key", &self.historical_key)?,
            activation_commitment: self.activation_commitment,
            committee: bytes("committee", &self.committee)?,
            creator: self.creator,
        };
        home.schedule()
            .map_err(|error| DocumentAcpError::InvalidHomeTrust {
                what: "committee schedule",
                source: error.into(),
            })?;
        Ok(home)
    }
}
