use rapidhash::{HashMapExt, RapidHashMap};

use gents_automation::triggers::runtime_snapshot::UnavailableAgent;
use gents_protocol::node_readiness::AgentReadinessUnavailableReason;

type FailureKey = (AgentReadinessUnavailableReason, String);

#[derive(Debug)]
pub(in crate::runtime::agent::runtime) struct SurfaceFailureLog {
    last: RapidHashMap<String, FailureKey>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::runtime::agent::runtime) enum FailureReport {
    Announce,
    Repeat,
}

impl Default for SurfaceFailureLog {
    fn default() -> Self {
        Self::new()
    }
}

impl SurfaceFailureLog {
    pub(in crate::runtime::agent::runtime) fn new() -> Self {
        Self {
            last: RapidHashMap::new(),
        }
    }

    pub(in crate::runtime::agent::runtime) fn seeded_from(
        unavailable: &RapidHashMap<String, UnavailableAgent>,
    ) -> Self {
        let mut log = Self::new();
        for (agent_did, reason) in unavailable {
            if !reason.publication_busy && is_tool_surface_failure(reason.public_reason) {
                log.last.insert(
                    agent_did.clone(),
                    (reason.public_reason, reason.diagnostic.clone()),
                );
            }
        }
        log
    }

    pub(in crate::runtime::agent::runtime) fn retain_present(&mut self, present: &[String]) {
        self.last
            .retain(|agent_did, _| present.iter().any(|did| did == agent_did));
    }

    pub(in crate::runtime::agent::runtime) fn note_failure(
        &mut self,
        agent_did: &str,
        reason: &UnavailableAgent,
        mirror: impl FnOnce(&str),
    ) -> FailureReport {
        let key = (reason.public_reason, reason.diagnostic.clone());
        if reason.publication_busy {
            self.last.remove(agent_did);
            tracing::warn!(
                agent_did = %agent_did,
                public_reason = ?reason.public_reason,
                diagnostic = %reason.diagnostic,
                "agent_config tool surface unavailable; running without it"
            );
            return FailureReport::Announce;
        }
        if self.last.get(agent_did) == Some(&key) {
            tracing::debug!(
                agent_did = %agent_did,
                public_reason = ?reason.public_reason,
                diagnostic = %reason.diagnostic,
                "agent_config tool surface unavailable; running without it"
            );
            return FailureReport::Repeat;
        }
        self.last.insert(agent_did.to_string(), key);
        tracing::error!(
            agent_did = %agent_did,
            public_reason = ?reason.public_reason,
            diagnostic = %reason.diagnostic,
            "agent_config tool surface unavailable; running without it"
        );
        mirror(&format!(
            "gents runtime: agent_config {agent_did} unavailable: {}",
            reason.diagnostic
        ));
        FailureReport::Announce
    }

    pub(in crate::runtime::agent::runtime) fn note_built(
        &mut self,
        agent_did: &str,
        mirror: impl FnOnce(&str),
    ) -> bool {
        if self.last.remove(agent_did).is_none() {
            return false;
        }
        tracing::info!(agent_did = %agent_did, "tool surface recovered");
        mirror(&format!(
            "gents runtime: agent_config {agent_did} tool surface recovered"
        ));
        true
    }
}

fn is_tool_surface_failure(reason: AgentReadinessUnavailableReason) -> bool {
    matches!(
        reason,
        AgentReadinessUnavailableReason::ToolSurfaceUnavailable
            | AgentReadinessUnavailableReason::WorkspaceRootReaderMissing
    )
}
