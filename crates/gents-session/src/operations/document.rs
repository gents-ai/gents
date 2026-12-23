//! The one delete of a configuration document as a person's front end calls it
//! (Lean `DocumentOperations.deleteOutcome`), with the inference owner's
//! profile policy bound. An Agent deletes through its config tool, which
//! presents the digest it previewed.

use gents_documents::operations::delete;
use gents_documents::patch::SelfConfigTarget;
use gents_inference::resolved::ProviderProfilePolicy;
use gents_protocol::operations::document::{
    DocumentDeleteError, DocumentDeleteReceipt, OperationActor,
};
use gents_store::config_client::ConfigAccess;

pub use gents_documents::operations::delete::{recovery, DeleteRecovery};

/// Deletes one document of `owner` as the person `access` signs for.
pub async fn delete(
    access: &ConfigAccess,
    owner: &str,
    target: SelfConfigTarget,
    id: &str,
) -> Result<DocumentDeleteReceipt, DocumentDeleteError> {
    delete::delete(
        access,
        "operations.document.delete",
        owner,
        &[(target.collection(), id.to_owned())],
        OperationActor::User,
        None,
        &ProviderProfilePolicy,
    )
    .await
}
