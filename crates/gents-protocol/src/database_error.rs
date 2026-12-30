use std::fmt;

use serde_json::Value;

pub const STORAGE_FULL_CODE: &str = "STORAGE_FULL";
/// DefraDB's `extensions.code` for a store conflict the caller may replay;
/// the final, engine-exhausted case carries `TXN_RETRY_EXHAUSTED` instead.
pub const TXN_CONFLICT_CODE: &str = "TXN_CONFLICT";
/// DefraDB reports explicit ACP refusal with this structured GraphQL code.
pub const PERMISSION_DENIED_CODE: &str = "PERMISSION_DENIED";
/// DefraDB reports a write colliding with a deleted content-addressed `_docID`
/// with this structured GraphQL code.
pub const DOCUMENT_DELETED_CODE: &str = "DOCUMENT_DELETED";

/// Why a strict read returned no rows (`DecisionRead.AccessCheck`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessCheck {
    Unavailable,
    Failed,
}

impl AccessCheck {
    /// `DecisionRead.accessCheck`.
    pub fn from_code(code: &str) -> Option<Self> {
        match code {
            "ACCESS_CHECK_UNAVAILABLE" => Some(Self::Unavailable),
            "ACCESS_CHECK_FAILED" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// Full storage does not establish whether a mutation committed. A latched
/// store must be reopened by its existing owner after space is available.
#[derive(Debug, Clone, Copy)]
pub struct StorageFull;

impl StorageFull {
    pub fn from_code(code: Option<&str>) -> Option<Self> {
        (code == Some(STORAGE_FULL_CODE)).then_some(Self)
    }
}

impl fmt::Display for StorageFull {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "storage is full; free disk space, then restart Gents with the same history folder",
        )
    }
}

impl std::error::Error for StorageFull {}

/// A database response retains its structured errors so callers need not
/// infer storage state or retry authority from localized message text.
#[derive(Debug)]
pub struct GraphqlFailure {
    operation: String,
    errors: Value,
    storage_full: Option<StorageFull>,
    retryable_conflict: bool,
}

pub const DOCUMENT_MISSING_OR_DENIED: &str =
    "document not found: document not found or not authorized to access";

/// How DefraDB's message for a node access refusal starts; the permission
/// the caller lacks follows it.
pub const NODE_ACCESS_REFUSED: &str = "not authorized to perform operation";

/// Whether one GraphQL error message is the node refusing the whole
/// operation to its caller on node access control.
///
/// External premise: DefraDB answers that refusal, as Go does, with HTTP 200
/// and a GraphQL error whose message starts with [`NODE_ACCESS_REFUSED`] and
/// which carries no structured code.
pub fn is_node_access_refusal_message(message: &str) -> bool {
    message.starts_with(NODE_ACCESS_REFUSED)
}

/// Whether an HTTP relationship-endpoint error body reports a document ACP
/// authorization refusal.
///
/// External premise: DefraDB's HTTP relationship endpoints format
/// `acp::Error::NotManager`, `acp::Error::NotOwner` and
/// `acp::Error::LinkNotAuthorized` into an HTTP 400 or 422 JSON body carrying
/// the underlying `acp::Error` display text.
pub fn is_relationship_access_refusal_message(body: &str) -> bool {
    body.contains("actor is not a manager of relation")
        || body.contains("actor is not the owner")
        || body.contains("not authorized")
}

/// How DefraDB's message for a request whose authorization lapsed while its
/// transaction waited for a turn starts after its permission-denied prefix.
pub const AUTHORIZATION_EXPIRED_BEFORE_TURN: &str =
    "request authorization expired before the transaction turn";

/// Whether an HTTP error body or GraphQL error message reports a request whose
/// authorization expired before its transaction turn ran, so the turn did
/// nothing.
///
/// External premise: the pinned DefraDB refuses such a turn with a
/// `permission_denied` query error (HTTP 403 on the relationship endpoints, a
/// GraphQL error elsewhere) whose text contains
/// [`AUTHORIZATION_EXPIRED_BEFORE_TURN`], before it stages anything.
pub fn is_authorization_expired_message(message: &str) -> bool {
    message.contains(AUTHORIZATION_EXPIRED_BEFORE_TURN)
}

/// How DefraDB's message for a create its access policy refused starts; the
/// document and the reason follow it.
pub const CREATE_REFUSED: &str = "not authorized to create document";

/// How DefraDB reports a document projection the acting client cannot apply.
pub const SOURCE_PROJECTION_REFUSED: &str = "source projection requires an authorized actor";

/// Whether one GraphQL error message is the access policy refusing a create
/// to its creator.
///
/// External premise: the pinned DefraDB answers a create its policy refuses
/// (`acp::Error::CreateNotAuthorized`) with a GraphQL error whose message
/// starts with [`CREATE_REFUSED`] and which carries no structured code.
pub fn is_create_refusal_message(message: &str) -> bool {
    message.starts_with(CREATE_REFUSED)
}

/// Whether one GraphQL error message is DefraDB refusing a source projection
/// because the acting client cannot grant the projected native permissions.
///
/// External premise: the pinned DefraDB maps its native
/// `ProjectionPermissionDenied` error to this message under the
/// `PERMISSION_DENIED` code.
pub fn is_source_projection_refusal_message(message: &str) -> bool {
    message.contains(SOURCE_PROJECTION_REFUSED)
}

/// Whether one GraphQL error message is DefraDB's query execution deadline
/// timeout.
///
/// External premise: DefraDB emits this deadline message without a dedicated
/// error code. A timed-out mutation may still commit.
pub fn is_query_timeout_message(message: &str) -> bool {
    message
        .strip_prefix("query execution timed out after ")
        .and_then(|rest| rest.split_once(' '))
        .is_some_and(|(seconds, detail)| {
            seconds.parse::<u64>().is_ok()
                && (detail.starts_with("seconds; raise or turn off the node's query timeout")
                    || detail.starts_with("second; raise or turn off the node's query timeout"))
        })
}

impl GraphqlFailure {
    pub fn new(operation: impl Into<String>, errors: Value) -> Self {
        let codes = || {
            errors
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|error| error.pointer("/extensions/code").and_then(Value::as_str))
        };
        let full = codes().any(|code| StorageFull::from_code(Some(code)).is_some());
        let retryable_conflict = codes().any(|code| code == TXN_CONFLICT_CODE);
        Self {
            operation: operation.into(),
            errors,
            storage_full: full.then_some(StorageFull),
            retryable_conflict,
        }
    }

    /// Whether DefraDB reported a store conflict the caller may retry.
    pub fn is_retryable_conflict(&self) -> bool {
        self.retryable_conflict && !self.is_permission_denied()
    }

    /// Whether DefraDB refused a delegation the request carried because it
    /// does not hold at the provider's time
    /// (`Identity.HeldAudience.Answer.outsideWindow`).
    pub fn is_delegation_outside_window(&self) -> bool {
        self.errors.as_array().into_iter().flatten().any(|error| {
            error.pointer("/extensions/code").and_then(Value::as_str)
                == Some(crate::delegation_audience::DELEGATION_OUTSIDE_WINDOW_CODE)
        })
    }

    /// Whether DefraDB refused a statement because the transaction's
    /// authorization expired before its turn
    /// ([`is_authorization_expired_message`]): the only error of the answer,
    /// as a permission denial or without a code.
    pub fn is_authorization_expired(&self) -> bool {
        matches!(
            self.sole_error(),
            Some((message, None | Some(PERMISSION_DENIED_CODE)))
                if is_authorization_expired_message(message)
        )
    }

    fn sole_error(&self) -> Option<(&str, Option<&str>)> {
        let [error] = self.errors.as_array()?.as_slice() else {
            return None;
        };
        Some((
            error.get("message")?.as_str()?,
            error.pointer("/extensions/code").and_then(Value::as_str),
        ))
    }

    /// External premise: DefraDB rejects an expired bearer before dispatch
    /// either at the HTTP edge or as a permission denial in the query runner.
    pub fn expired_before_dispatch(&self) -> bool {
        matches!(
            self.sole_error(),
            Some(
                ("request authorization expired before dispatch", None)
                    | (
                        "permission denied: request authorization expired before dispatch",
                        Some(PERMISSION_DENIED_CODE)
                    )
            )
        )
    }

    /// External premise: DefraDB emits this deadline message without a
    /// dedicated error code. A timed-out mutation may still commit.
    pub fn is_query_timeout(&self) -> bool {
        let Some((message, None)) = self.sole_error() else {
            return false;
        };
        is_query_timeout_message(message)
    }

    /// The access check a strict read failed on, when it failed on one.
    pub fn access_check(&self) -> Option<AccessCheck> {
        self.errors
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|error| error.pointer("/extensions/code").and_then(Value::as_str))
            .find_map(AccessCheck::from_code)
    }

    pub fn is_missing_or_denied_write(&self) -> bool {
        self.errors.as_array().is_some_and(|errors| {
            !errors.is_empty()
                && errors.iter().all(|error| {
                    error.get("message").and_then(Value::as_str) == Some(DOCUMENT_MISSING_OR_DENIED)
                })
        })
    }

    pub fn is_permission_denied(&self) -> bool {
        self.errors.as_array().into_iter().flatten().any(|error| {
            error.pointer("/extensions/code").and_then(Value::as_str)
                == Some(PERMISSION_DENIED_CODE)
        }) || self.is_node_access_refusal()
    }

    pub fn is_source_projection_refusal(&self) -> bool {
        self.errors.as_array().into_iter().flatten().any(|error| {
            error
                .pointer("/extensions/code")
                .is_none_or(|code| code.as_str() == Some(PERMISSION_DENIED_CODE))
                && error
                    .get("message")
                    .and_then(Value::as_str)
                    .is_some_and(is_source_projection_refusal_message)
        })
    }

    /// Whether the node refused the whole operation to this caller on node
    /// access control, before reading any document.
    pub fn is_node_access_refusal(&self) -> bool {
        self.error_messages()
            .into_iter()
            .any(is_node_access_refusal_message)
    }

    /// Whether the access policy refused a create to its creator.
    pub fn is_create_refusal(&self) -> bool {
        self.error_messages()
            .into_iter()
            .any(is_create_refusal_message)
    }

    pub fn error_messages(&self) -> Vec<&str> {
        self.errors
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|error| error.get("message").and_then(Value::as_str))
            .collect()
    }

    pub fn error_entries(&self) -> Vec<(Option<&str>, &str)> {
        self.errors
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|error| {
                let message = error.get("message").and_then(Value::as_str)?;
                let code = error.pointer("/extensions/code").and_then(Value::as_str);
                Some((code, message))
            })
            .collect()
    }
}

impl fmt::Display for GraphqlFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "graphql returned errors: {} ({})",
            self.errors, self.operation
        )
    }
}

impl std::error::Error for GraphqlFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.storage_full
            .as_ref()
            .map(|cause| cause as &dyn std::error::Error)
    }
}

pub fn is_storage_full(error: &(dyn std::error::Error + 'static)) -> bool {
    crate::error_chain::find_source::<StorageFull>(error).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, thiserror::Error)]
    #[error("outer operation")]
    struct Outer(#[source] GraphqlFailure);

    #[test]
    fn missing_or_denied_write_requires_every_error_to_match() {
        let denied = serde_json::json!({"message": DOCUMENT_MISSING_OR_DENIED});
        for (errors, expected) in [
            (serde_json::json!([denied]), true),
            (
                serde_json::json!([denied, {"message": "invalid input"}]),
                false,
            ),
            (serde_json::json!([]), false),
        ] {
            assert_eq!(
                GraphqlFailure::new("write", errors).is_missing_or_denied_write(),
                expected
            );
        }
    }

    #[test]
    fn an_expired_authorization_is_told_from_other_permission_denials() {
        let expired = format!("permission denied: {AUTHORIZATION_EXPIRED_BEFORE_TURN}");
        assert!(is_authorization_expired_message(&expired));
        assert!(!is_authorization_expired_message(
            "permission denied: no access"
        ));
        for (errors, expected) in [
            (serde_json::json!([{"message": expired}]), true),
            (
                serde_json::json!([{
                    "message": expired,
                    "extensions": {"code": PERMISSION_DENIED_CODE}
                }]),
                true,
            ),
            (
                serde_json::json!([{
                    "message": expired,
                    "extensions": {"code": "STORAGE_FULL"}
                }]),
                false,
            ),
            (
                serde_json::json!([
                    {"message": "permission denied: no access", "extensions": {"code": PERMISSION_DENIED_CODE}},
                    {"message": expired}
                ]),
                false,
            ),
            (serde_json::json!([{"message": "permission denied"}]), false),
            (serde_json::json!([]), false),
        ] {
            assert_eq!(
                GraphqlFailure::new("write", errors).is_authorization_expired(),
                expected
            );
        }
    }

    #[test]
    fn structured_permission_denial_is_not_a_retryable_conflict() {
        let denied = GraphqlFailure::new(
            "write",
            serde_json::json!([
                {"message":"opaque", "extensions":{"code":"PERMISSION_DENIED"}},
                {"message":"conflict", "extensions":{"code":"TXN_CONFLICT"}}
            ]),
        );
        assert!(denied.is_permission_denied());
        assert!(!denied.is_retryable_conflict());
        let hidden = GraphqlFailure::new(
            "read",
            serde_json::json!([{"message":"not found or unavailable"}]),
        );
        assert!(!hidden.is_permission_denied());
    }

    #[test]
    fn a_query_deadline_does_not_hide_an_access_denial() {
        let timeout =
            "query execution timed out after 1 second; raise or turn off the node's query timeout";
        let denied =
            serde_json::json!({"message":timeout,"extensions":{"code":"PERMISSION_DENIED"}});
        let late = serde_json::json!({"message":timeout});
        assert!(GraphqlFailure::new("read", serde_json::json!([late])).is_query_timeout());
        for errors in [
            serde_json::json!([denied]),
            serde_json::json!([late, denied]),
        ] {
            assert!(!GraphqlFailure::new("read", errors).is_query_timeout());
        }
    }

    #[test]
    fn a_node_access_refusal_is_a_permission_denial() {
        let refused = GraphqlFailure::new(
            "read",
            serde_json::json!([{
                "message": "not authorized to perform operation. Permission: get-collection"
            }]),
        );
        assert!(refused.is_node_access_refusal());
        assert!(refused.is_permission_denied());
        let missing = GraphqlFailure::new(
            "write",
            serde_json::json!([{"message": DOCUMENT_MISSING_OR_DENIED}]),
        );
        assert!(!missing.is_node_access_refusal());
    }

    #[test]
    fn owner_tools_source_projection_refusal_is_a_permission_denial() {
        let refused = GraphqlFailure::new(
            "write",
            serde_json::json!([{
                "message": format!("{SOURCE_PROJECTION_REFUSED}; use an explicit owner-authorized repair"),
                "extensions": {"code": PERMISSION_DENIED_CODE}
            }]),
        );
        assert!(refused.is_source_projection_refusal());
        assert!(refused.is_permission_denied());
        let unrelated = GraphqlFailure::new(
            "write",
            serde_json::json!([{
                "message": "not authorized to update document",
                "extensions": {"code": PERMISSION_DENIED_CODE}
            }]),
        );
        assert!(!unrelated.is_source_projection_refusal());
        let mixed = GraphqlFailure::new(
            "write",
            serde_json::json!([
                {"message": SOURCE_PROJECTION_REFUSED, "extensions": {"code": TXN_CONFLICT_CODE}},
                {"message": "opaque", "extensions": {"code": PERMISSION_DENIED_CODE}}
            ]),
        );
        assert!(!mixed.is_source_projection_refusal());
    }

    #[test]
    fn generated_storage_failures_preserve_recovery_evidence() {
        gents_lean_vocab::families::storage_failure_contracts_classification::replay(|i| {
            let error = Outer(GraphqlFailure::new(
                "test",
                serde_json::json!([{
                    "message": i.message, "extensions": { "code": i.code }
                }]),
            ));
            #[cfg(feature = "native")]
            if is_storage_full(&error) {
                assert!(!crate::graphql::graphql_error_is_retryable(&error));
            }
            gents_lean_vocab::families::storage_failure_contracts_classification::ClassificationOutput {
                full: is_storage_full(&error),
            }
        });
    }
}
