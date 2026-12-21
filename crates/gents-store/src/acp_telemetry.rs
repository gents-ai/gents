//! Zero-overhead structured tracing for DefraDB / Vera ACP operations.
//!
//! Enable with `RUST_LOG=gents_store::acp=debug` (or `RUST_LOG=gents_store=debug`)
//! to observe a per-operation breakdown of every ACP read, write, policy check,
//! device-group check, and transaction commit with `duration_ms`, `backend`
//! (`local` | `vera`), and `outcome` (`ok` | `err`).

use std::time::Instant;

use crate::config_client::{ConfigAccess, GraphqlEndpoint};
#[cfg(feature = "embedded-node")]
use crate::local::document_acp::{provider_of, DocumentAcp};

pub const ACP_OP_EVENT_TARGET: &str = "gents_store::acp";

const MAX_COLLECTION_LEN: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpBackend {
    Local,
    Vera,
}

impl AcpBackend {
    #[cfg(feature = "embedded-node")]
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

    pub fn of_endpoint(endpoint: &GraphqlEndpoint) -> Self {
        if endpoint.is_vera_backend() {
            Self::Vera
        } else {
            Self::Local
        }
    }

    pub fn of_access(access: &ConfigAccess) -> Self {
        match access {
            ConfigAccess::Graphql(endpoint) => Self::of_endpoint(endpoint),
            #[cfg(feature = "embedded-node")]
            ConfigAccess::Local(local) => Self::of_node(local.node()),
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
}

impl AcpOpTimer {
    #[inline]
    pub fn is_enabled() -> bool {
        tracing::enabled!(target: ACP_OP_EVENT_TARGET, tracing::Level::DEBUG)
    }

    #[inline]
    pub fn start(acp_op: &'static str) -> Self {
        let started = Self::is_enabled().then(Instant::now);
        Self { started, acp_op }
    }

    #[inline]
    pub(crate) fn start_graphql(query: &str) -> (Self, &str) {
        let Some(started) = Self::is_enabled().then(Instant::now) else {
            return (
                Self {
                    started: None,
                    acp_op: "",
                },
                "",
            );
        };
        let (acp_op, collection) = graphql_op_summary(query);
        (
            Self {
                started: Some(started),
                acp_op,
            },
            collection,
        )
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        self.started.is_some()
    }

    #[inline]
    pub fn finish(self, backend: AcpBackend, collection: &str, relation: &str, ok: bool) {
        let Some(started) = self.started else {
            return;
        };
        self.emit(started, backend, collection, relation, ok);
    }

    #[cfg(feature = "embedded-node")]
    #[inline]
    pub fn finish_for_node(
        self,
        node: &defra_node::Node,
        collection: &str,
        relation: &str,
        ok: bool,
    ) {
        let Some(started) = self.started else {
            return;
        };
        self.emit(started, AcpBackend::of_node(node), collection, relation, ok);
    }

    #[cfg(feature = "embedded-node")]
    #[inline]
    pub fn finish_result_for_node<T, E>(
        self,
        node: &defra_node::Node,
        collection: &str,
        relation: &str,
        result: &Result<T, E>,
    ) {
        self.finish_for_node(node, collection, relation, result.is_ok());
    }

    #[inline]
    pub fn finish_for_provider(
        self,
        provider: &dyn acp::DocumentACP,
        collection: &str,
        relation: &str,
        ok: bool,
    ) {
        let Some(started) = self.started else {
            return;
        };
        self.emit(
            started,
            AcpBackend::of_provider(provider),
            collection,
            relation,
            ok,
        );
    }

    #[inline]
    pub fn finish_for_endpoint(
        self,
        endpoint: &GraphqlEndpoint,
        collection: &str,
        relation: &str,
        ok: bool,
    ) {
        let Some(started) = self.started else {
            return;
        };
        self.emit(
            started,
            AcpBackend::of_endpoint(endpoint),
            collection,
            relation,
            ok,
        );
    }

    #[inline]
    pub fn finish_for_access(
        self,
        access: &ConfigAccess,
        collection: &str,
        relation: &str,
        ok: bool,
    ) {
        let Some(started) = self.started else {
            return;
        };
        self.emit(
            started,
            AcpBackend::of_access(access),
            collection,
            relation,
            ok,
        );
    }

    #[inline]
    fn emit(
        self,
        started: Instant,
        backend: AcpBackend,
        collection: &str,
        relation: &str,
        ok: bool,
    ) {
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
            backend = backend.as_str(),
            outcome,
            "acp operation"
        );
    }
}

pub(crate) fn access_mode_relation(mode: &query::owners::DocumentAccessMode) -> &str {
    match mode {
        query::owners::DocumentAccessMode::DelegatedRead => "read",
        query::owners::DocumentAccessMode::Document { permission, .. }
        | query::owners::DocumentAccessMode::AuthoritativeDocument { permission, .. } => {
            permission.as_str()
        }
        query::owners::DocumentAccessMode::Named { permission, .. } => permission.as_str(),
    }
}

/// Best-effort low-cardinality `(acp_op, collection)` classification for a
/// GraphQL document, invoked only when `gents_store::acp` debug tracing is active.
pub(crate) fn graphql_op_summary(query: &str) -> (&'static str, &str) {
    let trimmed = skip_ws_and_comments(query);
    let Some(body_start) = trimmed.find('{') else {
        return ("graphql_query", "");
    };
    let header = &trimmed[..body_start];
    let is_mutation = starts_with_graphql_keyword(header, "mutation");
    let after_brace = skip_ws_and_comments(&trimmed[body_start + 1..]);
    let field = first_graphql_field(after_brace);
    if is_mutation {
        for (prefix, op) in [
            ("create_", "create_document"),
            ("add_", "create_document"),
            ("update_", "update_document"),
            ("delete_", "delete_document"),
        ] {
            if let Some(collection) = field.strip_prefix(prefix) {
                return (op, cap_collection(collection));
            }
        }
        return ("graphql_mutation", cap_collection(field));
    }
    if field == "_cursor" {
        if let Some(nested) = after_brace.find('{') {
            let inner = first_graphql_field(skip_ws_and_comments(&after_brace[nested + 1..]));
            return ("query_documents", cap_collection(inner));
        }
    }
    ("query_documents", cap_collection(field))
}

/// Best-effort low-cardinality operation label derived directly from a GraphQL
/// document (never carrying document IDs or filter values), so slow-query logs
/// identify the collection and access shape rather than a generic placeholder.
pub(crate) fn graphql_operation_label(query: &str) -> String {
    let trimmed = skip_ws_and_comments(query);
    let Some(body_start) = trimmed.find('{') else {
        return "query.unknown".to_owned();
    };
    let header = &trimmed[..body_start];
    let is_mutation = starts_with_graphql_keyword(header, "mutation");
    let kind = if is_mutation { "mutation" } else { "query" };
    if let Some(op_name) = explicit_operation_name(header) {
        return format!("{kind}.{}", cap_collection(op_name));
    }
    let after_brace = skip_ws_and_comments(&trimmed[body_start + 1..]);
    let (field, after_field) = first_graphql_field_and_rest(after_brace);
    if field.is_empty() {
        return format!("{kind}.unknown");
    }
    if is_mutation {
        return format!("mutation.{}", cap_collection(field));
    }
    if field == "_cursor" {
        if let Some(nested) = after_field.find('{') {
            let (inner, _) =
                first_graphql_field_and_rest(skip_ws_and_comments(&after_field[nested + 1..]));
            if !inner.is_empty() {
                return format!("query.cursor.{}", cap_collection(inner));
            }
        }
        return "query.cursor".to_owned();
    }
    let shape = field_access_shape(after_field);
    format!("query.{}{shape}", cap_collection(field))
}

fn explicit_operation_name(header: &str) -> Option<&str> {
    let rest = if let Some(rest) = header.strip_prefix("mutation") {
        rest
    } else if let Some(rest) = header.strip_prefix("query") {
        rest
    } else if let Some(rest) = header.strip_prefix("subscription") {
        rest
    } else {
        return None;
    };
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = skip_ws_and_comments(rest);
    let name = rest
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .next()
        .unwrap_or("");
    (!name.is_empty()).then_some(name)
}

fn field_access_shape(after_field: &str) -> &'static str {
    let rest = skip_ws_and_comments(after_field);
    let Some(args) = rest.strip_prefix('(') else {
        return "";
    };
    let mut depth = 1usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut end = None;
    for (idx, ch) in args.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    end = Some(idx);
                    break;
                }
            }
            _ => {}
        }
    }
    let args = end.map_or(args, |idx| &args[..idx]);
    let mut has_doc_id = false;
    let mut has_filter = false;
    let mut nesting = 0usize;
    let mut in_str = false;
    let mut esc = false;
    let mut token_start: Option<usize> = None;
    for (idx, ch) in args.char_indices() {
        if in_str {
            if esc {
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => {
                in_str = true;
                token_start = None;
            }
            '{' | '[' | '(' => {
                nesting += 1;
                token_start = None;
            }
            '}' | ']' | ')' => {
                nesting = nesting.saturating_sub(1);
                token_start = None;
            }
            ':' if nesting == 0 => {
                if let Some(start) = token_start.take() {
                    match args[start..idx].trim() {
                        "docID" | "docIDs" => has_doc_id = true,
                        "filter" => has_filter = true,
                        _ => {}
                    }
                }
            }
            c if nesting == 0 && (c.is_ascii_alphanumeric() || c == '_') => {
                token_start.get_or_insert(idx);
            }
            c if nesting == 0 && c.is_whitespace() => {}
            _ => {
                token_start = None;
            }
        }
    }
    if has_doc_id {
        "[docID]"
    } else if has_filter {
        "[filter]"
    } else {
        ""
    }
}

fn skip_ws_and_comments(mut input: &str) -> &str {
    loop {
        input = input.trim_start();
        if let Some(rest) = input.strip_prefix('#') {
            match rest.find('\n') {
                Some(newline) => input = &rest[newline + 1..],
                None => return "",
            }
        } else {
            return input;
        }
    }
}

fn starts_with_graphql_keyword(header: &str, keyword: &str) -> bool {
    let Some(rest) = header.strip_prefix(keyword) else {
        return false;
    };
    rest.is_empty() || rest.starts_with(|c: char| c.is_whitespace() || matches!(c, '(' | '{' | '#'))
}

fn cap_collection(name: &str) -> &str {
    &name[..name.len().min(MAX_COLLECTION_LEN)]
}

fn first_graphql_field(input: &str) -> &str {
    first_graphql_field_and_rest(input).0
}

fn first_graphql_field_and_rest(input: &str) -> (&str, &str) {
    let mut rest = skip_ws_and_comments(input);
    loop {
        let token = rest
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .next()
            .unwrap_or("");
        let after = skip_ws_and_comments(&rest[token.len()..]);
        if let Some(aliased) = after.strip_prefix(':') {
            rest = skip_ws_and_comments(aliased);
            continue;
        }
        return (token, after);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tracing::field::{Field, Visit};
    use tracing_subscriber::layer::SubscriberExt as _;
    use tracing_subscriber::{EnvFilter, Layer};

    use super::*;
    #[cfg(feature = "embedded-node")]
    use crate::config_client::ConfigAccess;
    #[cfg(feature = "embedded-node")]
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
        assert_eq!(
            graphql_op_summary(
                "query($mutation_id: String!) { Node(filter: {node_did: {_eq: $mutation_id}}) { _docID } }"
            ),
            ("query_documents", "Node")
        );
        assert_eq!(
            graphql_op_summary(
                "# leading comment\n# second\nmutation { create_Goal(input: {}) { _docID } }"
            ),
            ("create_document", "Goal")
        );
        let long_name = "A".repeat(120);
        let query = format!("mutation {{ create_{long_name}(input: {{}}) {{ _docID }} }}");
        let (op, col) = graphql_op_summary(&query);
        assert_eq!(op, "create_document");
        assert_eq!(col.len(), MAX_COLLECTION_LEN);
    }

    #[test]
    fn graphql_operation_label_derives_low_cardinality_read_and_mutation_labels() {
        assert_eq!(
            graphql_operation_label(
                r#"{ AgentSession(filter: { node_did: { _eq: "did:key:secret" } }, limit: 2) { _docID } }"#
            ),
            "query.AgentSession[filter]"
        );
        assert_eq!(
            graphql_operation_label(
                r#"{ RenderedRequestBlock(docIDs: ["bae-secret-id"]) { _docID payload } }"#
            ),
            "query.RenderedRequestBlock[docID]"
        );
        assert_eq!(
            graphql_operation_label(
                r#"query { w0: _commits(docID: "bae-1") { cid } w1: _commits(docID: "bae-2") { cid } }"#
            ),
            "query._commits[docID]"
        );
        assert_eq!(
            graphql_operation_label(r#"{ _cursor { AgentRequest(first: 64) { _docID } } }"#),
            "query.cursor.AgentRequest"
        );
        assert_eq!(
            graphql_operation_label(
                r#"query ListActiveSessions($did: String!) { AgentSession(filter: { node_did: { _eq: $did } }) { _docID } }"#
            ),
            "query.ListActiveSessions"
        );
        assert_eq!(
            graphql_operation_label(
                r#"mutation($input: [RenderedRequestBlockMutationInputArg!]!) { create_RenderedRequestBlock(input: $input) { _docID } }"#
            ),
            "mutation.create_RenderedRequestBlock"
        );
        assert_eq!(
            graphql_operation_label(r#"{ AgentRequest { _docID } }"#),
            "query.AgentRequest"
        );
        assert_eq!(graphql_operation_label("not graphql"), "query.unknown");
    }

    #[test]
    fn timer_is_noop_when_debug_target_is_disabled() {
        let subscriber = tracing_subscriber::registry()
            .with(EnvFilter::new("info"))
            .with(CaptureLayer {
                events: Arc::new(Mutex::new(Vec::new())),
            });
        tracing::subscriber::with_default(subscriber, || {
            let timer = AcpOpTimer::start("add_relationship");
            assert!(!timer.is_active());
            timer.finish(AcpBackend::Local, "Agent", "parent", true);
        });
    }

    #[cfg(feature = "embedded-node")]
    #[nuclei::test]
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
