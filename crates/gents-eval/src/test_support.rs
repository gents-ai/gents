#[cfg(test)]
pub(crate) mod doubles;
pub mod pooled_double;
pub use pooled_double::PooledScriptedExecutor;

#[cfg(test)]
pub(crate) use gents::eval::test_support::{completion, draft, identity, origin, HeldEvalFixture};
#[cfg(test)]
pub(crate) use gents_documents::test_support::bootstrap_signed_test_node;

#[cfg(test)]
pub(crate) struct SubscribedObservationHook {
    pub(crate) ready: nuclei::sync::Notify,
    notified: std::sync::atomic::AtomicBool,
}

#[cfg(test)]
impl SubscribedObservationHook {
    pub(crate) fn new() -> Self {
        Self {
            ready: nuclei::sync::Notify::new(),
            notified: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

#[cfg(test)]
impl crate::runner::embedded::ObservationHook for SubscribedObservationHook {
    fn on_state<'a>(
        &'a self,
        _state: &'a str,
        _session_id: Option<&'a str>,
    ) -> futures::future::BoxFuture<'a, ()> {
        Box::pin(async move {
            if !self
                .notified
                .swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                self.ready.notify_one();
            }
        })
    }
}
