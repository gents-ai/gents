use gents_protocol::schemas;

use super::common::fresh_node;
use crate::schema::catalog::{check_lineages, ensure_runtime, SchemaError};

/// A collection an earlier build registered before its current fields existed
/// is on an older lineage: preflight and startup refuse it alike, and neither
/// its schema nor its rows change.
#[nuclei::test]
async fn a_collection_from_before_its_current_fields_is_refused_without_conversion() {
    let node = fresh_node().await;
    let ids = schemas::HomePolicyIds::node_store();
    let sdl = ids.render(schemas::TASK);
    let older = sdl
        .lines()
        .filter(|line| !line.trim_start().starts_with("outcome_readers:"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_ne!(older, sdl);
    node.add_collection(&older).await.unwrap();
    let created = node
        .execute(
            r#"mutation {create_Task(input: {task_id: "retained", node_did: "owner"}) {_docID}}"#,
        )
        .await;
    assert!(!created.has_errors(), "{created:?}");
    let query = "{Task {_docID}}";
    let retained = node.execute(query).await.data;
    let before = node.get_all_collection_versions().await.unwrap();
    assert!(matches!(
        check_lineages(&before, ids),
        Err(SchemaError::UnknownLineage { ref collection, .. }) if collection == schemas::TASK_NAME
    ));
    assert!(matches!(
        ensure_runtime(node.as_ref()).await,
        Err(SchemaError::UnknownLineage { ref collection, .. }) if collection == schemas::TASK_NAME
    ));
    assert_eq!(
        serde_json::to_value(&before).unwrap(),
        serde_json::to_value(node.get_all_collection_versions().await.unwrap()).unwrap(),
    );
    assert_eq!(node.execute(query).await.data, retained);
    assert!(node.get_collection(schemas::NODE_NAME).unwrap().is_none());
    node.shutdown().await.expect("shut down test node");
}

#[nuclei::test]
async fn health_schema_without_its_scoped_key_is_refused_with_all_observations_intact() {
    use crate::config_client::ConfigAccess;
    use crate::schema::catalog::validate_existing_schema;

    let node = fresh_node().await;
    let ids = schemas::HomePolicyIds::node_store();
    let sdl = ids.render(schemas::TOOL_SERVICE_HEALTH_STATE);
    let older = sdl.replace(
        r#" @index(fields: ["node_did", "service_id"], unique: true)"#,
        "",
    );
    assert_ne!(sdl, older);
    node.add_collection(&older).await.unwrap();

    let access = ConfigAccess::local(node.clone());
    access
        .write(
            "test.seed_old_health",
            r#"mutation {
                a: create_ToolServiceHealthState(input: {node_did: "node-a", service_id: "one", endpoint: "a"}) { _docID }
                b: create_ToolServiceHealthState(input: {node_did: "node-a", service_id: "one", endpoint: "b"}) { _docID }
                other: create_ToolServiceHealthState(input: {node_did: "node-b", service_id: "one", endpoint: "c"}) { _docID }
            }"#,
        )
        .await
        .unwrap();

    let read = "{ ToolServiceHealthState(order: {endpoint: ASC}) { _docID node_did service_id endpoint } }";
    let before = access.execute(read).await.unwrap();
    assert_eq!(
        before["data"]["ToolServiceHealthState"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    for result in [
        validate_existing_schema(node.as_ref(), ids).await,
        ensure_runtime(node.as_ref()).await,
    ] {
        assert!(
            matches!(
                result,
                Err(SchemaError::MissingRequiredUniqueIndex { ref collection })
                    if collection == schemas::TOOL_SERVICE_HEALTH_STATE_NAME
            ),
            "{result:?}"
        );
        assert_eq!(access.execute(read).await.unwrap(), before);
        assert!(node.get_collection(schemas::NODE_NAME).unwrap().is_none());
    }
    node.shutdown().await.expect("shut down test node");
}
