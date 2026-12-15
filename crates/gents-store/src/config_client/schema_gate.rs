//! The node permissions a schema change that carries a lens requires (Lean
//! `Identity.SchemaMigrationGate`), and the owners that make such a change.
//! The gate reads every permission in the transaction that makes the change,
//! so a revocation that commits before that transaction is never lost to an
//! earlier read (`a_gate_read_before_the_transaction_loses_a_revocation`).
//! A patch that carries a migration is made only here: the node's raw patch
//! adapter takes none.

use std::sync::{Arc, Mutex as StdMutex};

use acp::nac::NodePermission;
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::write_telemetry::ConflictSource;
use super::{graphql, retry, ConfigAccess, ConfigClientError, ConfigRead};
use crate::node_scope::{SchemaTxn, TxnMutationGuard};

type ErasedSchemaChange =
    Box<dyn for<'c> FnOnce(&'c SchemaChange<'c>) -> BoxFuture<'c, bool> + Send>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SchemaCall {
    Patch,
    PatchWithMigration,
    SetMigration,
    View,
    ViewWithLens,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SchemaPermission {
    GetCollection,
    PatchCollection,
    SetMigration,
    AddLens,
    AddView,
}

impl SchemaPermission {
    pub const ALL: [Self; 5] = [
        Self::GetCollection,
        Self::PatchCollection,
        Self::SetMigration,
        Self::AddLens,
        Self::AddView,
    ];

    pub fn node_permission(self) -> NodePermission {
        match self {
            Self::GetCollection => NodePermission::CollectionGet,
            Self::PatchCollection => NodePermission::CollectionPatch,
            Self::SetMigration => NodePermission::MigrationSet,
            Self::AddLens => NodePermission::LensCreate,
            Self::AddView => NodePermission::ViewAdd,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::GetCollection => "get-collection",
            Self::PatchCollection => "patch-collection",
            Self::SetMigration => "set-migration",
            Self::AddLens => "add-lens",
            Self::AddView => "add-view",
        }
    }
}

fn defra_checks(call: SchemaCall) -> Vec<SchemaPermission> {
    match call {
        SchemaCall::Patch | SchemaCall::PatchWithMigration => {
            vec![SchemaPermission::PatchCollection]
        }
        SchemaCall::SetMigration => vec![SchemaPermission::SetMigration],
        SchemaCall::View => vec![SchemaPermission::AddView],
        SchemaCall::ViewWithLens => vec![SchemaPermission::AddLens, SchemaPermission::AddView],
    }
}

/// What Gents requires before it makes `call`.
pub fn required(call: SchemaCall) -> Vec<SchemaPermission> {
    match call {
        SchemaCall::Patch => vec![
            SchemaPermission::GetCollection,
            SchemaPermission::PatchCollection,
        ],
        SchemaCall::PatchWithMigration => vec![
            SchemaPermission::GetCollection,
            SchemaPermission::PatchCollection,
            SchemaPermission::SetMigration,
        ],
        SchemaCall::View => vec![SchemaPermission::GetCollection, SchemaPermission::AddView],
        SchemaCall::ViewWithLens => vec![
            SchemaPermission::GetCollection,
            SchemaPermission::AddLens,
            SchemaPermission::AddView,
        ],
        call => defra_checks(call),
    }
}

pub fn admitted<F>(call: SchemaCall, held: F) -> bool
where
    F: Fn(SchemaPermission) -> bool,
{
    required(call).into_iter().all(held)
}

#[derive(Debug, thiserror::Error)]
pub enum SchemaChangeError {
    #[error(
        "this {call:?} schema change needs node permissions the caller does not hold: {missing:?}"
    )]
    Refused {
        call: SchemaCall,
        missing: Vec<SchemaPermission>,
    },
    #[error(fmt = gents_protocol::error_chain::held)]
    View(#[from] super::SchemaViewError),
    #[error(
        "the schema transaction was poisoned by a refused or unfinished change and was discarded"
    )]
    Poisoned,
    #[error(fmt = gents_protocol::error_chain::held)]
    Client(#[from] ConfigClientError),
}

impl From<defra_node::Error> for SchemaChangeError {
    fn from(error: defra_node::Error) -> Self {
        Self::Client(retry::native_operation_error(error))
    }
}

impl super::TransactionFailure for SchemaChangeError {
    fn config_client_error(&self) -> Option<&ConfigClientError> {
        match self {
            Self::Client(error) => Some(error),
            Self::View(super::SchemaViewError::ConfigClient(error)) => Some(error),
            Self::View(super::SchemaViewError::Permission(error)) => error.config_client_error(),
            Self::Refused { .. } | Self::View(_) | Self::Poisoned => None,
        }
    }
}

impl SchemaChangeError {
    /// The permissions the gate found missing, if `error` is its refusal.
    pub fn refused_in<'e>(
        error: &'e (dyn std::error::Error + 'static),
    ) -> Option<&'e [SchemaPermission]> {
        match gents_protocol::error_chain::find_source::<Self>(error)? {
            Self::Refused { missing, .. } => Some(missing),
            Self::View(_) | Self::Poisoned | Self::Client(_) => None,
        }
    }
}

/// `lens` as DefraDB's `model.Lens` carries it.
fn lens_json(modules: &[lens::LensModule]) -> Result<Value, ConfigClientError> {
    Ok(json!({"Lenses": serde_json::to_value(modules)?}))
}

/// A view created with the lens it reads through.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LensBackedView {
    pub lens_id: Option<String>,
    pub versions: Vec<Value>,
}

/// One schema change in a DefraDB transaction its actor owns
/// ([`ConfigAccess::transact_schema`]): the gate reads each permission in it
/// and every change commits with it or not at all.
pub struct SchemaChange<'n> {
    txn: SchemaTxn<'n>,
}

impl SchemaChange<'_> {
    /// Admits `call` when this transaction's actor holds every permission
    /// it requires, each read in this transaction.
    pub async fn gate(&self, call: SchemaCall) -> Result<(), SchemaChangeError> {
        let mut held = Vec::new();
        for permission in required(call) {
            match self
                .txn
                .check_node_access(permission.node_permission())
                .await
            {
                Ok(()) => held.push(permission),
                Err(query::error::QueryError::Transaction(query::TransactionError::Operation(
                    message,
                ))) if gents_protocol::database_error::is_node_access_refusal_message(&message) => {
                }
                Err(error) => return Err(defra_node::Error::Query(error).into()),
            }
        }
        if admitted(call, |permission| held.contains(&permission)) {
            return Ok(());
        }
        Err(SchemaChangeError::Refused {
            call,
            missing: required(call)
                .into_iter()
                .filter(|permission| !held.contains(permission))
                .collect(),
        })
    }

    /// Patches a collection inside this transaction once the gate admits
    /// `SchemaCall::Patch` (`get-collection` and `patch-collection`) and the
    /// resulting active views satisfy `SchemaView.changeRefusal`.
    pub async fn patch_collection(&self, patch: &Value) -> Result<(), SchemaChangeError> {
        let guard: TxnMutationGuard<'_, '_> = self.txn.arm_mutation();
        self.gate(SchemaCall::Patch).await?;
        let before = self.txn.collections().await?;
        let patch = serde_json::to_string(patch).map_err(ConfigClientError::from)?;
        self.txn.patch_collection(&patch).await?;
        #[cfg(any(test, feature = "test-fixtures"))]
        crate::test_support::paused_transaction::observe_schema_stage(
            crate::test_support::paused_transaction::SCHEMA_AFTER_PATCH_STAGE,
        )
        .await;
        let after = self.txn.collections().await?;
        super::schema_view::check_change_over(&before, &after)?;
        guard.disarm();
        Ok(())
    }

    /// Patches a collection with `modules` as the migration to the version
    /// the patch adds, once the gate admits a patch that carries one and the
    /// resulting active views satisfy `SchemaView.changeRefusal`.
    pub async fn patch_collection_with_migration(
        &self,
        patch: &Value,
        modules: &[lens::LensModule],
    ) -> Result<(), SchemaChangeError> {
        let guard: TxnMutationGuard<'_, '_> = self.txn.arm_mutation();
        self.gate(SchemaCall::PatchWithMigration).await?;
        let before = self.txn.collections().await?;
        let patch = serde_json::to_string(patch).map_err(ConfigClientError::from)?;
        let migration = lens_json(modules)?;
        self.txn
            .patch_collection_with_migration(&patch, &migration)
            .await?;
        #[cfg(any(test, feature = "test-fixtures"))]
        crate::test_support::paused_transaction::observe_schema_stage(
            crate::test_support::paused_transaction::SCHEMA_AFTER_PATCH_STAGE,
        )
        .await;
        let after = self.txn.collections().await?;
        super::schema_view::check_change_over(&before, &after)?;
        guard.disarm();
        Ok(())
    }

    /// Registers `modules` as one lens and returns its content ID. DefraDB
    /// checks `add-lens`.
    async fn add_lens(&self, modules: &[lens::LensModule]) -> Result<String, SchemaChangeError> {
        let lens = lens_json(modules)?;
        Ok(self.txn.add_lens(&lens).await?)
    }

    /// Creates the views `sdl` defines over `query`, read through the lens of
    /// `modules` when there is one: refused views are rejected before creating
    /// any lens or view, and no lens is left registered by a view that failed.
    pub async fn add_lens_backed_view(
        &self,
        query: &str,
        sdl: &str,
        modules: Option<&[lens::LensModule]>,
    ) -> Result<LensBackedView, SchemaChangeError> {
        let call = if modules.is_some() {
            SchemaCall::ViewWithLens
        } else {
            SchemaCall::View
        };
        let guard: TxnMutationGuard<'_, '_> = self.txn.arm_mutation();
        self.gate(call).await?;
        let live = self.txn.collections().await?;
        super::schema_view::check_view_over(&live, query, sdl)?;
        let lens_id = match modules {
            Some(modules) => Some(self.add_lens(modules).await?),
            None => None,
        };
        #[cfg(any(test, feature = "test-fixtures"))]
        crate::test_support::paused_transaction::observe_schema_stage(
            crate::test_support::paused_transaction::SCHEMA_AFTER_LENS_STAGE,
        )
        .await;
        let versions = self.txn.add_view(query, sdl, lens_id.as_deref()).await?;
        guard.disarm();
        Ok(LensBackedView {
            lens_id,
            versions: versions
                .into_iter()
                .map(serde_json::to_value)
                .collect::<Result<_, _>>()
                .map_err(ConfigClientError::from)?,
        })
    }
}

/// Document reads in the schema change's own transaction, as its actor reads
/// them: what a caller fences the change on commits with it or aborts it.
#[async_trait::async_trait]
impl ConfigRead for SchemaChange<'_> {
    async fn execute_read(&self, document: &str) -> Result<Value, ConfigClientError> {
        self.execute_read_with_variables(document, &json!({})).await
    }

    async fn execute_read_with_variables(
        &self,
        document: &str,
        variables: &Value,
    ) -> Result<Value, ConfigClientError> {
        graphql::ensure_query_document(document)?;
        if !variables.is_object() {
            return Err(ConfigClientError::VariablesNotObject);
        }
        let response = self.txn.query(document, variables).await;
        if response.is_transaction_conflict() {
            return Err(retry::transaction_conflict(ConflictSource::StructuredCode));
        }
        if response.has_errors() {
            return Err(ConfigClientError::EmbeddedGraphqlErrors {
                errors: response.errors,
            });
        }
        Ok(crate::graphql::into_data_envelope(response.data))
    }
}

impl ConfigAccess {
    /// Runs `change` in one DefraDB transaction this access's actor begins
    /// and owns, committing it when `change` succeeds and discarding it
    /// otherwise; `change` fails with its own error, which carries any
    /// refusal of its own beside the gate's. A conflict is the typed
    /// `TransactionConflict`, repeatable only when the commit was aborted; a
    /// commit that failed otherwise is not known to have aborted.
    ///
    /// The change runs on a task of its own: dropping the returned future
    /// does not cancel it, and it commits or discards as above. Its caller
    /// learns nothing of a change whose future it dropped, so an effect it
    /// owes after a commit is recovered by a later call, not by this one.
    pub async fn transact_schema<T, E, F>(&self, change: F) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<SchemaChangeError> + Send + 'static,
        F: for<'c> FnOnce(&'c SchemaChange<'c>) -> BoxFuture<'c, Result<T, E>> + Send + 'static,
    {
        let slot = Arc::new(StdMutex::new(None::<Result<T, E>>));
        let slot_for_task = Arc::clone(&slot);
        self.transact_schema_erased(Box::new(move |schema| {
            Box::pin(async move {
                let result = change(schema).await;
                let ok = result.is_ok();
                *slot_for_task
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(result);
                ok
            })
        }))
        .await
        .map_err(E::from)?;
        let result = slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            .expect("schema change stores callback result before completion");
        result
    }

    #[inline(never)]
    async fn transact_schema_erased(
        &self,
        change: ErasedSchemaChange,
    ) -> Result<(), SchemaChangeError> {
        let Self::Local(local) = self else {
            return Err(ConfigClientError::EmbeddedAccessRequired.into());
        };
        let window = self.schema_change_window().await;
        let context = local.request_context();
        local
            .run_owned(move |node| async move {
                let _window = window;
                let schema = SchemaChange {
                    txn: SchemaTxn::begin(&node, &context).await?,
                };
                if change(&schema).await {
                    if !schema.txn.is_poisoned() {
                        schema
                            .txn
                            .commit()
                            .await
                            .map_err(retry::native_commit_error)?;
                        Ok(())
                    } else {
                        if let Err(discarded) = schema.txn.discard().await {
                            tracing::warn!(%discarded, "a poisoned schema change was not discarded");
                        }
                        Err(SchemaChangeError::Poisoned)
                    }
                } else {
                    if let Err(discarded) = schema.txn.discard().await {
                        tracing::warn!(%discarded, "a refused schema change was not discarded");
                    }
                    Ok(())
                }
            })
            .await
    }

    /// Whether the gate admits `call` for this access's actor now: what an
    /// install shows before it asks for the change.
    pub async fn schema_change_admitted(
        &self,
        call: SchemaCall,
    ) -> Result<bool, SchemaChangeError> {
        let gated: Result<(), SchemaChangeError> = self
            .transact_schema(move |schema| Box::pin(async move { schema.gate(call).await }))
            .await;
        match gated {
            Ok(()) => Ok(true),
            Err(SchemaChangeError::Refused { .. }) => Ok(false),
            Err(error) => Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use super::*;
    use crate::node_extension::Extensions;
    use crate::test_support::paused_transaction::{
        PausedSendTransaction, SCHEMA_AFTER_LENS_STAGE, SCHEMA_AFTER_PATCH_STAGE,
    };
    use crate::test_support::{TestStore, IDENTITY_LENS_WASM};

    #[test]
    fn required_replays_the_model() {
        gents_lean_vocab::families::identity_schema_migration_gate_required::replay::<
            SchemaCall,
            SchemaPermission,
        >(|input| required(input.call));
    }

    #[nuclei::test]
    async fn cancelled_or_leaked_mutation_guards_poison_schema_txn() {
        static PATCH: OnceLock<Value> = OnceLock::new();
        static MODULES: OnceLock<Vec<lens::LensModule>> = OnceLock::new();
        let patch = PATCH.get_or_init(|| {
            json!([{"op": "add", "path": "/Book/Fields/-", "value": {"Name": "isbn", "Kind": "String"}}])
        });
        let modules =
            MODULES.get_or_init(|| vec![lens::LensModule::from_bytes(IDENTITY_LENS_WASM.to_vec())]);

        let store = TestStore::start("schema-txn-poison-guard", Extensions::none()).await;
        let owner_did: identity::Did = store.node.node_identity_did().unwrap().parse().unwrap();
        let owner = ConfigAccess::local_as(store.node.clone(), owner_did.clone());
        owner
            .add_collection("type Book { title: String }")
            .await
            .unwrap();
        let initial_versions = owner.collection_versions().await.unwrap().len();

        let dropped_patch = owner
            .transact_schema(move |schema| {
                Box::pin(async move {
                    let mut paused = PausedSendTransaction::named_attempts(
                        &[SCHEMA_AFTER_PATCH_STAGE],
                        schema.patch_collection_with_migration(patch, modules),
                    );
                    assert!(
                        paused.advance().await,
                        "paused after staging migration patch"
                    );
                    drop(paused);
                    Ok::<(), SchemaChangeError>(())
                })
            })
            .await
            .unwrap_err();
        assert!(
            matches!(dropped_patch, SchemaChangeError::Poisoned),
            "{dropped_patch:?}"
        );
        assert_eq!(
            owner.collection_versions().await.unwrap().len(),
            initial_versions
        );

        let dropped_lens = owner
            .transact_schema(move |schema| {
                Box::pin(async move {
                    let mut paused = PausedSendTransaction::named_attempts(
                        &[SCHEMA_AFTER_LENS_STAGE],
                        schema.add_lens_backed_view(
                            "Book { title }",
                            "type BookView @materialized(if: false) { title: String }",
                            Some(modules),
                        ),
                    );
                    assert!(paused.advance().await, "paused after registering lens");
                    drop(paused);
                    Ok::<(), SchemaChangeError>(())
                })
            })
            .await
            .unwrap_err();
        assert!(
            matches!(dropped_lens, SchemaChangeError::Poisoned),
            "{dropped_lens:?}"
        );
        assert!(owner
            .collection_version("BookView")
            .await
            .unwrap()
            .is_none());
        assert!(store
            .node
            .with_identity(owner_did)
            .list_lenses()
            .await
            .unwrap()
            .is_empty());

        let leaked_guard = owner
            .transact_schema(move |schema| {
                Box::pin(async move {
                    let mut paused = PausedSendTransaction::named_attempts(
                        &[SCHEMA_AFTER_PATCH_STAGE],
                        schema.patch_collection_with_migration(patch, modules),
                    );
                    assert!(paused.advance().await, "paused before disarming guard");
                    std::mem::forget(paused);
                    Ok::<(), SchemaChangeError>(())
                })
            })
            .await
            .unwrap_err();
        assert!(
            matches!(leaked_guard, SchemaChangeError::Poisoned),
            "{leaked_guard:?}"
        );
        assert_eq!(
            owner.collection_versions().await.unwrap().len(),
            initial_versions
        );
    }
}
