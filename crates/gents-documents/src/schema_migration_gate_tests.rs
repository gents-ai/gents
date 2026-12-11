//! The schema migration gate on a real home: the agent holds exactly the
//! node permissions each case names, granted and revoked by the Node, and
//! the gate reads them in its own transaction. A patch that carries a
//! migration publishes only through the gate, for a User and for an Agent.

use gents_lean_vocab::families::identity_schema_migration_gate_admitted;
use gents_store::config_client::schema_gate::{SchemaCall, SchemaChangeError, SchemaPermission};
use gents_store::config_client::ConfigAccess;
use gents_store::identity::NodeIdentity as _;
use gents_store::node_extension::Extensions;
use serde_json::json;

use crate::test_support::SignedHome;

#[nuclei::test]
async fn admitted_matches_the_lean_model() {
    let home = SignedHome::start("schema-migration-gate", Extensions::none()).await;
    let binding = home.provision_agent().await;
    let agent = identity::Did::new(&binding.agent_did).unwrap();
    let node = home.node_access();
    let access = home.agent_access(&binding);
    let mut held = [true; 5];
    for permission in SchemaPermission::ALL {
        node.grant_node_permission(&agent, permission.node_permission())
            .await
            .unwrap();
    }
    for case in identity_schema_migration_gate_admitted::cases::<SchemaCall>() {
        let input = &case.input;
        let wanted = [
            input.get_collection,
            input.patch_collection,
            input.set_migration,
            input.add_lens,
            input.add_view,
        ];
        for (index, permission) in SchemaPermission::ALL.into_iter().enumerate() {
            if held[index] == wanted[index] {
                continue;
            }
            let permission = permission.node_permission();
            if wanted[index] {
                node.grant_node_permission(&agent, permission)
                    .await
                    .unwrap();
            } else {
                node.revoke_node_permission(&agent, permission)
                    .await
                    .unwrap();
            }
            held[index] = wanted[index];
        }
        case.check(access.schema_change_admitted(input.call).await.unwrap());
    }
}

/// A lens that yields each document it reads unchanged.
const IDENTITY_LENS: &str = r#"(module
  (import "lens" "next" (func $next (result i32)))
  (memory (export "memory") 1)
  (func (export "alloc") (param $size i32) (result i32) (i32.const 16))
  (func (export "transform") (result i32) (call $next)))"#;

async fn versions_of(node: &ConfigAccess, collection: &str) -> usize {
    node.collection_versions()
        .await
        .unwrap()
        .iter()
        .filter(|version| version["Name"] == collection)
        .count()
}

fn adding(collection: &str, field: &str) -> serde_json::Value {
    json!([{"op":"add","path":format!("/{collection}/Fields/-"),"value":{"Name":field,"Kind":"String"}}])
}

async fn patch_with_migration(
    access: &ConfigAccess,
    patch: serde_json::Value,
) -> Result<(), SchemaChangeError> {
    let modules = vec![lens::LensModule::from_bytes(
        wat::parse_str(IDENTITY_LENS).unwrap(),
    )];
    access
        .transact_schema(move |schema| {
            Box::pin(async move {
                schema
                    .patch_collection_with_migration(&patch, &modules)
                    .await
            })
        })
        .await
}

/// `actor`, holding the patch permission and not the migration one, patches
/// `collection` plainly; a patch carrying a migration is refused whole until
/// the Node grants the migration permission, and then publishes.
async fn a_migration_publishes_only_through_the_gate(
    node: &ConfigAccess,
    actor: &identity::Did,
    access: &ConfigAccess,
    collection: &str,
) {
    node.add_collection(&format!("type {collection} {{ body: String }}"))
        .await
        .unwrap();
    node.grant_node_permission(actor, SchemaPermission::PatchCollection.node_permission())
        .await
        .unwrap();
    node.revoke_node_permission(actor, SchemaPermission::SetMigration.node_permission())
        .await
        .unwrap();
    node.revoke_node_permission(actor, SchemaPermission::GetCollection.node_permission())
        .await
        .unwrap();
    let first = versions_of(node, collection).await;
    assert!(
        access
            .patch_collection_schema(collection, &adding(collection, "plain"))
            .await
            .is_err(),
        "a plain patch checks collections and must refuse without get-collection"
    );
    assert_eq!(versions_of(node, collection).await, first);

    node.grant_node_permission(
        actor,
        gents_store::config_client::NodePermission::CollectionGet,
    )
    .await
    .unwrap();
    access
        .patch_collection_schema(collection, &adding(collection, "plain"))
        .await
        .unwrap();
    let patched = versions_of(node, collection).await;
    assert_eq!(
        patched,
        first + 1,
        "a plain patch needs get-collection and patch-collection"
    );

    let refused = patch_with_migration(access, adding(collection, "migrated"))
        .await
        .unwrap_err();
    assert_eq!(
        SchemaChangeError::refused_in(&refused),
        Some(&[SchemaPermission::SetMigration][..]),
        "{refused}"
    );
    assert_eq!(
        versions_of(node, collection).await,
        patched,
        "a refused change publishes nothing"
    );

    node.grant_node_permission(actor, SchemaPermission::SetMigration.node_permission())
        .await
        .unwrap();
    node.revoke_node_permission(actor, SchemaPermission::GetCollection.node_permission())
        .await
        .unwrap();
    let missing_get = patch_with_migration(access, adding(collection, "migrated"))
        .await
        .unwrap_err();
    assert_eq!(
        SchemaChangeError::refused_in(&missing_get),
        Some(&[SchemaPermission::GetCollection][..]),
        "{missing_get}"
    );
    assert_eq!(
        versions_of(node, collection).await,
        patched,
        "a refused change without get-collection publishes nothing"
    );

    node.grant_node_permission(actor, SchemaPermission::GetCollection.node_permission())
        .await
        .unwrap();
    patch_with_migration(access, adding(collection, "migrated"))
        .await
        .unwrap();
    assert_eq!(versions_of(node, collection).await, patched + 1);
}

#[nuclei::test]
async fn a_migration_publishes_only_through_the_gate_for_a_user_and_an_agent() {
    let home = SignedHome::start("schema-migration-publication", Extensions::none()).await;
    let node = home.node_access();
    let user = identity::Did::new(home.user.did()).unwrap();
    let as_user = ConfigAccess::local_as(home.store.node.clone(), user.clone());
    a_migration_publishes_only_through_the_gate(&node, &user, &as_user, "UserGateNote").await;

    let binding = home.provision_agent().await;
    let agent = identity::Did::new(&binding.agent_did).unwrap();
    let as_agent = home.agent_access(&binding);
    a_migration_publishes_only_through_the_gate(&node, &agent, &as_agent, "AgentGateNote").await;
}
