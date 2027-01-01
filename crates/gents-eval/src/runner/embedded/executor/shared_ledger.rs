use std::path::Path;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::runner::embedded::home::TrialHomeAcp;

/// Lean `Eval.TrialLedger`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum TrialLedger {
    LocalPerNode,
    SharedVera,
}

/// Lean `Eval.trialLedger`.
pub(super) fn trial_ledger(clustered: bool, vera_built: bool) -> TrialLedger {
    if clustered && vera_built {
        TrialLedger::SharedVera
    } else {
        TrialLedger::LocalPerNode
    }
}

/// The one Vera home the nodes of a trial decide document access on
/// (`Eval.trialLedger`), hosted by the harness for the trial's life: every
/// node's home is a client of it under one owner. A trial that shares none
/// leaves each node deciding access in its own store. Dropping the ledger
/// stops its host.
#[derive(Default)]
pub(super) struct SharedLedger {
    #[cfg(feature = "vera")]
    host: Option<gents_store::local::document_acp::SharedEmbeddedVeraHost>,
}

impl SharedLedger {
    pub(super) async fn start(edge: &edge::Edge, clustered: bool) -> Result<Self> {
        match trial_ledger(clustered, cfg!(feature = "vera")) {
            TrialLedger::LocalPerNode => Ok(Self::default()),
            TrialLedger::SharedVera => Self::hosted(edge).await,
        }
    }

    #[cfg(feature = "vera")]
    async fn hosted(edge: &edge::Edge) -> Result<Self> {
        use gents_store::local::document_acp::SharedEmbeddedVeraHost;
        let on = edge.clone();
        let host = edge
            .spawn_pinned(move || SharedEmbeddedVeraHost::start(on))
            .within(std::time::Duration::MAX)
            .await
            .map_err(|error| anyhow::anyhow!("starting the trial's shared Vera home: {error}"))??;
        Ok(Self { host: Some(host) })
    }

    #[cfg(not(feature = "vera"))]
    async fn hosted(_: &edge::Edge) -> Result<Self> {
        anyhow::bail!("this build hosts no Vera home")
    }

    /// Whether the trial's homes verify against a home that stops with the
    /// trial, so what is read from them afterwards is read before it stops.
    pub(super) fn is_shared(&self) -> bool {
        #[cfg(feature = "vera")]
        {
            self.host.is_some()
        }
        #[cfg(not(feature = "vera"))]
        {
            false
        }
    }

    /// How the home of a node is created: a client of the shared home under
    /// the owner key the trial's first home `owner_home` was created with,
    /// or a home of its own when the trial shares none.
    pub(super) fn home_acp(&self, owner_home: Option<&Path>) -> TrialHomeAcp {
        #[cfg(feature = "vera")]
        if let Some(host) = &self.host {
            return TrialHomeAcp {
                document_acp: gents_store::local::document_acp::DocumentAcp::Vera,
                connection: host.client(),
                owner_key: owner_home.map(gents_store::local::home::home_owner_key_file),
            };
        }
        let _ = owner_home;
        TrialHomeAcp::default()
    }

    /// Stops the shared home once the nodes that verify against it stopped.
    pub(super) async fn shutdown(self) {
        #[cfg(feature = "vera")]
        if let Some(host) = self.host {
            if let Err(error) = host.shutdown().await {
                tracing::warn!(
                    error = %gents_protocol::error_chain::ErrorChain(&error),
                    "the trial's shared Vera home did not stop cleanly"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{trial_ledger, TrialLedger};

    #[test]
    fn trial_ledger_matches_lean() {
        gents_lean_vocab::families::eval_trial_ledger::replay::<TrialLedger>(|input| {
            trial_ledger(input.clustered, input.vera_built)
        });
    }
}
