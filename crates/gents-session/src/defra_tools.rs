pub mod defra_query;
pub mod defra_write;
pub mod pack_data;
pub mod ux_data;

pub(crate) fn into_datastore_tool_error<E, F>(error: E, inner: F) -> gents_loop::tool::ToolError
where
    E: std::error::Error + Send + Sync + 'static,
    F: FnOnce(&E) -> &anyhow::Error,
{
    if let Some(deselected) =
        gents_documents::DeselectedDatastoreTool::in_error(inner(&error).as_ref())
    {
        return gents_loop::tool::ToolError::ReportedFailure {
            class: gents_loop::tool_call_lifecycle::FailureClass::ToolReturnedError,
            text: deselected.recovery_json().to_string(),
        };
    }
    gents_loop::tool::ToolError::ToolCallError(Box::new(error))
}
