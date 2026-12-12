//! The three source documents as stored, and the failures of their owner.

use gents_protocol::file_changes::{blob_bytes, content_hash};
use gents_store::config_client::{ConfigClientError, TransactionFailure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::admission::{content_of, Budget, Content, FileFacts, TreeCheck};
use super::spec::SourceKind;
use crate::serde_helpers::deserialize_default_on_null;

#[derive(Debug, thiserror::Error)]
pub enum SourceWorkspaceError {
    #[error(fmt = gents_protocol::error_chain::held)]
    Store(#[from] ConfigClientError),
    #[error("a stored source document does not decode")]
    Decode(#[from] serde_json::Error),
    #[error("a DID of a source document is not a DID")]
    Did(#[from] identity::Error),
    #[error("tags are refused: at most 16, each [a-z0-9][a-z0-9._-]* with at most one ':' and at most 64 bytes")]
    Tags,
    #[error("spec is refused: it must be a JSON object whose numbers are integers")]
    SpecNotCanonical,
    #[error("spec is not a {kind} spec")]
    Spec {
        kind: SourceKind,
        #[source]
        source: serde_json::Error,
    },
    #[error("path {path:?} is refused")]
    Path { path: String },
    #[error("file {path:?} is refused: {budget:?}")]
    File { path: String, budget: Budget },
    #[error("the workspace's files are refused together: {check:?}")]
    Tree { check: TreeCheck },
    #[error("the workspace's files are over a budget: {budget:?}")]
    Budget { budget: Budget },
    #[error("source workspace {doc_id} does not exist")]
    WorkspaceMissing { doc_id: String },
    #[error("the workspace has no file {path:?}")]
    FileMissing { path: String },
    #[error("a file of the workspace is stored without its path or its document id")]
    FileIndex,
    #[error("file {path:?} holds neither text nor a blob of bytes")]
    FileContent { path: String },
    #[error("the write of {collection} {doc_id} changed no document")]
    NotApplied {
        collection: &'static str,
        doc_id: String,
    },
    #[error("source workspace changed after preview (expected {expected}, got {actual})")]
    DeleteDigestMismatch { expected: String, actual: String },
}

impl TransactionFailure for SourceWorkspaceError {
    fn config_client_error(&self) -> Option<&ConfigClientError> {
        match self {
            Self::Store(error) => Some(error),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceWorkspaceDocument {
    pub workspace_id: String,
    pub node_did: String,
    pub kind: SourceKind,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    pub spec: Value,
    #[serde(default, deserialize_with = "deserialize_default_on_null")]
    pub tags: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_default_on_null")]
    pub membership_rev: u64,
    #[serde(default, deserialize_with = "deserialize_default_on_null")]
    pub file_count: u64,
    pub created_at: String,
    pub updated_at: String,
}

/// One file of a workspace. `blob` is the hex a `Blob` field stores.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceFileDocument {
    #[serde(rename = "_workspaceID")]
    pub workspace_doc_id: String,
    pub path: String,
    pub created_at: String,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub blob: Option<String>,
}

impl SourceFileDocument {
    pub fn content(&self) -> Content {
        content_of(self.text.is_some(), self.blob.is_some())
    }

    /// The bytes the file holds, or nothing when it holds both contents,
    /// neither, or a blob that is not bytes.
    pub fn bytes(&self) -> Option<Vec<u8>> {
        match self.content() {
            Content::Text => self.text.as_ref().map(|text| text.as_bytes().to_vec()),
            Content::Blob => self.blob.as_deref().and_then(blob_bytes),
            Content::Invalid => None,
        }
    }

    pub fn facts(&self) -> FileFacts {
        let bytes = match self.content() {
            Content::Text => self.text.as_ref().map_or(0, String::len),
            Content::Blob => self.blob.as_ref().map_or(0, |hex| hex.len() / 2),
            Content::Invalid => 0,
        };
        FileFacts {
            path: self.path.clone(),
            content: self.content(),
            bytes: bytes as u64,
        }
    }

    pub fn hash(&self) -> Option<String> {
        self.bytes().map(|bytes| content_hash(&bytes))
    }
}

/// What a Node attests about one build, install or retirement of a workspace.
/// `node_doc_id` is the parent the create gate reads; `workspace_doc_id` is
/// provenance and outlives the workspace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceReceiptDocument {
    #[serde(rename = "_nodeID")]
    pub node_doc_id: String,
    #[serde(rename = "_workspaceID")]
    pub workspace_doc_id: String,
    pub receipt_id: String,
    pub attempt_id: String,
    /// The scratch generation of the attempt this receipt records, issued
    /// once per home under the scratch registry's lock: it orders the
    /// Node's own receipts of a workspace.
    pub sequence: u64,
    pub phase: String,
    pub kind: SourceKind,
    pub source_digest: String,
    #[serde(default)]
    pub inputs: Value,
    #[serde(default)]
    pub toolchain: Value,
    pub outcome: String,
    #[serde(default)]
    pub cases: Value,
    #[serde(default)]
    pub checks: Value,
    #[serde(default)]
    pub archive_digest: Option<String>,
    #[serde(default)]
    pub artifact_digest: Option<String>,
    #[serde(default)]
    pub artifact_bytes: Option<u64>,
    #[serde(default)]
    pub build_receipt_id: Option<String>,
    #[serde(default)]
    pub installed_ref: Option<String>,
    pub requester_did: String,
    #[serde(default)]
    pub caused_by_request_doc_id: Option<String>,
    #[serde(default)]
    pub caused_by_tool_call_doc_id: Option<String>,
    pub created_at: String,
}
