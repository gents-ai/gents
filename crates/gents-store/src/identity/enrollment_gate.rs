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

/// Runs client access decisions, owed-settlement passes and deliberate Node
/// `administrator` grants on one node one after the other, each whole
/// (`tla/SettlementRevocation.tla`). Taken before every other gate.
pub(crate) fn client_access_gate(node: &Arc<Node>) -> Arc<Mutex<()>> {
    Arc::clone(&crate::node_extension::attached_or_default::<ClientAccessGate>(node).0)
}
