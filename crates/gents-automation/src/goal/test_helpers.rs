use gents_store::config_client::{ConfigAccess, NodePermission};
use gents_store::graphql::escape_graphql_string;

pub(crate) async fn grant_node_permissions(
    admin: &ConfigAccess,
    actor: &::identity::Did,
    permissions: impl IntoIterator<Item = NodePermission>,
) {
    for permission in permissions {
        admin
            .grant_node_permission(actor, permission)
            .await
            .unwrap();
    }
}

#[cfg(test)]
/// Goal rows carry document ACP, so their signed blocks are read as the
/// owning actor; the node's own caller holds no relation to them.
pub(crate) async fn verified_block_signer_did(
    node: &defra_node::Node,
    reader: &str,
    cid: &str,
) -> String {
    use gents_store::node_scope::ContextCalls as _;
    let (block, signature) = node
        .authorized_signed_block_bytes_by(cid, reader)
        .await
        .unwrap_or_else(|error| panic!("read {cid} as {reader}: {error:#}"));
    let block = defra_core::block::Block::from_dag_cbor(&block).expect("decode signed block");
    let signature =
        defra_core::block::Signature::from_dag_cbor(&signature).expect("decode block signature");
    db::block::verify::verified_signature_signer_did(&block, &signature)
        .unwrap_or_else(|error| panic!("verify {cid}: {error}"))
}

pub(crate) async fn update_goal_fields(
    access: &ConfigAccess,
    goal: &crate::goal::GoalDocument,
    fields: &str,
) {
    let doc_id = escape_graphql_string(&goal.doc_id);
    let response = access
        .write(
            "test.goal_fixture_fields",
            &format!(
                r#"mutation {{ update_Goal(filter: {{ _docID: {{ _eq: "{doc_id}" }} }}, input: {{ {fields} }}) {{ _docID }} }}"#
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        response["data"]["update_Goal"].as_array().map(Vec::len),
        Some(1),
    );
}
