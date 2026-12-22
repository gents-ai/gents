use std::time::Duration;

use super::error::{ConfigClientError, TransactionConflict};
use super::write_telemetry::ConflictSource;
use crate::graphql::GraphqlResponseError;

pub(super) const RECEIPT_WRITE_MAX_RETRIES: u32 = 4;
/// `Background.receiptContentionAttempts`: outlasts each running child's two
/// session-scoped commits (`complete_delivery` + `enqueue_background_completion`)
/// and the one lease renewal that can commit while a call's attempts run.
/// Bounded retry, not a progress guarantee.
pub(super) const REQUEST_SIBLING_MAX_ATTEMPTS: u32 =
    2 * gents_protocol::job::MAX_BACKGROUNDED_TOOLS_PER_PARENT as u32 + 2;

/// Exposes the DefraDB access error a transaction callback failed with, so the
/// transaction owner classifies conflicts and storage failures by type. A
/// caller error that wraps [`ConfigClientError`] or [`GraphqlResponseError`]
/// returns it here by matching its own variants; erased (`anyhow` or boxed)
/// callback errors are searched by [`access_error_in`].
pub trait TransactionFailure {
    fn config_client_error(&self) -> Option<&ConfigClientError>;

    /// [`ConfigClientError::is_permission_denied`] for the access error this
    /// failure carries; a failure without one is not a denial.
    fn permission_denied(&self) -> bool {
        self.config_client_error()
            .is_some_and(ConfigClientError::is_permission_denied)
    }

    /// The note of the callback's request to run the transaction again
    /// ([`ConfigClientError::RerunRequested`]). An owner enum that carries
    /// an erased error answers from that error's whole `source()` chain.
    fn rerun_requested(&self) -> Option<&super::RerunNote> {
        self.config_client_error()
            .and_then(ConfigClientError::rerun_note)
    }
}

impl TransactionFailure for ConfigClientError {
    fn config_client_error(&self) -> Option<&ConfigClientError> {
        Some(self)
    }
}

impl TransactionFailure for GraphqlResponseError {
    fn config_client_error(&self) -> Option<&ConfigClientError> {
        match self {
            GraphqlResponseError::Access(error) => Some(error),
            _ => None,
        }
    }
}

impl<T> TransactionFailure for Box<T>
where
    T: TransactionFailure,
{
    fn config_client_error(&self) -> Option<&ConfigClientError> {
        (**self).config_client_error()
    }

    fn rerun_requested(&self) -> Option<&super::RerunNote> {
        (**self).rerun_requested()
    }
}

impl TransactionFailure for Box<dyn std::error::Error + Send + Sync> {
    fn config_client_error(&self) -> Option<&ConfigClientError> {
        access_error_in(self.as_ref())
    }

    fn rerun_requested(&self) -> Option<&super::RerunNote> {
        super::RerunRequest::note_in(self.as_ref())
    }
}

/// The first access owner in an erased error's chain
/// (`AccessClassification.Error.erased`).
pub(super) fn access_error_in<'a>(
    error: &'a (dyn std::error::Error + 'static),
) -> Option<&'a ConfigClientError> {
    gents_protocol::error_chain::find_map_source(error, access_owner)
}

/// Lean `AccessClassification.storeTransientClassified`: transient store
/// classification owned by [`ConfigClientError`] on an erased error chain.
pub fn transient_store_class_in(
    error: &(dyn std::error::Error + 'static),
) -> super::StoreTransientClass {
    access_error_in(error).map_or(
        super::StoreTransientClass::NotTransient,
        ConfigClientError::transient_store_class,
    )
}

/// Whether an erased error carries a transient store timeout or contention
/// failure owned by [`ConfigClientError`].
pub fn is_transient_store_failure_in(error: &(dyn std::error::Error + 'static)) -> bool {
    transient_store_class_in(error).is_transient()
}

/// The permanently tombstoned DefraDB `_docID` carried by an erased error's
/// [`ConfigClientError`] source chain, if the write collided with one.
pub fn deleted_document_id_in<'a>(error: &'a (dyn std::error::Error + 'static)) -> Option<&'a str> {
    access_error_in(error).and_then(ConfigClientError::deleted_document_id)
}

/// Whether an erased error carries a permission denial owned by
/// [`ConfigClientError`].
pub fn is_permission_denied_in(error: &(dyn std::error::Error + 'static)) -> bool {
    access_error_in(error).is_some_and(ConfigClientError::is_permission_denied)
}

/// The access error `cause` carries when it is an access owner, held directly
/// or through a box. Both owners wrap each other transparently, so each is
/// asked for its access error rather than found by `source()` alone. No other
/// owner is asked: a variant of another owner that holds an access error
/// exposes it as its `#[source]` (`AccessClassification.Chain.exposed`), since
/// a transparent variant would take it off the chain.
pub(crate) fn access_owner<'a>(
    cause: &'a (dyn std::error::Error + 'static),
) -> Option<&'a ConfigClientError> {
    use gents_protocol::error_chain::as_owner;
    as_owner::<ConfigClientError>(cause)
        .and_then(TransactionFailure::config_client_error)
        .or_else(|| as_owner::<GraphqlResponseError>(cause)?.config_client_error())
}

/// Whether the native node reported `error` as a transaction it aborted
/// because another committed first.
#[cfg(feature = "embedded-node")]
pub(super) fn is_native_conflict(error: &defra_node::Error) -> bool {
    match error {
        defra_node::Error::TransactionConflict(_)
        | defra_node::Error::Query(query::error::QueryError::TransactionConflict(_))
        | defra_node::Error::Transaction(query::TransactionError::Conflict(_)) => true,
        defra_node::Error::Db(error) => error.is_txn_conflict(),
        _ => false,
    }
}

/// A native call's failure inside a transaction its caller owns: a lost race
/// is the typed conflict, anything else the node's own error.
#[cfg(feature = "embedded-node")]
pub(super) fn native_operation_error(error: defra_node::Error) -> ConfigClientError {
    if is_native_conflict(&error) {
        transaction_conflict(ConflictSource::TypedError)
    } else {
        error.into()
    }
}

/// A native commit's failure: a conflict aborted the transaction, so it may
/// be repeated; any other failed commit is not known to have aborted and is
/// never repeated (Lean `TransactionReplay.clientMayRepeat`).
#[cfg(feature = "embedded-node")]
pub(super) fn native_commit_error(error: defra_node::Error) -> ConfigClientError {
    if is_native_conflict(&error) {
        transaction_conflict_with_detail(ConflictSource::TypedError, error.to_string())
    } else {
        ConfigClientError::CommitTransaction {
            source: crate::node_scope::transaction_error(error),
        }
    }
}

pub(super) fn transaction_conflict(origin: ConflictSource) -> ConfigClientError {
    ConfigClientError::TransactionConflict(TransactionConflict {
        origin,
        repeatable: true,
        detail: None,
    })
}

pub(super) fn transaction_conflict_with_detail(
    origin: ConflictSource,
    detail: String,
) -> ConfigClientError {
    ConfigClientError::TransactionConflict(TransactionConflict {
        origin,
        repeatable: true,
        detail: Some(detail),
    })
}

pub(super) fn classified_transaction_conflict<E>(error: &E) -> Option<ConflictSource>
where
    E: TransactionFailure + ?Sized,
{
    error.config_client_error()?.transaction_conflict()
}

impl ConfigClientError {
    /// External premise: the pinned DefraDB mutation adapter reports an
    /// inaccessible or missing document with this shared GraphQL message and
    /// no structured error code.
    /// Both cases are permanent for this attempted write, not storage failures,
    /// and the adapter does not say which one occurred.
    pub fn is_missing_or_denied_write(&self) -> bool {
        match self {
            ConfigClientError::EmbeddedGraphqlErrors { errors } => {
                !errors.is_empty()
                    && errors.iter().all(|item| {
                        item.message == gents_protocol::database_error::DOCUMENT_MISSING_OR_DENIED
                    })
            }
            _ => self.database_failure().is_some_and(
                gents_protocol::database_error::GraphqlFailure::is_missing_or_denied_write,
            ),
        }
    }

    /// The access policy refused a create to its creator, whichever owner
    /// carried DefraDB's answer.
    pub fn is_create_refused(&self) -> bool {
        match self {
            ConfigClientError::EmbeddedGraphqlErrors { errors } => errors.iter().any(|item| {
                gents_protocol::database_error::is_create_refusal_message(&item.message)
            }),
            ConfigClientError::Response(GraphqlResponseError::Access(error))
            | ConfigClientError::StorageFailure(error)
            | ConfigClientError::HttpQuery { source: error, .. } => error.is_create_refused(),
            _ => self
                .database_failure()
                .is_some_and(gents_protocol::database_error::GraphqlFailure::is_create_refusal),
        }
    }

    /// External premise: the pinned DefraDB execution layer reports permanent
    /// document identity and unique-index constraint rejections as unstructured
    /// `QueryError::Execution` GraphQL errors (`"a document with the given ID
    /// already exists..."`, `"a document with the given ID has been deleted..."`,
    /// `"can not index a doc's field(s) that violates unique index..."`), and
    /// marks invalid GraphQL requests with `is_invalid_request()` (excluding
    /// `DELEGATION_OUTSIDE_WINDOW`, which is recovered as a credential refusal).
    /// None of these are transient storage failures.
    pub fn is_permanent_write_rejection(&self) -> bool {
        let is_constraint_message = |message: &str| {
            message == "document not found: document not found or not authorized to access"
                || message.starts_with("a document with the given ID already exists")
                || message.starts_with("a document with the given ID has been deleted")
                || message.starts_with("can not index a doc's field(s) that violates unique index")
        };
        match self {
            ConfigClientError::Query(error) => {
                matches!(error.as_ref(), query::error::QueryError::DocumentDeleted(_))
            }
            ConfigClientError::EmbeddedGraphqlErrors { errors } => {
                !errors.is_empty()
                    && errors.iter().all(|item| {
                        item.code() == Some(query::executor::DOCUMENT_DELETED_ERROR_CODE)
                            || is_constraint_message(&item.message)
                            || (item.is_invalid_request()
                                && item.code()
                                    != Some(
                                        gents_protocol::delegation_audience::DELEGATION_OUTSIDE_WINDOW_CODE,
                                    ))
                    })
            }
            ConfigClientError::Response(GraphqlResponseError::Access(error))
            | ConfigClientError::StorageFailure(error)
            | ConfigClientError::HttpQuery { source: error, .. } => {
                error.is_permanent_write_rejection()
            }
            _ => self.database_failure().is_some_and(|failure| {
                let entries = failure.error_entries();
                !entries.is_empty()
                    && !failure.is_delegation_outside_window()
                    && entries.iter().all(|(code, message)| {
                        *code == Some(gents_protocol::database_error::DOCUMENT_DELETED_CODE)
                            || is_constraint_message(message)
                    })
            }),
        }
    }

    /// External premise: pinned DefraDB reports a write colliding with a
    /// permanently tombstoned content-addressed `_docID` via
    /// `QueryError::DocumentDeleted(doc_id)` or GraphQL error code
    /// `DOCUMENT_DELETED` alongside the message
    /// `"a document with the given ID has been deleted. DocID: <doc_id>"`;
    /// over GraphQL, `<doc_id>` is carried only in that message suffix.
    pub fn deleted_document_id<'a>(&'a self) -> Option<&'a str> {
        const DELETED_PREFIX: &str = "a document with the given ID has been deleted. DocID: ";
        let extract = |code: Option<&str>, message: &'a str| -> Option<&'a str> {
            let is_deleted = code == Some(gents_protocol::database_error::DOCUMENT_DELETED_CODE)
                || message.starts_with(DELETED_PREFIX);
            if !is_deleted {
                return None;
            }
            message
                .starts_with(DELETED_PREFIX)
                .then(|| message[DELETED_PREFIX.len()..].trim())
                .filter(|id| !id.is_empty())
        };
        match self {
            ConfigClientError::Query(error) => match error.as_ref() {
                query::error::QueryError::DocumentDeleted(doc_id) if !doc_id.trim().is_empty() => {
                    Some(doc_id.trim())
                }
                _ => None,
            },
            ConfigClientError::EmbeddedGraphqlErrors { errors } => errors
                .iter()
                .find_map(|item| extract(item.code(), &item.message)),
            ConfigClientError::Response(GraphqlResponseError::Access(error))
            | ConfigClientError::StorageFailure(error)
            | ConfigClientError::HttpQuery { source: error, .. } => error.deleted_document_id(),
            _ => self.database_failure().and_then(|failure| {
                failure
                    .error_entries()
                    .into_iter()
                    .find_map(|(code, message)| extract(code, message))
            }),
        }
    }
}

pub(super) fn transaction_storage_failure(error: ConfigClientError) -> ConfigClientError {
    if error.transaction_conflict().is_some()
        || error.is_missing_or_denied_write()
        || error.is_permanent_write_rejection()
        || matches!(
            error,
            ConfigClientError::ClientAgentSignerRequired | ConfigClientError::ClientSignerMismatch
        )
    {
        error
    } else {
        ConfigClientError::StorageFailure(Box::new(error))
    }
}

pub(super) fn is_transaction_storage_failure<E>(error: &E) -> bool
where
    E: TransactionFailure + ?Sized,
{
    error
        .config_client_error()
        .is_some_and(ConfigClientError::is_storage_failure)
}

pub(super) fn transaction_backoff(retry_index: u32) -> Duration {
    Duration::from_millis(100u64.saturating_mul(1u64 << retry_index.min(10)))
}

pub(super) fn request_sibling_backoff(retry_index: u32) -> Duration {
    use rand::RngExt as _;
    Duration::from_millis(20 * u64::from(retry_index + 1) + rand::rng().random_range(0..20))
}

pub(super) fn receipt_write_backoff(retry_index: u32) -> Duration {
    Duration::from_millis(50u64.saturating_mul(u64::from(retry_index) + 1))
}

pub(super) fn is_retryable_ambiguous_write(error: &(dyn std::error::Error + 'static)) -> bool {
    !crate::graphql::is_storage_full(error)
        && (gents_protocol::graphql::graphql_error_is_retryable(error)
            || access_error_in(error).is_some_and(|error| {
                error.transaction_conflict().is_some() || error.is_retryable_database_conflict()
            }))
}

/// External premise: DefraDB's HTTP commit handler answers a store conflict
/// with `409 Conflict` and says so only in its body text.
pub(super) fn is_transaction_conflict_text(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    text.contains("transaction conflict") && (text.contains("retry") || text.contains("try again"))
}

pub(super) fn graphql_value_is_transaction_conflict(value: &serde_json::Value) -> bool {
    // Share the embedded DB's classification, including its JSON null/absent representation of no result.
    <query::QueryResponse as serde::Deserialize>::deserialize(value)
        .is_ok_and(|response| response.is_transaction_conflict())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn access(error: ConfigClientError) -> ConfigClientError {
        ConfigClientError::Response(GraphqlResponseError::Access(Box::new(error)))
    }

    fn erased(error: ConfigClientError) -> Box<dyn std::error::Error + Send + Sync> {
        #[derive(Debug, thiserror::Error)]
        #[error("callback step")]
        struct Step(#[source] ConfigClientError);
        Box::new(Step(error))
    }

    #[test]
    fn permanent_document_constraint_rejections_are_not_storage_failures() {
        for message in [
            "a document with the given ID already exists. DocID: bae-7ce7e445-bee3-5519-9b05-5855a68017a7",
            "a document with the given ID has been deleted. DocID: bae-35653c28-3120-5194-bb5f-69a3357395a1",
            "can not index a doc's field(s) that violates unique index. DocID: bae-123",
            "document not found: document not found or not authorized to access",
        ] {
            let embedded = transaction_storage_failure(ConfigClientError::EmbeddedGraphqlErrors {
                errors: vec![query::QueryResponseError::new(message)],
            });
            assert!(
                !embedded.is_storage_failure(),
                "embedded constraint must not be a storage failure: {message}"
            );
            assert!(!is_transaction_storage_failure(&erased(embedded)));

            let http = transaction_storage_failure(ConfigClientError::Database(
                gents_protocol::database_error::GraphqlFailure::new(
                    "config mutation",
                    serde_json::json!([{"message": message}]),
                ),
            ));
            assert!(
                !http.is_storage_failure(),
                "http constraint must not be a storage failure: {message}"
            );
            assert!(!is_transaction_storage_failure(&erased(http)));
        }

        let invalid_request =
            transaction_storage_failure(ConfigClientError::EmbeddedGraphqlErrors {
                errors: vec![query::QueryResponseError::from_query_error(
                    query::error::QueryError::InvalidMutationInput("bad field".into()),
                )],
            });
        assert!(!invalid_request.is_storage_failure());

        let unknown_execution =
            transaction_storage_failure(ConfigClientError::EmbeddedGraphqlErrors {
                errors: vec![query::QueryResponseError::new(
                    "unexpected engine I/O fault",
                )],
            });
        assert!(unknown_execution.is_storage_failure());
        assert!(is_transaction_storage_failure(&erased(unknown_execution)));
    }

    #[test]
    fn missing_or_mismatched_client_signer_is_not_a_storage_failure() {
        let missing = transaction_storage_failure(ConfigClientError::ClientAgentSignerRequired);
        assert!(!missing.is_storage_failure());
        assert!(matches!(
            missing,
            ConfigClientError::ClientAgentSignerRequired
        ));
        let mismatch = transaction_storage_failure(ConfigClientError::ClientSignerMismatch);
        assert!(!mismatch.is_storage_failure());
        assert!(matches!(mismatch, ConfigClientError::ClientSignerMismatch));
    }

    #[test]
    fn conflict_and_storage_classification_sees_through_access_wrappers() {
        let conflict = || transaction_conflict(ConflictSource::StructuredCode);
        let storage = || transaction_storage_failure(ConfigClientError::InjectedReadStorageFailure);
        for error in [conflict(), access(conflict()), access(access(conflict()))] {
            assert_eq!(
                error.transaction_conflict(),
                Some(ConflictSource::StructuredCode)
            );
            assert!(!error.is_storage_failure());
            assert_eq!(
                classified_transaction_conflict(&erased(error)),
                Some(ConflictSource::StructuredCode)
            );
        }
        for error in [storage(), access(storage())] {
            assert!(error.is_storage_failure());
            assert_eq!(error.transaction_conflict(), None);
            assert!(is_transaction_storage_failure(&erased(error)));
        }
        let response = GraphqlResponseError::Access(Box::new(conflict()));
        assert_eq!(
            classified_transaction_conflict(&response),
            Some(ConflictSource::StructuredCode)
        );
        assert!(!is_transaction_storage_failure(&erased(
            ConfigClientError::InjectedReadStorageFailure
        )));
    }

    #[test]
    fn abandoned_native_operations_classify_through_every_wrapper() {
        use super::super::NativeOperationAbandoned as Abandoned;
        let phases: [fn(Abandoned) -> ConfigClientError; 7] = [
            ConfigClientError::PoisonedByAbandonedOperation,
            ConfigClientError::ExecuteCallerTimeout,
            ConfigClientError::ExecutionTaskEnded,
            ConfigClientError::CommitAfterAbandonedOperation,
            ConfigClientError::RollbackDeferred,
            ConfigClientError::AutoCommitCallerTimeout,
            ConfigClientError::AutoCommitTaskEnded,
        ];
        for phase in phases {
            let wrapped = [
                phase(Abandoned),
                transaction_storage_failure(phase(Abandoned)),
                access(phase(Abandoned)),
                ConfigClientError::HttpQuery {
                    endpoint: "http://node/graphql".into(),
                    source: Box::new(transaction_storage_failure(phase(Abandoned))),
                },
            ];
            for error in wrapped {
                assert!(error.native_operation_abandoned(), "{error:?}");
            }
        }
        assert!(
            !transaction_storage_failure(ConfigClientError::InjectedReadStorageFailure)
                .native_operation_abandoned()
        );
    }

    #[test]
    fn insecure_identity_keys_classify_through_access_wrappers() {
        let identity = || {
            ConfigClientError::from(crate::identity::IdentityError::InsecureKey(
                crate::identity::InsecureKeyPermissions {
                    path: "/k".into(),
                    mode: 0o644,
                },
            ))
        };
        for error in [
            identity(),
            access(identity()),
            transaction_storage_failure(identity()),
        ] {
            assert_eq!(error.insecure_key().map(|key| key.mode), Some(0o644));
        }
        assert!(ConfigClientError::InjectedReadStorageFailure
            .insecure_key()
            .is_none());
    }

    #[test]
    fn a_delegation_refused_for_its_window_inside_a_transaction_is_a_credential_answer() {
        let refused = || {
            super::super::graphql::validate_txn_response(serde_json::json!({
                "errors": [{"message": "opaque", "extensions": {
                    "code": gents_protocol::delegation_audience::DELEGATION_OUTSIDE_WINDOW_CODE
                }}]
            }))
            .map_err(transaction_storage_failure)
            .expect_err("refused")
        };
        for error in [refused(), access(refused())] {
            assert!(error.is_storage_failure(), "{error:?}");
            assert_eq!(
                error.credential_answer(),
                Some(gents_protocol::delegation_audience::CredentialAnswer::OutsideWindow),
                "{error:?}"
            );
        }
    }

    #[test]
    fn database_conflicts_replay_on_every_access_path() {
        assert_eq!(
            gents_protocol::database_error::TXN_CONFLICT_CODE,
            query::executor::TXN_CONFLICT_ERROR_CODE
        );
        let failure = |code: &str| {
            gents_protocol::database_error::GraphqlFailure::new(
                "read",
                serde_json::json!([{"message": "opaque", "extensions": {"code": code}}]),
            )
        };
        let http_read = |code: &str| ConfigClientError::HttpQuery {
            endpoint: "http://node/graphql".into(),
            source: Box::new(ConfigClientError::Protocol(
                gents_protocol::graphql::GraphqlError::Database(failure(code)),
            )),
        };
        let embedded = |code: &str| ConfigClientError::EmbeddedGraphqlErrors {
            errors: vec![query::QueryResponseError::new("opaque").with_code(code)],
        };
        for conflict in [
            http_read(query::executor::TXN_CONFLICT_ERROR_CODE),
            ConfigClientError::Database(failure(query::executor::TXN_CONFLICT_ERROR_CODE)),
            access(embedded(query::executor::TXN_CONFLICT_ERROR_CODE)),
        ] {
            assert!(conflict.is_retryable_database_conflict(), "{conflict:?}");
            assert!(conflict.is_graphql_rejection(), "{conflict:?}");
            assert!(is_retryable_ambiguous_write(erased(conflict).as_ref()));
        }
        for rejection in [
            http_read(query::executor::TXN_RETRY_EXHAUSTED_ERROR_CODE),
            embedded(query::executor::TXN_RETRY_EXHAUSTED_ERROR_CODE),
        ] {
            assert!(rejection.is_graphql_rejection(), "{rejection:?}");
            assert!(!rejection.is_retryable_database_conflict(), "{rejection:?}");
            assert!(!is_retryable_ambiguous_write(erased(rejection).as_ref()));
        }
    }

    #[test]
    fn only_typed_conflicts_are_replayable() {
        let typed = transaction_conflict(ConflictSource::StructuredCode);
        assert_eq!(
            classified_transaction_conflict(&typed),
            Some(ConflictSource::StructuredCode)
        );
        assert_eq!(
            classified_transaction_conflict(&Box::<dyn std::error::Error + Send + Sync>::from(
                typed
            )),
            Some(ConflictSource::StructuredCode)
        );
        assert_eq!(
            classified_transaction_conflict(&Box::<dyn std::error::Error + Send + Sync>::from(
                "transaction conflict; please retry"
            )),
            None
        );
    }

    #[test]
    fn structured_graphql_code_is_required() {
        assert!(graphql_value_is_transaction_conflict(&serde_json::json!({
            "errors": [{"message": "opaque", "extensions": {"code": "TXN_CONFLICT"}}]
        })));
        assert!(!graphql_value_is_transaction_conflict(&serde_json::json!({
            "errors": [{"message": "transaction conflict; please retry"}]
        })));
        assert!(graphql_value_is_transaction_conflict(&serde_json::json!({
            "data": null,
            "errors": [{"message": "opaque", "extensions": {"code": "TXN_CONFLICT"}}]
        })));
        assert!(!graphql_value_is_transaction_conflict(&serde_json::json!({
            "data": {"update_X": [{"_docID": "doc"}]},
            "errors": [{"message": "opaque", "extensions": {"code": "TXN_CONFLICT"}}]
        })));
    }

    #[test]
    fn conflict_shape_matches_pinned_defradb_serialization() {
        let response = query::QueryResponse::transaction_conflict("opaque");
        let value = serde_json::to_value(response).expect("serialize DefraDB response");
        assert_eq!(value.get("data"), Some(&serde_json::Value::Null));
        assert!(graphql_value_is_transaction_conflict(&value));

        let success = serde_json::to_value(query::QueryResponse::success(serde_json::json!({
            "create_X": [{"_docID": "doc"}]
        })))
        .expect("serialize successful DefraDB response");
        assert!(success.get("errors").is_none());
    }

    #[test]
    fn malformed_or_mixed_replies_are_not_replayable() {
        for value in [
            serde_json::Value::Null,
            serde_json::json!({"errors": "TXN_CONFLICT"}),
            serde_json::json!({"errors": [{"extensions": {"code": "TXN_CONFLICT"}}]}),
            serde_json::json!({"data": null, "errors": [
                {"message": "conflict", "extensions": {"code": "TXN_CONFLICT"}},
                {"message": "another error"}
            ]}),
        ] {
            assert!(!graphql_value_is_transaction_conflict(&value), "{value}");
        }
    }
}

#[cfg(all(test, feature = "embedded-node"))]
mod storage_failure_tests {
    use super::*;

    #[test]
    fn full_storage_does_not_enter_ambiguous_write_retries() {
        gents_lean_vocab::families::storage_failure_contracts_ambiguous_write::replay(|i| {
            let error = ConfigClientError::Response(GraphqlResponseError::from(
                gents_protocol::database_error::GraphqlFailure::new(
                    "write",
                    serde_json::json!([
                        {"message": i.message, "extensions": {"code": i.code}},
                        {"message": "conflict", "extensions": {"code": gents_protocol::database_error::TXN_CONFLICT_CODE}}
                    ]),
                ),
            ));
            gents_lean_vocab::families::storage_failure_contracts_ambiguous_write::RetryOutput {
                stop_automatic_retry: !is_retryable_ambiguous_write(&error),
            }
        });
        #[derive(Debug, thiserror::Error)]
        #[error("native transaction")]
        struct NativeTransaction(#[source] storage::corekv::Error);
        let error = NativeTransaction(storage::corekv::Error::from(std::io::Error::new(
            std::io::ErrorKind::StorageFull,
            "please retry",
        )));
        assert!(crate::graphql::is_storage_full(&error));
        assert!(!is_retryable_ambiguous_write(&error));
    }

    use crate::config_client::{ConfigAccess, GraphqlEndpoint, IdempotentTransactionRetry};
    use axum::extract::State;
    use axum::http::StatusCode;
    use axum::routing::post;
    use axum::{Json, Router};
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    #[derive(Default)]
    struct Counts {
        begins: AtomicUsize,
        writes: AtomicUsize,
        commits: AtomicUsize,
        rollbacks: AtomicUsize,
    }

    #[derive(Clone)]
    struct Failure {
        begin: bool,
        body: Value,
        counts: Arc<Counts>,
    }

    async fn begin(State(failure): State<Failure>) -> (StatusCode, Json<Value>) {
        failure.counts.begins.fetch_add(1, Ordering::SeqCst);
        if failure.begin {
            (StatusCode::INSUFFICIENT_STORAGE, Json(failure.body))
        } else {
            (StatusCode::OK, Json(json!({"id": "retained-transaction"})))
        }
    }

    async fn write(State(failure): State<Failure>) -> Json<Value> {
        failure.counts.writes.fetch_add(1, Ordering::SeqCst);
        Json(json!({"data": {"create_StorageProbe": [{"_docID": "probe"}]}}))
    }

    async fn commit(State(failure): State<Failure>) -> (StatusCode, Json<Value>) {
        failure.counts.commits.fetch_add(1, Ordering::SeqCst);
        (StatusCode::INSUFFICIENT_STORAGE, Json(failure.body))
    }

    async fn rollback(State(failure): State<Failure>) -> Json<Value> {
        failure.counts.rollbacks.fetch_add(1, Ordering::SeqCst);
        Json(json!({}))
    }

    #[nuclei::test]
    async fn storage_full_http_transactions_stop_without_replaying_or_discarding_consumed_handles()
    {
        for case in gents_lean_vocab::families::storage_failure_contracts_full_transaction::cases()
        {
            let mut observed = Vec::new();
            for fail_begin in [false, true] {
                let counts = Arc::new(Counts::default());
                let failure = Failure {
                    begin: fail_begin,
                    body: json!({"code": case.input.code, "error": case.input.message}),
                    counts: Arc::clone(&counts),
                };
                let app = Router::new()
                    .route("/api/v0/tx", post(begin))
                    .route("/api/v0/graphql", post(write))
                    .route("/api/v0/tx/{id}", post(commit).delete(rollback))
                    .with_state(failure);
                let (address, handle) = crate::test_support::spawn_test_router(app).await;
                let endpoint = format!("http://{address}/api/v0/graphql");
                let _server = handle;
                let access = ConfigAccess::Graphql(GraphqlEndpoint::anonymous(endpoint));
                let error = nuclei::time::timeout(
                    Duration::from_secs(10),
                    access.transact_idempotent(
                        IdempotentTransactionRetry::FiveAttempts,
                        "test.storage_full.transaction",
                        |txn| {
                            Box::pin(async move {
                                txn.execute(
                                    "mutation { create_StorageProbe(input: {value: 1}) { _docID } }",
                                )
                                .await?;
                                Ok::<_, crate::config_client::ConfigClientError>(())
                            })
                        },
                    ),
                )
                .await
                .unwrap()
                .unwrap_err();
                let entered = usize::from(!fail_begin);
                assert_eq!(counts.writes.load(Ordering::SeqCst), entered);
                assert_eq!(counts.commits.load(Ordering::SeqCst), entered);
                assert_eq!(
                    counts.rollbacks.load(Ordering::SeqCst),
                    0,
                    "a returned commit failure consumed its handle"
                );
                observed.push((
                    crate::graphql::is_storage_full(&error),
                    counts.begins.load(Ordering::SeqCst) == 1,
                ));
            }
            assert_eq!(observed[0], observed[1], "{:?}", case.input);
            let (full, stop_automatic_retry) = observed[0];
            case.check(
                gents_lean_vocab::families::storage_failure_contracts_full_transaction::TransactionOutput {
                    full,
                    stop_automatic_retry,
                },
            );
        }
    }

    #[test]
    fn deleted_document_id_extracts_tombstone_id_across_error_wrappers() {
        let doc_id = "bae-35653c28-3120-5194-bb5f-69a3357395a1";
        let message = format!("a document with the given ID has been deleted. DocID: {doc_id}");

        let typed = ConfigClientError::Query(Box::new(query::error::QueryError::DocumentDeleted(
            doc_id.to_owned(),
        )));
        assert_eq!(typed.deleted_document_id(), Some(doc_id));
        assert!(typed.is_permanent_write_rejection());
        assert_eq!(
            transient_store_class_in(&typed),
            crate::config_client::StoreTransientClass::NotTransient
        );

        let coded_embedded = ConfigClientError::EmbeddedGraphqlErrors {
            errors: vec![query::QueryResponseError::new(&message)
                .with_code(query::executor::DOCUMENT_DELETED_ERROR_CODE)],
        };
        assert_eq!(coded_embedded.deleted_document_id(), Some(doc_id));
        assert!(coded_embedded.is_permanent_write_rejection());
        assert_eq!(
            transient_store_class_in(&coded_embedded),
            crate::config_client::StoreTransientClass::NotTransient
        );

        let embedded = ConfigClientError::EmbeddedGraphqlErrors {
            errors: vec![query::QueryResponseError::new(&message)],
        };
        assert_eq!(embedded.deleted_document_id(), Some(doc_id));
        let wrapped = ConfigClientError::Response(GraphqlResponseError::Access(Box::new(embedded)));
        assert_eq!(wrapped.deleted_document_id(), Some(doc_id));
        let boxed = Box::new(wrapped) as Box<dyn std::error::Error + Send + Sync>;
        assert_eq!(deleted_document_id_in(boxed.as_ref()), Some(doc_id));

        let http =
            ConfigClientError::Database(gents_protocol::database_error::GraphqlFailure::new(
                "create_Item",
                serde_json::json!([{
                    "message": message,
                    "extensions": {"code": gents_protocol::database_error::DOCUMENT_DELETED_CODE}
                }]),
            ));
        assert_eq!(http.deleted_document_id(), Some(doc_id));
        assert!(http.is_permanent_write_rejection());
        let anyhow_err = anyhow::Error::new(http).context("write failed");
        assert_eq!(deleted_document_id_in(anyhow_err.as_ref()), Some(doc_id));
        assert_eq!(
            transient_store_class_in(anyhow_err.as_ref()),
            crate::config_client::StoreTransientClass::NotTransient
        );

        let unrelated = ConfigClientError::EmbeddedGraphqlErrors {
            errors: vec![query::QueryResponseError::new(
                "a document with the given ID already exists. DocID: bae-123",
            )],
        };
        assert_eq!(unrelated.deleted_document_id(), None);
    }
}
