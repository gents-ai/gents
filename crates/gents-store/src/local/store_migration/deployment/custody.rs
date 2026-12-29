use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorClass {
    User,
    Node,
    ManagedAgent,
    ExternalActor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CustodyVerdict {
    SignAsUser,
    SignAsNode,
    SignAsDerivedAgent,
    RefuseUserCustodyUnavailable,
    RefuseNodeKeyUnavailable,
    RefuseInvalidAgentNonce,
    RefuseAgentDerivationMismatch,
    RefuseExternalOwnerUnreachable,
}

impl CustodyVerdict {
    pub fn admitted(self) -> bool {
        matches!(
            self,
            Self::SignAsUser | Self::SignAsNode | Self::SignAsDerivedAgent
        )
    }

    pub fn signing_class(self) -> Option<ActorClass> {
        match self {
            Self::SignAsUser => Some(ActorClass::User),
            Self::SignAsNode => Some(ActorClass::Node),
            Self::SignAsDerivedAgent => Some(ActorClass::ManagedAgent),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnreachableOwnerPolicy {
    #[default]
    FailClosed,
    QuarantineExternal,
}

pub fn resolve_owner_custody(
    actor_class: ActorClass,
    user_custody_held: bool,
    node_key_available: bool,
    valid_creation_nonce: bool,
    derived_did_matches: bool,
) -> CustodyVerdict {
    match actor_class {
        ActorClass::User => {
            if user_custody_held {
                CustodyVerdict::SignAsUser
            } else {
                CustodyVerdict::RefuseUserCustodyUnavailable
            }
        }
        ActorClass::Node => {
            if node_key_available {
                CustodyVerdict::SignAsNode
            } else {
                CustodyVerdict::RefuseNodeKeyUnavailable
            }
        }
        ActorClass::ManagedAgent => {
            if !node_key_available {
                CustodyVerdict::RefuseNodeKeyUnavailable
            } else if !valid_creation_nonce {
                CustodyVerdict::RefuseInvalidAgentNonce
            } else if !derived_did_matches {
                CustodyVerdict::RefuseAgentDerivationMismatch
            } else {
                CustodyVerdict::SignAsDerivedAgent
            }
        }
        ActorClass::ExternalActor => CustodyVerdict::RefuseExternalOwnerUnreachable,
    }
}
