use std::sync::Arc;

use defra_node::Node;
use nuclei::sync::Mutex;

#[derive(Default)]
struct EnrollmentDecisionGate(Arc<Mutex<()>>);

/// Serializes enrollment decisions and permission admission on the same embedded node.
pub fn enrollment_decision_gate(node: &Arc<Node>) -> Arc<Mutex<()>> {
    Arc::clone(&crate::node_extension::attached_or_default::<EnrollmentDecisionGate>(node).0)
}

#[derive(Default)]
struct ClientAccessGate(Arc<Mutex<()>>);

/// Proof that the caller holds the node's [`client_access_gate`], preventing
/// callers from passing an unrelated mutex guard to serialized enrollment
/// functions.
pub struct ClientAccessGuard(#[allow(dead_code)] nuclei::sync::OwnedMutexGuard<()>);

/// Runs client access decisions, enrollment grants/denials/revocations,
/// owed-settlement passes, reach-changing Agent/Node mutations and deliberate
/// Node `administrator` grants on one node one after the other, each whole
/// (`tla/SettlementRevocation.tla`, `tla/EnrollmentLevelSafety.tla`). Taken
/// before `enrollment_decision_gate` and before every DefraDB transaction.
pub(crate) fn client_access_gate(node: &Arc<Node>) -> Arc<Mutex<()>> {
    Arc::clone(&crate::node_extension::attached_or_default::<ClientAccessGate>(node).0)
}

/// Acquire the node's [`client_access_gate`] as a typed [`ClientAccessGuard`].
pub async fn lock_client_access_gate(node: &Arc<Node>) -> ClientAccessGuard {
    ClientAccessGuard(client_access_gate(node).lock_owned().await)
}

/// Run `operation` to its end even when its caller stops waiting: a request
/// dropped halfway would release the client access gate while a relationship
/// change it started still lands.
pub(super) async fn to_completion<T, E, F>(operation: F, interrupted: E) -> Result<T, E>
where
    T: Send + 'static,
    E: Send + 'static,
    F: std::future::Future<Output = Result<T, E>> + Send + 'static,
{
    use tracing::Instrument as _;
    let (send, receive) = nuclei::sync::oneshot::channel();
    nuclei::spawn(
        async move {
            let _ = send.send(operation.await);
        }
        .in_current_span(),
    )
    .detach();
    receive.await.map_err(|_| interrupted)?
}

/// Bind the authenticated User to the same embedded node as the runtime.
/// The user's bearer is checked by DefraDB on every relationship operation.
pub(super) async fn on_node(
    node: &Arc<Node>,
    access: &crate::config_client::ConfigAccess,
) -> Result<crate::config_client::ConfigAccess, super::EnrollmentGrantError> {
    use super::EnrollmentGrantError;
    use crate::config_client::ConfigAccess;
    match access {
        ConfigAccess::Local(local) if Arc::ptr_eq(local.node(), node) => Ok(access.clone()),
        ConfigAccess::Local(_) => Err(EnrollmentGrantError::SettlementRequiresLocal),
        ConfigAccess::Graphql(endpoint) => {
            let caller = endpoint
                .client_authorization()
                .await
                .map_err(EnrollmentGrantError::Observe)?
                .ok_or(EnrollmentGrantError::SettlementRequiresLocal)?;
            ConfigAccess::local_as(node.clone(), caller.actor().clone())
                .with_client_authorization(caller)
                .map_err(EnrollmentGrantError::Observe)
        }
    }
}
