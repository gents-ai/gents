use std::collections::BTreeMap;

use base64::Engine as _;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::enrollment::{
    canonical_domain_payload, invite_window_error_at, linkable_offer_length, InviteWindowError,
    INVITE_DEFAULT_LIFETIME_SECONDS, INVITE_MAX_LIFETIME_SECONDS,
};

pub const RUNTIME_INVITE_VERSION: u8 = 1;
pub const RUNTIME_INVITE_SCOPE_NODE: &str = "node";
pub const RUNTIME_INVITE_MAX_VALIDITY_SECS: u64 = INVITE_MAX_LIFETIME_SECONDS;
pub const RUNTIME_INVITE_DEFAULT_VALIDITY_SECS: u64 = INVITE_DEFAULT_LIFETIME_SECONDS;
pub const RUNTIME_INVITE_PREFIX: &str = "gents://invite?";
pub const RUNTIME_INVITE_PATH: &str = "/clients/invite";

const INVITE_SIGNATURE_DOMAIN: &str = "gents-runtime-invite-v1";

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RuntimeInviteError {
    #[error("invitation link is empty")]
    Empty,
    #[error("invitation link is too long")]
    TooLarge,
    #[error("invitation link is invalid")]
    InvalidLink,
    #[error("invitation link uses the wrong scheme or host")]
    WrongScheme,
    #[error("invitation link contains duplicate or unknown fields")]
    UnknownField,
    #[error("invitation field {0} is invalid")]
    InvalidField(&'static str),
    #[error("unsupported invitation version {0}")]
    UnsupportedVersion(u8),
    #[error("invitation signature encoding is invalid")]
    InvalidSignature,
    #[error("invitation is not yet valid")]
    Future,
    #[error("invitation has expired")]
    Expired,
    #[error("invitation validity window is invalid")]
    InvalidValidity,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeInviteRecord {
    pub version: u8,
    pub invite_id: String,
    pub node_did: String,
    pub admin_did: String,
    pub graphql: String,
    pub label: String,
    pub scope: String,
    pub issued_at: String,
    pub expires_at: String,
    pub signature: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateRuntimeInvite {
    pub node_did: String,
    pub label: String,
    #[serde(default)]
    pub valid_for_seconds: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeInviteView {
    pub link: String,
    pub node_did: String,
    pub admin_did: String,
    pub expires_at: String,
    pub scope: String,
}

impl RuntimeInviteView {
    pub fn from_record(record: &RuntimeInviteRecord) -> Result<Self, RuntimeInviteError> {
        Ok(Self {
            link: record.to_link()?,
            node_did: record.node_did.clone(),
            admin_did: record.admin_did.clone(),
            expires_at: record.expires_at.clone(),
            scope: record.scope.clone(),
        })
    }
}

impl RuntimeInviteRecord {
    pub fn signing_payload(&self) -> Vec<u8> {
        let version = self.version.to_string();
        canonical_domain_payload(
            INVITE_SIGNATURE_DOMAIN,
            [
                version.as_str(),
                self.invite_id.as_str(),
                self.node_did.as_str(),
                self.admin_did.as_str(),
                self.graphql.as_str(),
                self.label.as_str(),
                self.scope.as_str(),
                self.issued_at.as_str(),
                self.expires_at.as_str(),
            ],
        )
    }

    pub fn validate_at(&self, now: DateTime<Utc>) -> Result<(), RuntimeInviteError> {
        self.validate_shaped()?;
        let issued = DateTime::parse_from_rfc3339(&self.issued_at)
            .map_err(|_| RuntimeInviteError::InvalidField("issued_at"))?
            .with_timezone(&Utc);
        let expires = DateTime::parse_from_rfc3339(&self.expires_at)
            .map_err(|_| RuntimeInviteError::InvalidField("expires_at"))?
            .with_timezone(&Utc);
        match invite_window_error_at(issued, expires, now) {
            None => {}
            Some(InviteWindowError::FromFuture) => return Err(RuntimeInviteError::Future),
            Some(InviteWindowError::Expired) => return Err(RuntimeInviteError::Expired),
            Some(InviteWindowError::Reversed | InviteWindowError::TooLong) => {
                return Err(RuntimeInviteError::InvalidValidity);
            }
        }
        Ok(())
    }

    pub fn validate_shaped(&self) -> Result<(), RuntimeInviteError> {
        if self.version != RUNTIME_INVITE_VERSION {
            return Err(RuntimeInviteError::UnsupportedVersion(self.version));
        }
        for (name, value) in [
            ("invite_id", self.invite_id.as_str()),
            ("node_did", self.node_did.as_str()),
            ("admin_did", self.admin_did.as_str()),
            ("graphql", self.graphql.as_str()),
            ("label", self.label.as_str()),
            ("scope", self.scope.as_str()),
            ("issued_at", self.issued_at.as_str()),
            ("expires_at", self.expires_at.as_str()),
        ] {
            if value.is_empty() || value != value.trim() || value.chars().any(char::is_control) {
                return Err(RuntimeInviteError::InvalidField(name));
            }
        }
        if self.scope != RUNTIME_INVITE_SCOPE_NODE {
            return Err(RuntimeInviteError::InvalidField("scope"));
        }
        validate_graphql_endpoint(&self.graphql)?;
        DateTime::parse_from_rfc3339(&self.issued_at)
            .map_err(|_| RuntimeInviteError::InvalidField("issued_at"))?;
        DateTime::parse_from_rfc3339(&self.expires_at)
            .map_err(|_| RuntimeInviteError::InvalidField("expires_at"))?;
        if self.signature.len() != 64 {
            return Err(RuntimeInviteError::InvalidSignature);
        }
        Ok(())
    }

    pub fn to_link(&self) -> Result<String, RuntimeInviteError> {
        self.validate_shaped()?;
        let signature = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&self.signature);
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        query.append_pair("v", &self.version.to_string());
        query.append_pair("id", &self.invite_id);
        query.append_pair("node", &self.node_did);
        query.append_pair("admin", &self.admin_did);
        query.append_pair("graphql", &self.graphql);
        query.append_pair("label", &self.label);
        query.append_pair("scope", &self.scope);
        query.append_pair("issued", &self.issued_at);
        query.append_pair("expires", &self.expires_at);
        query.append_pair("sig", &signature);
        let link = format!("{RUNTIME_INVITE_PREFIX}{}", query.finish());
        if !linkable_offer_length(link.len()) {
            return Err(RuntimeInviteError::TooLarge);
        }
        Ok(link)
    }

    pub fn parse_link(link: &str) -> Result<Self, RuntimeInviteError> {
        if link.is_empty() {
            return Err(RuntimeInviteError::Empty);
        }
        if !linkable_offer_length(link.len()) {
            return Err(RuntimeInviteError::TooLarge);
        }
        let url = url::Url::parse(link).map_err(|_| RuntimeInviteError::InvalidLink)?;
        if url.scheme() != "gents" || url.host_str() != Some("invite") {
            return Err(RuntimeInviteError::WrongScheme);
        }
        if !url.path().is_empty() && url.path() != "/" {
            return Err(RuntimeInviteError::InvalidLink);
        }
        if url.fragment().is_some() {
            return Err(RuntimeInviteError::InvalidLink);
        }
        let mut fields = BTreeMap::new();
        for (key, value) in url.query_pairs() {
            if fields
                .insert(key.into_owned(), value.into_owned())
                .is_some()
            {
                return Err(RuntimeInviteError::UnknownField);
            }
        }
        let mut take = |key: &str| fields.remove(key).ok_or(RuntimeInviteError::UnknownField);
        let version = take("v")?
            .parse::<u8>()
            .map_err(|_| RuntimeInviteError::InvalidField("v"))?;
        let invite_id = take("id")?;
        let node_did = take("node")?;
        let admin_did = take("admin")?;
        let graphql = take("graphql")?;
        let label = take("label")?;
        let scope = take("scope")?;
        let issued_at = take("issued")?;
        let expires_at = take("expires")?;
        let signature = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(take("sig")?)
            .map_err(|_| RuntimeInviteError::InvalidSignature)?;
        if !fields.is_empty() {
            return Err(RuntimeInviteError::UnknownField);
        }
        let record = Self {
            version,
            invite_id,
            node_did,
            admin_did,
            graphql,
            label,
            scope,
            issued_at,
            expires_at,
            signature,
        };
        record.validate_shaped()?;
        Ok(record)
    }
}

pub fn is_runtime_invite_link(value: &str) -> bool {
    value.trim().starts_with("gents://invite")
}

fn validate_graphql_endpoint(value: &str) -> Result<(), RuntimeInviteError> {
    let url = url::Url::parse(value).map_err(|_| RuntimeInviteError::InvalidField("graphql"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.path().ends_with("/api/v0/graphql")
    {
        return Err(RuntimeInviteError::InvalidField("graphql"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use chrono::Duration;

    use super::*;

    fn record() -> RuntimeInviteRecord {
        let now = Utc::now();
        RuntimeInviteRecord {
            version: RUNTIME_INVITE_VERSION,
            invite_id: "invite-1".into(),
            node_did: "did:key:node".into(),
            admin_did: "did:key:admin".into(),
            graphql: "https://node.example/api/v0/graphql".into(),
            label: "Home node".into(),
            scope: RUNTIME_INVITE_SCOPE_NODE.into(),
            issued_at: now.to_rfc3339(),
            expires_at: (now + Duration::hours(24)).to_rfc3339(),
            signature: vec![7; 64],
        }
    }

    #[test]
    fn invite_link_round_trips_and_stays_link_sized() {
        let invite = record();
        let link = invite.to_link().unwrap();
        assert!(link.starts_with(RUNTIME_INVITE_PREFIX));
        assert!(link.len() <= crate::enrollment::MAX_LINKABLE_OFFER_CHARACTERS);
        assert_eq!(RuntimeInviteRecord::parse_link(&link).unwrap(), invite);
    }

    #[test]
    fn tampered_and_expired_invites_are_refused() {
        let invite = record();
        let link = invite.to_link().unwrap().replace("Home+node", "Other+node");
        let tampered = RuntimeInviteRecord::parse_link(&link).unwrap();
        assert_ne!(tampered.signing_payload(), invite.signing_payload());

        let mut expired = record();
        expired.issued_at = (Utc::now() - Duration::hours(2)).to_rfc3339();
        expired.expires_at = (Utc::now() - Duration::hours(1)).to_rfc3339();
        assert_eq!(
            expired.validate_at(Utc::now()),
            Err(RuntimeInviteError::Expired)
        );
    }
}
