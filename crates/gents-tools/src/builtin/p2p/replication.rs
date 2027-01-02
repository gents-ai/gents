use serde::{Deserialize, Serialize};

/// The native replication verbs of `db p2p`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Verb {
    SchemaSync,
    CollectionsAdd,
    CollectionsRemove,
    CollectionsPull,
    CollectionsList,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Facts {
    pub(super) mutate: bool,
    pub(super) administrator: bool,
    pub(super) enrolled: bool,
    pub(super) route_applied: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Refusal {
    NotAdministrator,
    MutationNotGranted,
    PeerNotEnrolled,
    RouteNotApplied,
}

impl Verb {
    pub(super) fn named(words: &[&str]) -> Option<Self> {
        Some(match words {
            ["schema", "sync"] => Self::SchemaSync,
            ["collections", "add"] => Self::CollectionsAdd,
            ["collections", "remove"] => Self::CollectionsRemove,
            ["collections", "pull"] => Self::CollectionsPull,
            ["collections", "list"] => Self::CollectionsList,
            _ => return None,
        })
    }

    fn mutates(self) -> bool {
        self != Self::CollectionsList
    }

    fn starts_replication(self) -> bool {
        self == Self::CollectionsAdd
    }
}

pub(super) fn decide(verb: Verb, facts: Facts) -> Option<Refusal> {
    if !facts.administrator {
        Some(Refusal::NotAdministrator)
    } else if verb.mutates() && !facts.mutate {
        Some(Refusal::MutationNotGranted)
    } else if verb.starts_replication() && !facts.enrolled {
        Some(Refusal::PeerNotEnrolled)
    } else if verb.starts_replication() && !facts.route_applied {
        Some(Refusal::RouteNotApplied)
    } else {
        None
    }
}
