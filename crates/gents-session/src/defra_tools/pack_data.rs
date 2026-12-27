use std::sync::Arc;

use futures::FutureExt;
use gents_documents::{InstalledDataAuthority, SurfaceToolDecl};
use gents_loop::tool::{Tool, ToolCallEnvelope};
use gents_store::config_client::ConfigAccess;
use nuclei::sync::CancellationToken;
use serde_json::{Map, Value};

use super::defra_query::bounded::BoundedQueryParams;
use super::defra_query::BoundedQueryTool;
use super::defra_write::{BoundedWriteParams, BoundedWriteTool};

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
    Refused(#[from] anyhow::Error),
    #[error("create may have committed; check the collection before submitting another create")]
    Unconfirmed,
}

pub async fn call(
    access: ConfigAccess,
    authority: Arc<dyn InstalledDataAuthority>,
    surface: String,
    args: Map<String, Value>,
    cancel: &CancellationToken,
) -> Result<PackDataResult, PackDataError> {
    let entry = futures::select_biased! {
        _ = cancel.cancelled().fuse() => return Err(PackDataError::Cancelled),
        result = access.transact_readonly("pack.data.resolve", |txn| {
            let surface = &surface;
            let authority = &authority;
            Box::pin(async move { authority.resolve(txn, surface).await })
        }).fuse() => result?,
    };
    let envelope = ToolCallEnvelope::default();
    match entry {
        SurfaceToolDecl::Query(decl) => {
            let query = BoundedQueryTool::new(access, decl)
                .declared_by(Some(surface))
                .with_installed_data(authority);
            let output = futures::select_biased! {
                _ = cancel.cancelled().fuse() => return Err(PackDataError::Cancelled),
                result = query.call(BoundedQueryParams(args), &envelope).fuse() => result.map_err(anyhow::Error::from)?,
            };
            Ok(PackDataResult::Query(
                serde_json::from_str(&output).map_err(anyhow::Error::from)?,
            ))
        }
        SurfaceToolDecl::Create(decl) if decl.key_fields.is_none() => {
            let schema = futures::select_biased! {
                _ = cancel.cancelled().fuse() => return Err(PackDataError::Cancelled),
                result = super::ux_data::page_create_schema(&access, &decl.collection).fuse() => result?,
            };
            let create = BoundedWriteTool::new(access, decl)
                .declared_by(Some(surface))
                .with_installed_data(authority)
                .with_ux_client_schema(schema);
            if cancel.is_cancelled() {
                return Err(PackDataError::Cancelled);
            }
            let output = futures::select_biased! {
                _ = cancel.cancelled().fuse() => return Err(PackDataError::Unconfirmed),
                result = create.call(BoundedWriteParams(args), &envelope).fuse() => result,
            };
            let output = output.map_err(|err| {
                if err.unconfirmed() {
                    PackDataError::Unconfirmed
                } else {
                    PackDataError::Refused(err.into())
                }
            })?;
            Ok(PackDataResult::Created(
                serde_json::from_str(&output).map_err(|_| PackDataError::Unconfirmed)?,
            ))
        }
        _ => Err(anyhow::anyhow!("pack data only allows queries and creates").into()),
    }
}
