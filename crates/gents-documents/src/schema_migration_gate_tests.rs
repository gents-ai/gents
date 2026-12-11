//! The schema migration gate on a real home: the agent holds exactly the
//! node permissions each case names, granted and revoked by the Node, and
//! the gate reads them in its own transaction. A patch that carries a
//! migration publishes only through the gate, for a User and for an Agent.

use std::sync::OnceLock;

use gents_lean_vocab::families::{
    identity_schema_migration_gate_admitted, identity_schema_migration_gate_txn_commits,
};
use gents_store::config_client::schema_gate::{SchemaCall, SchemaChangeError, SchemaPermission};
use gents_store::config_client::{ConfigAccess, ConfigClientError};
use gents_store::identity::NodeIdentity as _;
use gents_store::node_extension::Extensions;
use gents_store::test_support::paused_transaction::{
    PausedSendTransaction, SCHEMA_AFTER_PATCH_STAGE,
};
use gents_store::test_support::IDENTITY_LENS_WASM;
use serde_json::{json, Value};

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
    let modules = vec![lens::LensModule::from_bytes(IDENTITY_LENS_WASM.to_vec())];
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
    let missing_plain_get = access
        .patch_collection_schema(collection, &adding(collection, "plain"))
        .await
        .unwrap_err();
    assert_eq!(
        SchemaChangeError::refused_in(&missing_plain_get),
        Some(&[SchemaPermission::GetCollection][..]),
        "{missing_plain_get}"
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

#[nuclei::test]
async fn txn_commits_matches_the_lean_model() {
    static PATCH: OnceLock<Value> = OnceLock::new();
    static MODULES: OnceLock<Vec<lens::LensModule>> = OnceLock::new();
    let patch = PATCH.get_or_init(|| adding("TxnGateNote", "migrated"));
    let modules =
        MODULES.get_or_init(|| vec![lens::LensModule::from_bytes(IDENTITY_LENS_WASM.to_vec())]);

    let home = SignedHome::start("schema-migration-txn-commits", Extensions::none()).await;
    let node = home.node_access();
    let binding = home.provision_agent().await;
    let agent = identity::Did::new(&binding.agent_did).unwrap();
    let access = home.agent_access(&binding);
    node.add_collection("type TxnGateNote { body: String }")
        .await
        .unwrap();
    for permission in SchemaPermission::ALL {
        node.grant_node_permission(&agent, permission.node_permission())
            .await
            .unwrap();
    }

    // Swallowing a gate refusal inside `transact_schema` still poisons the txn.
    node.revoke_node_permission(&agent, SchemaPermission::SetMigration.node_permission())
        .await
        .unwrap();
    let swallowed_gate = access
        .transact_schema(move |schema| {
            Box::pin(async move {
                let refused = schema
                    .patch_collection_with_migration(patch, modules)
                    .await
                    .unwrap_err();
                assert!(matches!(refused, SchemaChangeError::Refused { .. }));
                Ok::<(), SchemaChangeError>(())
            })
        })
        .await
        .unwrap_err();
    assert!(
        matches!(swallowed_gate, SchemaChangeError::Poisoned),
        "{swallowed_gate:?}"
    );
    assert_eq!(versions_of(&node, "TxnGateNote").await, 1);
    node.grant_node_permission(&agent, SchemaPermission::SetMigration.node_permission())
        .await
        .unwrap();

    for case in identity_schema_migration_gate_txn_commits::cases() {
        let input = &case.input;
        let before = versions_of(&node, "TxnGateNote").await;
        let outcome = access
            .transact_schema({
                let (unverified, poisoned, callback_ok) =
                    (input.unverified, input.poisoned, input.callback_ok);
                move |schema| {
                    Box::pin(async move {
                        if poisoned {
                            let mut paused = PausedSendTransaction::named_attempts(
                                &[SCHEMA_AFTER_PATCH_STAGE],
                                schema.patch_collection_with_migration(patch, modules),
                            );
                            assert!(paused.advance().await);
                            drop(paused);
                        }
                        if unverified {
                            let mut paused = PausedSendTransaction::named_attempts(
                                &[SCHEMA_AFTER_PATCH_STAGE],
                                schema.patch_collection_with_migration(patch, modules),
                            );
                            assert!(paused.advance().await);
                            std::mem::forget(paused);
                        }
                        if !poisoned && !unverified && callback_ok {
                            schema
                                .patch_collection_with_migration(patch, modules)
                                .await?;
                        }
                        if callback_ok {
                            Ok(())
                        } else {
                            Err(SchemaChangeError::from(
                                ConfigClientError::VariablesNotObject,
                            ))
                        }
                    })
                }
            })
            .await;
        let after = versions_of(&node, "TxnGateNote").await;
        let committed = after > before;
        assert_eq!(
            outcome.is_ok(),
            committed,
            "case ({}, {}, {}): outcome={outcome:?}",
            input.unverified,
            input.poisoned,
            input.callback_ok
        );
        case.check(committed);
    }
}
