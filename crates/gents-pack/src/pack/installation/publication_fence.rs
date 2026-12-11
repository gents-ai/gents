use futures::future::BoxFuture;
use gents_protocol::error_chain::PassedThrough;
use gents_store::config_client::ConfigApplyTxn;

/// What an install was admitted from, read again by its publishing
/// transaction as that transaction's actor. A fence that no longer holds
/// refuses the publication, so nothing the admission read can change between
/// the admission and the commit. The owner of the admitted input implements
/// it and passes its own refusal through.
pub trait PublicationFence: Send + Sync {
    fn holds<'t>(&'t self, txn: &'t ConfigApplyTxn<'_>)
        -> BoxFuture<'t, Result<(), PassedThrough>>;
}
