//! Zero-overhead structured tracing for DefraDB / Vera ACP operations.
//!
//! Enable with `RUST_LOG=gents_store::acp=debug` (or `RUST_LOG=gents_store=debug`)
//! to observe a per-operation breakdown of every ACP read, write, policy check,
//! device-group check, and transaction commit with `duration_ms`, `backend`
//! (`local` | `vera`), and `outcome` (`ok` | `err`).

use std::time::Instant;

use crate::local::document_acp::{provider_of, DocumentAcp};

pub const ACP_OP_EVENT_TARGET: &str = "gents_store::acp";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpBackend {
    Local,
    Vera,
}

impl AcpBackend {
    pub fn of_node(node: &defra_node::Node) -> Self {
        match provider_of(node) {
            DocumentAcp::Local => Self::Local,
            DocumentAcp::Vera => Self::Vera,
        }
    }

    pub fn of_provider(provider: &dyn acp::DocumentACP) -> Self {
        if provider.proves_decisions() {
            Self::Vera
        } else {
            Self::Local
        }
    }

    pub fn of_endpoint(endpoint: &crate::config_client::GraphqlEndpoint) -> Self {
        if endpoint.mints_delegations() {
            Self::Vera
        } else {
            Self::Local
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Vera => "vera",
        }
    }
}

pub struct AcpOpTimer {
    started: Option<Instant>,
    acp_op: &'static str,
    backend: AcpBackend,
}

impl AcpOpTimer {
    #[inline]
    pub fn start(acp_op: &'static str, backend: AcpBackend) -> Self {
        let started = tracing::enabled!(target: ACP_OP_EVENT_TARGET, tracing::Level::DEBUG)
            .then(Instant::now);
        Self {
            started,
            acp_op,
            backend,
        }
    }

    #[inline]
    pub fn for_node(acp_op: &'static str, node: &defra_node::Node) -> Self {
        let started = tracing::enabled!(target: ACP_OP_EVENT_TARGET, tracing::Level::DEBUG)
            .then(Instant::now);
        let backend = if started.is_some() {
            AcpBackend::of_node(node)
        } else {
            AcpBackend::Local
        };
        Self {
            started,
            acp_op,
            backend,
        }
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        self.started.is_some()
    }

    #[inline]
    pub fn finish(self, collection: &str, relation: &str, ok: bool) {
        let Some(started) = self.started else {
            return;
        };
        let elapsed = started.elapsed();
        let duration_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        let duration_us = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
        let outcome = if ok { "ok" } else { "err" };
        tracing::debug!(
            target: ACP_OP_EVENT_TARGET,
            acp_op = self.acp_op,
            collection,
            relation,
            duration_ms,
            duration_us,
            backend = self.backend.as_str(),
            outcome,
            "acp operation"
        );
    }

    #[inline]
    pub fn finish_result<T, E>(self, collection: &str, relation: &str, result: &Result<T, E>) {
        self.finish(collection, relation, result.is_ok());
    }
}

pub(crate) fn access_mode_relation(mode: &query::owners::DocumentAccessMode) -> &str {
    match mode {
        query::owners::DocumentAccessMode::DelegatedRead => "read",
        query::owners::DocumentAccessMode::Document { permission, .. } => permission.as_str(),
        query::owners::DocumentAccessMode::Named { permission, .. } => permission.as_str(),
    }
}

/// Best-effort low-cardinality `(acp_op, collection)` classification for a
/// GraphQL document, invoked only when `gents_store::acp` debug tracing is active.
pub(crate) fn graphql_op_summary(query: &str) -> (&'static str, &str) {
    let trimmed = query.trim_start();
    let Some(body_start) = trimmed.find('{') else {
        return ("graphql_query", "");
    };
    let header = &trimmed[..body_start];
    let is_mutation = header.contains("mutation");
    let after_brace = trimmed[body_start + 1..].trim_start();
    let field = first_graphql_field(after_brace);
    if is_mutation {
        for (prefix, op) in [
            ("create_", "create_document"),
            ("add_", "create_document"),
            ("update_", "update_document"),
            ("delete_", "delete_document"),
        ] {
            if let Some(collection) = field.strip_prefix(prefix) {
                return (op, collection);
            }
        }
        return ("graphql_mutation", field);
    }
    if field == "_cursor" {
        if let Some(nested) = after_brace.find('{') {
            let inner = first_graphql_field(after_brace[nested + 1..].trim_start());
            return ("query_documents", inner);
        }
    }
    ("query_documents", field)
}

fn first_graphql_field(input: &str) -> &str {
    let mut rest = input.trim_start();
    loop {
        let token = rest
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .next()
            .unwrap_or("");
        let after = rest[token.len()..].trim_start();
        if let Some(aliased) = after.strip_prefix(':') {
            rest = aliased.trim_start();
            continue;
        }
        return token;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tracing::field::{Field, Visit};
    use tracing_subscriber::layer::SubscriberExt as _;
    use tracing_subscriber::{EnvFilter, Layer};

    use super::*;
    use crate::config_client::ConfigAccess;
    use crate::node_scope::ContextCalls as _;

    #[derive(Debug, Default, Clone)]
    struct CapturedEvent {
        acp_op: String,
        collection: String,
        relation: String,
        duration_ms: Option<u64>,
        backend: String,
        outcome: String,
    }

    impl Visit for CapturedEvent {
        fn record_u64(&mut self, field: &Field, value: u64) {
            if field.name() == "duration_ms" {
                self.duration_ms = Some(value);
            }
        }

        fn record_str(&mut self, field: &Field, value: &str) {
            match field.name() {
                "acp_op" => self.acp_op = value.to_owned(),
                "collection" => self.collection = value.to_owned(),
                "relation" => self.relation = value.to_owned(),
                "backend" => self.backend = value.to_owned(),
                "outcome" => self.outcome = value.to_owned(),
                _ => {}
            }
        }

        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            let formatted = format!("{value:?}");
            let trimmed = formatted.trim_matches('"');
            self.record_str(field, trimmed);
        }
    }

    struct CaptureLayer {
        events: Arc<Mutex<Vec<CapturedEvent>>>,
    }

    impl<S> Layer<S> for CaptureLayer
    where
        S: tracing::Subscriber,
    {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if event.metadata().target() != ACP_OP_EVENT_TARGET {
                return;
            }
            let mut captured = CapturedEvent::default();
            event.record(&mut captured);
            self.events.lock().unwrap().push(captured);
        }
    }

    #[test]
    fn graphql_op_summary_classifies_mutations_and_queries() {
        assert_eq!(
            graphql_op_summary(
                "mutation($input: AgentMutationInputArg!) { create_Agent(input: $input) { _docID } }"
            ),
            ("create_document", "Agent")
        );
        assert_eq!(
            graphql_op_summary("mutation { add_Parent(input: {name: \"a\"}) { _docID } }"),
            ("create_document", "Parent")
        );
        assert_eq!(
            graphql_op_summary(
                "mutation($id: ID!) { update_MailboxItem(filter: { _docID: { _eq: $id } }) { _docID } }"
            ),
            ("update_document", "MailboxItem")
        );
        assert_eq!(
            graphql_op_summary("mutation { delete_AgentRequest(filter: {}) { _docID } }"),
            ("delete_document", "AgentRequest")
        );
        assert_eq!(
            graphql_op_summary("{ _cursor { MailboxItem(first: 16) { _docID } } }"),
            ("query_documents", "MailboxItem")
        );
        assert_eq!(
            graphql_op_summary("query($did: String!) { node: Node(filter: {}) { _docID } }"),
            ("query_documents", "Node")
        );
    }

    #[test]
    fn timer_is_noop_when_debug_target_is_disabled() {
        let subscriber = tracing_subscriber::registry()
            .with(EnvFilter::new("info"))
            .with(CaptureLayer {
                events: Arc::new(Mutex::new(Vec::new())),
            });
        tracing::subscriber::with_default(subscriber, || {
            let timer = AcpOpTimer::start("add_relationship", AcpBackend::Local);
            assert!(!timer.is_active());
            timer.finish("Agent", "parent", true);
        });
    }

    #[tokio::test]
    async fn acp_operations_emit_structured_latency_events_when_debug_enabled() {
        use tracing::Instrument as _;

        let events = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::registry()
            .with(EnvFilter::new("gents_store::acp=debug"))
            .with(CaptureLayer {
                events: Arc::clone(&events),
            });
        let dispatch = tracing::Dispatch::new(subscriber);

        let run = async {
            let node = Arc::new(crate::test_support::node_builder().build().await.unwrap());
            let owner = identity::Did::new(
                node.node_identity_did()
                    .expect("fixture node has an identity"),
            )
            .unwrap();
            let reader = identity::Did::new("did:key:reader").unwrap();
            let yaml = "name: Acp telemetry test\nresources:\n  - name: parents\n    relations:\n      - name: reader\n        types: [actor]\n    permissions:\n      - name: read\n        expr: reader\n      - name: update\n      - name: delete\n";
            let policy = node
                .add_dac_policy_as(
                    &defra_core::RequestContext::default().with_identity(Some(owner.to_string())),
                    yaml,
                )
                .await
                .unwrap();
            let access = ConfigAccess::local_as(node.clone(), owner.clone());
            access
                .add_collection(&format!(
                    "type Parent @policy(id: \"{policy}\", resource: \"parents\") {{ name: String }}"
                ))
                .await
                .unwrap();
            let created = access
                .write(
                    "test.acp_telemetry.create",
                    "mutation { add_Parent(input: {name: \"parent\"}) { _docID } }",
                )
                .await
                .unwrap();
            let parent = created["data"]["add_Parent"][0]["_docID"]
                .as_str()
                .unwrap()
                .to_owned();
            access
                .add_actor_relationship("Parent", &parent, "reader", &reader)
                .await
                .unwrap();
            access
                .delete_actor_relationship("Parent", &parent, "reader", &reader)
                .await
                .unwrap();
            node.shutdown().await.expect("node shutdown");
        };

        let _guard = tracing::dispatcher::set_default(&dispatch);
        run.in_current_span().await;

        let captured = events.lock().unwrap().clone();
        assert!(
            captured.iter().any(|e| e.acp_op == "add_dac_policy"
                && e.backend == "local"
                && e.outcome == "ok"
                && e.duration_ms.is_some()),
            "expected add_dac_policy event: {captured:?}"
        );
        assert!(
            captured.iter().any(|e| e.acp_op == "create_document"
                && e.collection == "Parent"
                && e.backend == "local"
                && e.outcome == "ok"
                && e.duration_ms.is_some()),
            "expected create_document event: {captured:?}"
        );
        assert!(
            captured.iter().any(|e| e.acp_op == "add_relationship"
                && e.collection == "Parent"
                && e.relation == "reader"
                && e.backend == "local"
                && e.outcome == "ok"
                && e.duration_ms.is_some()),
            "expected add_relationship event: {captured:?}"
        );
        assert!(
            captured.iter().any(|e| e.acp_op == "delete_relationship"
                && e.collection == "Parent"
                && e.relation == "reader"
                && e.backend == "local"
                && e.outcome == "ok"
                && e.duration_ms.is_some()),
            "expected delete_relationship event: {captured:?}"
        );
    }
}
