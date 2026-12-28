use serde::{Deserialize, Serialize};

pub const REQUEST_PATH: &str = "/clients/access/request";
pub const DECIDE_PATH: &str = "/clients/access/decide";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientAccessRequest {
    pub request_id: String,
    pub node_did: String,
    pub client_did: String,
    pub label: String,
    pub issued_at: String,
    pub expires_at: String,
    pub signature: Vec<u8>,
}

impl ClientAccessRequest {
    pub fn signing_payload(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(&(
            "gents.client-runtime-access",
            &self.request_id,
            &self.node_did,
            &self.client_did,
            &self.label,
            &self.issued_at,
            &self.expires_at,
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestAdmission {
    Accepted,
    Refused,
    Expired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestAdmissionInput {
    pub caller_matches: bool,
    pub node_matches: bool,
    pub signature_verified: bool,
    pub retained_exists: bool,
    pub retained_same: bool,
    pub retained_pending: bool,
    pub retained_granted: bool,
    pub fresh: bool,
    pub expired: bool,
}

pub fn admit_request(input: RequestAdmissionInput) -> RequestAdmission {
    if !input.caller_matches || !input.node_matches || !input.signature_verified {
        RequestAdmission::Refused
    } else if input.retained_exists {
        if !input.retained_same {
            RequestAdmission::Refused
        } else if input.retained_pending && !input.retained_granted && input.expired {
            RequestAdmission::Expired
        } else {
            RequestAdmission::Accepted
        }
    } else if input.fresh {
        RequestAdmission::Accepted
    } else if input.expired {
        RequestAdmission::Expired
    } else {
        RequestAdmission::Refused
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientAccessState {
    Pending,
    Approved,
    Rejected,
    Revoked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum ClientAccessDecision {
    Approve,
    Reject,
    Revoke,
}

impl ClientAccessState {
    pub fn settle(
        self,
        decision: ClientAccessDecision,
        request_fresh: bool,
        grant_recorded: bool,
        native_authority: bool,
        effects_complete: bool,
    ) -> Self {
        if !native_authority || !effects_complete {
            return self;
        }
        match (self, decision) {
            (Self::Pending, ClientAccessDecision::Approve) => {
                if request_fresh || grant_recorded {
                    Self::Approved
                } else {
                    Self::Pending
                }
            }
            (Self::Pending, ClientAccessDecision::Reject) => Self::Rejected,
            (Self::Pending | Self::Approved, ClientAccessDecision::Revoke) => Self::Revoked,
            (state, _) => state,
        }
    }

    pub fn settle_sibling(
        self,
        target_changed: bool,
        same_client: bool,
        different_request: bool,
        decision: ClientAccessDecision,
        sibling_fresh: bool,
    ) -> Self {
        if !target_changed || !same_client || !different_request || self != Self::Pending {
            return self;
        }
        match decision {
            ClientAccessDecision::Approve | ClientAccessDecision::Revoke => Self::Rejected,
            ClientAccessDecision::Reject => {
                if sibling_fresh {
                    Self::Pending
                } else {
                    Self::Rejected
                }
            }
        }
    }

    pub fn supersede_on_new_request(
        self,
        same_client: bool,
        different_request: bool,
        has_live_grant: bool,
    ) -> Self {
        if same_client && different_request && self == Self::Pending && !has_live_grant {
            Self::Rejected
        } else {
            self
        }
    }

    pub fn listed(self, fresh: bool, grant_recorded: bool) -> bool {
        self != Self::Pending || fresh || grant_recorded
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientAccessReceipt {
    pub request_id: String,
    pub node_did: String,
    pub client_did: String,
    pub state: ClientAccessState,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecideClientAccess {
    pub node_did: String,
    pub request_id: String,
    pub decision: ClientAccessDecision,
}
