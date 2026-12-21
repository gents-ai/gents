use gents_store::config_client::{transient_store_class_in, StoreTransientClass};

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

/// Lean `RuntimeReconcile.ToolSurfaceFailure.retryReconcileResolve`.
pub(in crate::runtime::agent) fn retry_reconcile_resolve(
    settling: bool,
    recovery_pending: bool,
    transient_store: bool,
) -> bool {
    super::surface_publication::retry_after_failure(settling, recovery_pending) || transient_store
}

/// Lean `RuntimeReconcile.ToolSurfaceFailure.slotParksForRecovery`.
pub(in crate::runtime::agent) fn slot_parks_for_recovery(
    publication_busy: bool,
    transient_store: bool,
) -> bool {
    publication_busy || transient_store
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
        gents_lean_vocab::families::runtime_reconcile_tool_surface_failure_retry_reconcile_resolve::replay(|i| {
            retry_reconcile_resolve(i.settling, i.recovery_pending, i.transient_store)
        });
        gents_lean_vocab::families::runtime_reconcile_tool_surface_failure_slot_parks_for_recovery::replay(|i| {
            slot_parks_for_recovery(i.publication_busy, i.transient_store)
        });
    }
}
