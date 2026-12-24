use anyhow::Result;
use gents_inference::accounts::RemoveAccountError;
use gents_protocol::error_chain::ErrorChain;
use gents_protocol::operations::inference::{InferenceDocument, InferenceOperationError};
use gents_protocol::operations::NextCall;
use gents_store::config_client::ConfigAccess;
use serde_json::Value;

/// A refused inference operation, shown with the command that corrects it.
#[derive(Debug)]
pub struct InferenceFailure {
    error: InferenceOperationError,
    next: NextCall,
}

impl InferenceFailure {
    pub fn new(
        error: InferenceOperationError,
        document: InferenceDocument,
        verb: &'static str,
    ) -> Self {
        let next = error.recovery(document, verb);
        Self { error, next }
    }
}

impl std::fmt::Display for InferenceFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let next = crate::next_call::command(self.next, None);
        write!(formatter, "{}\nNext: {next}", ErrorChain(&self.error))
    }
}

impl std::error::Error for InferenceFailure {}

pub async fn remove_account(
    access: &ConfigAccess,
    node_did: &str,
    account: &str,
    provider: Option<&str>,
    confirmed: bool,
) -> Result<Value> {
    gents_inference::accounts::remove_account(access, node_did, account, provider, confirmed)
        .await
        .map_err(account_failure)
}

pub async fn disconnect_account(
    access: &ConfigAccess,
    node_did: &str,
    account: &str,
    provider: Option<&str>,
    confirmed: bool,
) -> Result<Value> {
    gents_inference::accounts::disconnect_account(access, node_did, account, provider, confirmed)
        .await
        .map_err(account_failure)
}

fn account_failure(error: RemoveAccountError) -> anyhow::Error {
    match error {
        RemoveAccountError::Operation(error) => {
            InferenceFailure::new(error, InferenceDocument::Backend, "update").into()
        }
        RemoveAccountError::Other(error) => error,
    }
}
