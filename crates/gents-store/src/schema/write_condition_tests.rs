//! How the pinned DefraDB decides a write that passes both `docID` and a
//! filter, which `gents_protocol::document_query` renders around.

use std::sync::Arc;

use defra_node::{Node as EmbeddedNode, QueryRequest};
use gents_protocol::document_query::{
    fields::agent_tool_call as call, filed_under_session, Delete, Filter, Input, Rendered, Update,
};
use serde_json::{json, Value};

const NODE: &str = "did:test:conditions";

async fn seeded(node: &EmbeddedNode, key: &str) -> String {
    let create = crate::test_support::filed_rows(
        node,
        &format!(
            r#"mutation {{ create_AgentToolCall(input: {{
                tool_call_key: "{key}", node_did: "{NODE}", session_id: "held", status: "ready"
            }}) {{ _docID }} }}"#
        ),
    )
    .await;
    let created = node.execute(&create).await;
    assert!(!created.has_errors(), "{:?}", created.errors);
    created.data.unwrap()["create_AgentToolCall"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// The status `doc` holds, `null` when it is deleted.
async fn status(node: &EmbeddedNode, doc: &str) -> Value {
    let read = node
        .execute(&format!(
            r#"{{ AgentToolCall(docID: "{doc}") {{ status }} }}"#
        ))
        .await;
    assert!(!read.has_errors(), "{:?}", read.errors);
    read.data.unwrap()["AgentToolCall"][0]["status"].clone()
}

async fn run(node: &EmbeddedNode, rendered: Rendered) {
    let response = node
        .execute_request(
            QueryRequest::new(rendered.document.as_str()).with_variables(rendered.variables),
        )
        .await;
    assert!(!response.has_errors(), "{:?}", response.errors);
}

/// Premise for `Update::render` and `Delete::render`: beside a `docID`
/// argument an update keeps a filter on its own fields, loses the whole of a
/// filter that follows a relation, and a delete loses any filter. Each write
/// below names a condition the document does not meet.
#[nuclei::test]
async fn a_doc_id_argument_hides_the_filter_of_a_write() {
    let node = Arc::new(crate::test_support::node_builder().build().await.unwrap());
    super::ensure_runtime_schemas(&node).await.unwrap();
    let held = r#"filed_under: { session_id: { _eq: "held" } }"#;
    let other = r#"filed_under: { session_id: { _eq: "other" } }"#;
    let stale = r#"status: { _eq: "stale" }"#;
    for (index, (write, filter, after)) in [
        ("update", stale.to_owned(), json!("ready")),
        ("update", other.to_owned(), json!("written")),
        ("update", format!("{held}, {stale}"), json!("written")),
        ("delete", stale.to_owned(), Value::Null),
        ("delete", other.to_owned(), Value::Null),
    ]
    .into_iter()
    .enumerate()
    {
        let doc = seeded(&node, &format!("argument-{index}")).await;
        let input = match write {
            "update" => r#", input: { status: "written" }"#,
            _ => "",
        };
        let response = node
            .execute(&format!(
                r#"mutation {{ {write}_AgentToolCall(docID: "{doc}", filter: {{ {filter} }}{input}) {{ _docID }} }}"#
            ))
            .await;
        assert!(!response.has_errors(), "{:?}", response.errors);
        assert_eq!(status(&node, &doc).await, after, "{write} {filter}");
    }
    node.shutdown().await.unwrap();
}

type Condition = fn() -> Filter<call::Doc>;

#[nuclei::test]
async fn a_rendered_write_holds_its_condition() {
    let node = Arc::new(crate::test_support::node_builder().build().await.unwrap());
    super::ensure_runtime_schemas(&node).await.unwrap();
    let conditions: [(Condition, bool); 5] = [
        (|| Filter::eq(call::STATUS, "stale"), false),
        (|| filed_under_session(NODE, "other"), false),
        (
            || filed_under_session(NODE, "held").and(Filter::eq(call::STATUS, "stale")),
            false,
        ),
        (|| Filter::eq(call::STATUS, "ready"), true),
        (
            || filed_under_session(NODE, "held").and(Filter::eq(call::STATUS, "ready")),
            true,
        ),
    ];
    for (index, (condition, met)) in conditions.into_iter().enumerate() {
        let doc = seeded(&node, &format!("rendered-{index}")).await;
        let neighbour = seeded(&node, &format!("neighbour-{index}")).await;
        run(
            &node,
            Update::doc(&doc, Input::new().set(call::STATUS, "written"))
                .filter(condition())
                .render(),
        )
        .await;
        let updated = if met { "written" } else { "ready" };
        assert_eq!(status(&node, &doc).await, updated, "update {index}");
        assert_eq!(status(&node, &neighbour).await, "ready", "update {index}");

        let doc = seeded(&node, &format!("deleted-{index}")).await;
        run(&node, Delete::doc(&doc).filter(condition()).render()).await;
        let kept = if met { Value::Null } else { json!("ready") };
        assert_eq!(status(&node, &doc).await, kept, "delete {index}");
        assert_eq!(status(&node, &neighbour).await, "ready", "delete {index}");
    }
    node.shutdown().await.unwrap();
}
