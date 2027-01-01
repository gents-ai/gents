use std::sync::Arc;

use futures::FutureExt;
use gents_documents::{DatastoreSurfaceScope, InstalledDataAuthority, SurfaceToolDecl};
use gents_loop::tool::{Tool, ToolCallEnvelope};
use gents_store::config_client::ConfigAccess;
use nuclei::sync::CancellationToken;
use serde_json::{Map, Value};

use super::defra_query::bounded::BoundedQueryParams;
use super::defra_query::BoundedQueryTool;
use super::defra_write::{BoundedWriteParams, BoundedWriteTool, DefraWriteError};

#[derive(Debug, serde::Serialize)]
#[serde(tag = "kind", content = "output", rename_all = "snake_case")]
pub enum PackDataResult {
    Query(Value),
    Created(Value),
}

#[derive(Debug, thiserror::Error)]
pub enum PackDataError {
    #[error("pack data call cancelled")]
    Cancelled,
    #[error("pack data call refused: {0:#}")]
    Refused(&'static str),
    #[error("pack data operation failed: {0:#}")]
    Failed(#[from] anyhow::Error),
    #[error("create committed but its response could not be decoded: {0}")]
    Committed(#[source] serde_json::Error),
    #[error("create may have committed; check the collection before submitting another create")]
    Unconfirmed,
}

pub async fn call(
    access: ConfigAccess,
    authority: Arc<dyn InstalledDataAuthority>,
    args: Map<String, Value>,
    cancel: &CancellationToken,
) -> Result<PackDataResult, PackDataError> {
    let entry = futures::select_biased! {
        _ = cancel.cancelled().fuse() => return Err(PackDataError::Cancelled),
        result = access.transact_readonly("pack.data.resolve", |txn| {
            let authority = &authority;
            Box::pin(async move { authority.resolve(txn).await })
        }).fuse() => result?,
    };
    let entry = entry.ok_or(PackDataError::Refused(
        "the installed pack does not expose this operation",
    ))?;
    let surface = authority.surface().to_owned();
    execute(
        access,
        surface,
        DatastoreSurfaceScope::InstalledPack(authority),
        entry,
        args,
        cancel,
    )
    .await
}

pub(super) async fn execute(
    access: ConfigAccess,
    surface: String,
    scope: DatastoreSurfaceScope,
    entry: SurfaceToolDecl,
    args: Map<String, Value>,
    cancel: &CancellationToken,
) -> Result<PackDataResult, PackDataError> {
    let envelope = ToolCallEnvelope::default();
    match entry {
        SurfaceToolDecl::Query(decl) => {
            let query = BoundedQueryTool::new(access, decl)
                .declared_by(Some(surface))
                .with_data_scope(scope);
            let output = futures::select_biased! {
                _ = cancel.cancelled().fuse() => return Err(PackDataError::Cancelled),
                result = query.call(BoundedQueryParams(args), &envelope).fuse() => result.map_err(anyhow::Error::from)?,
            };
            Ok(PackDataResult::Query(
                serde_json::from_str(&output).map_err(anyhow::Error::from)?,
            ))
        }
        SurfaceToolDecl::Create(decl) => {
            let mut create = BoundedWriteTool::new(access.clone(), decl.clone())
                .declared_by(Some(surface))
                .with_data_scope(scope);
            if matches!(access, ConfigAccess::Graphql(_)) {
                let schema = futures::select_biased! {
                    _ = cancel.cancelled().fuse() => return Err(PackDataError::Cancelled),
                    result = super::ux_data::page_create_schema(&access, &decl.collection).fuse() => result?,
                };
                create = create.with_ux_client_schema(schema);
            }
            if cancel.is_cancelled() {
                return Err(PackDataError::Cancelled);
            }
            let output = futures::select_biased! {
                _ = cancel.cancelled().fuse() => return Err(PackDataError::Unconfirmed),
                result = create.call(BoundedWriteParams(args), &envelope).fuse() => result,
            };
            let output = output.map_err(|err| match err {
                DefraWriteError::Unconfirmed(_) => PackDataError::Unconfirmed,
                DefraWriteError::Failed(error) => PackDataError::Failed(error),
            })?;
            Ok(PackDataResult::Created(
                serde_json::from_str(&output).map_err(PackDataError::Committed)?,
            ))
        }
        SurfaceToolDecl::Update(_) => Err(PackDataError::Refused("updates are not exposed")),
        SurfaceToolDecl::Delete(_) => Err(PackDataError::Refused("deletes are not exposed")),
    }
}
