use gents_automation::triggers::runtime_snapshot::UnavailableAgent;
use gents_protocol::node_readiness::AgentReadinessUnavailableReason;
use gents_store::config_client::{transient_store_class_in, StoreTransientClass};

/// Minimum transient store retry attempts during synchronous initial snapshot
/// construction (`Gents::from_default_agent_documents`), independent of the
/// provider `RetryPolicy::max_retries` setting.
pub(in crate::runtime::agent) const STARTUP_INITIAL_STORE_MIN_RETRIES: u32 = 6;

/// Lean `RuntimeReconcile.ToolSurfaceFailure.SurfaceErrorKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::runtime::agent) enum SurfaceErrorKind {
    TransientStore,
    PublicationBusy,
    Permanent,
}

/// Lean `RuntimeReconcile.ToolSurfaceFailure.SurfaceFailureAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::runtime::agent) enum SurfaceFailureAction {
    RetryWaiting,
    DemoteTransientPublication,
    RefusePermanent,
}

/// Lean `RuntimeReconcile.ToolSurfaceFailure.TierLookupObservation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::runtime::agent) enum TierLookupObservation {
    ResolvedNodeAdmin,
    ResolvedTenantBounded,
    FailedTransientStore,
    FailedPublicationBusy,
    FailedPermanent,
}

/// Lean `RuntimeReconcile.ToolSurfaceFailure.EffectiveSurfaceDecision`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::runtime::agent) enum EffectiveSurfaceDecision {
    AdmitFull,
    AdmitTenantClamped,
    RetryWaiting,
    DemoteTransientPublication,
    RefusePermanent,
}

/// Lean `RuntimeReconcile.ToolSurfaceFailure.classifyError`.
pub(in crate::runtime::agent) fn classify_error(
    store_class: StoreTransientClass,
    publication_busy: bool,
) -> SurfaceErrorKind {
    if store_class.is_transient() {
        SurfaceErrorKind::TransientStore
    } else if publication_busy {
        SurfaceErrorKind::PublicationBusy
    } else {
        SurfaceErrorKind::Permanent
    }
}

/// Lean `RuntimeReconcile.ToolSurfaceFailure.surfaceFailureAction`.
pub(in crate::runtime::agent) fn surface_failure_action(
    kind: SurfaceErrorKind,
) -> SurfaceFailureAction {
    match kind {
        SurfaceErrorKind::TransientStore => SurfaceFailureAction::RetryWaiting,
        SurfaceErrorKind::PublicationBusy => SurfaceFailureAction::DemoteTransientPublication,
        SurfaceErrorKind::Permanent => SurfaceFailureAction::RefusePermanent,
    }
}

/// Lean `RuntimeReconcile.ToolSurfaceFailure.decideTierLookup`.
pub(in crate::runtime::agent) fn decide_tier_lookup(
    observation: TierLookupObservation,
) -> EffectiveSurfaceDecision {
    match observation {
        TierLookupObservation::ResolvedNodeAdmin => EffectiveSurfaceDecision::AdmitFull,
        TierLookupObservation::ResolvedTenantBounded => {
            EffectiveSurfaceDecision::AdmitTenantClamped
        }
        TierLookupObservation::FailedTransientStore => EffectiveSurfaceDecision::RetryWaiting,
        TierLookupObservation::FailedPublicationBusy => {
            EffectiveSurfaceDecision::DemoteTransientPublication
        }
        TierLookupObservation::FailedPermanent => EffectiveSurfaceDecision::RefusePermanent,
    }
}

/// Maps a `resolve_agent_tier` result plus document tenant scope into Lean
/// `RuntimeReconcile.ToolSurfaceFailure.decideTierLookup`.
pub(in crate::runtime::agent) fn tier_lookup_decision(
    tier_result: Result<bool, &(dyn std::error::Error + 'static)>,
) -> EffectiveSurfaceDecision {
    let observation = match tier_result {
        Ok(true) => TierLookupObservation::ResolvedTenantBounded,
        Ok(false) => TierLookupObservation::ResolvedNodeAdmin,
        Err(error) => {
            let store_class = transient_store_class_in(error);
            let publication_busy =
                gents_pack::plugin::store::PublishedPluginReadError::error_chain_is_busy(error);
            match classify_error(store_class, publication_busy) {
                SurfaceErrorKind::TransientStore => TierLookupObservation::FailedTransientStore,
                SurfaceErrorKind::PublicationBusy => TierLookupObservation::FailedPublicationBusy,
                SurfaceErrorKind::Permanent => TierLookupObservation::FailedPermanent,
            }
        }
    };
    decide_tier_lookup(observation)
}

/// Classifies an error from resolving or building an agent's tool surface
/// through the store's own transient classifier and the plugin store's busy
/// classifier, then applies Lean `RuntimeReconcile.ToolSurfaceFailure`.
pub(in crate::runtime::agent) fn classify_surface_failure(
    error: &(dyn std::error::Error + 'static),
) -> SurfaceFailureAction {
    let store_class = transient_store_class_in(error);
    let publication_busy =
        gents_pack::plugin::store::PublishedPluginReadError::error_chain_is_busy(error);
    surface_failure_action(classify_error(store_class, publication_busy))
}

/// Builds the `UnavailableAgent` record for a non-retryable tool-surface
/// resolution failure (`DemoteTransientPublication` or `RefusePermanent`).
pub(in crate::runtime::agent) fn unavailable_from_surface_failure(
    publication_busy: bool,
    diagnostic: String,
) -> UnavailableAgent {
    UnavailableAgent::new(
        AgentReadinessUnavailableReason::ToolSurfaceUnavailable,
        diagnostic,
    )
    .with_publication_busy(publication_busy)
}

/// Lean `RuntimeReconcile.ToolSurfaceFailure.retryReconcileResolve`.
pub(in crate::runtime::agent) fn retry_reconcile_resolve(
    settling: bool,
    recovery_pending: bool,
    transient_store: bool,
) -> bool {
    super::surface_publication::retry_after_failure(settling, recovery_pending) || transient_store
}

/// Lean `RuntimeReconcile.ToolSurfaceFailure.slotFailureConsumesBudget`.
pub(in crate::runtime::agent) fn slot_failure_consumes_budget(transient_store: bool) -> bool {
    !transient_store
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_surface_failure_decisions_replay_the_lean_owner() {
        gents_lean_vocab::families::runtime_reconcile_tool_surface_failure_classify_error::replay::<
            StoreTransientClass,
            SurfaceErrorKind,
        >(|i| classify_error(i.store_class, i.publication_busy));
        gents_lean_vocab::families::runtime_reconcile_tool_surface_failure_surface_failure_action::replay::<
            SurfaceErrorKind,
            SurfaceFailureAction,
        >(|i| surface_failure_action(i.surface_error_kind));
        gents_lean_vocab::families::runtime_reconcile_tool_surface_failure_decide_tier_lookup::replay::<
            EffectiveSurfaceDecision,
            TierLookupObservation,
        >(|i| decide_tier_lookup(i.tier_lookup_observation));
        gents_lean_vocab::families::runtime_reconcile_tool_surface_failure_retry_reconcile_resolve::replay(|i| {
            retry_reconcile_resolve(i.settling, i.recovery_pending, i.transient_store)
        });
        gents_lean_vocab::families::runtime_reconcile_tool_surface_failure_slot_failure_consumes_budget::replay(|i| {
            slot_failure_consumes_budget(i.transient_store)
        });
    }
}
