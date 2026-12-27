//! Session registry, error classification, and prompt input conversion.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use gents_documents::views::agents::AgentList;
use gents_protocol::error_chain::ErrorChain;
use gents_protocol::request_input::{RequestAttachment, RequestInput};
use gents_store::config_client::ConfigAccess;
use nuclei::sync::mpsc;
use rapidhash::RapidHashMap;
use serde_json::{json, Value};

use super::wire::{
    encode_notification, ContentBlock, EmbeddedResource, JsonRpcErrorObject, NewSessionParams,
    NewSessionResult, PromptParams, SessionUpdate, SessionUpdateNotification, INTERNAL_ERROR,
    INVALID_PARAMS, INVALID_REQUEST, METHOD_NOT_FOUND, RESOURCE_NOT_FOUND,
};

#[derive(Debug, thiserror::Error)]
pub enum AcpError {
    #[error("connection is not initialized; call `initialize` first")]
    NotInitialized,
    #[error("connection is already initialized")]
    AlreadyInitialized,
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    #[error("method not found: {0}")]
    MethodNotFound(String),
    #[error("invalid params: {0}")]
    InvalidParams(String),
    #[error("session not found: {0}")]
    SessionNotFound(String),
    #[error("session {0} already has an active prompt turn")]
    SessionBusy(String),
    #[error("turn failed: {0}")]
    TurnFailed(String),
    #[error("runtime error: {0}")]
    Runtime(String),
}

impl AcpError {
    pub(super) fn to_rpc(&self) -> JsonRpcErrorObject {
        let (code, data) = match self {
            Self::NotInitialized
            | Self::AlreadyInitialized
            | Self::InvalidRequest(_)
            | Self::SessionBusy(_) => (INVALID_REQUEST, None),
            Self::MethodNotFound(_) => (METHOD_NOT_FOUND, None),
            Self::InvalidParams(_) => (INVALID_PARAMS, None),
            Self::SessionNotFound(session_id) => {
                (RESOURCE_NOT_FOUND, Some(json!({ "sessionId": session_id })))
            }
            Self::TurnFailed(_) | Self::Runtime(_) => (INTERNAL_ERROR, None),
        };
        JsonRpcErrorObject {
            code,
            message: self.to_string(),
            data,
        }
    }

    pub(super) fn from_err<E>(error: E) -> Self
    where
        E: Into<anyhow::Error>,
    {
        let error = error.into();
        Self::Runtime(ErrorChain(error.as_ref()).to_string())
    }
}

#[derive(Debug, Clone)]
pub(super) struct SessionRecord {
    pub(super) cwd: String,
    pub(super) agent_did: Option<String>,
}

pub(super) struct PreparedPrompt {
    pub(super) session_id: String,
    pub(super) cwd: String,
    pub(super) agent_did: Option<String>,
    pub(super) content: String,
    pub(super) attachments: Vec<RequestAttachment>,
}

pub(super) struct SessionBridge {
    access: ConfigAccess,
    node_did: String,
    default_agent_did: Option<String>,
    local_home: Option<PathBuf>,
    sessions: Mutex<RapidHashMap<String, SessionRecord>>,
}

impl SessionBridge {
    pub(super) fn new(
        access: ConfigAccess,
        node_did: String,
        default_agent_did: Option<String>,
        local_home: Option<PathBuf>,
    ) -> Self {
        Self {
            access,
            node_did,
            default_agent_did,
            local_home,
            sessions: Mutex::new(RapidHashMap::default()),
        }
    }

    pub(super) fn access(&self) -> &ConfigAccess {
        &self.access
    }

    pub(super) fn node_did(&self) -> &str {
        &self.node_did
    }

    pub(super) fn local_home(&self) -> Option<&Path> {
        self.local_home.as_deref()
    }

    pub(super) fn session_known(&self, session_id: &str) -> bool {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(session_id)
    }

    pub(super) fn session_record(&self, session_id: &str) -> Option<SessionRecord> {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session_id)
            .cloned()
    }

    pub(super) fn register_session(&self, session_id: String, record: SessionRecord) {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(session_id, record);
    }

    pub(super) fn validate_cwd(cwd: &str) -> Result<String, AcpError> {
        let trimmed = cwd.trim();
        if trimmed.is_empty() {
            return Err(AcpError::InvalidParams("cwd must not be empty".to_owned()));
        }
        if !Path::new(trimmed).is_absolute() {
            return Err(AcpError::InvalidParams(format!(
                "cwd must be an absolute path: {trimmed}"
            )));
        }
        Ok(trimmed.to_owned())
    }

    pub(super) fn reject_client_mcp_servers(mcp_servers: &[Value]) -> Result<(), AcpError> {
        if !mcp_servers.is_empty() {
            return Err(AcpError::InvalidParams(
                "mcpServers is not supported: Gents configures MCP services at the Node level"
                    .to_owned(),
            ));
        }
        Ok(())
    }

    pub(super) async fn new_session(
        &self,
        params: NewSessionParams,
    ) -> Result<NewSessionResult, AcpError> {
        let cwd = Self::validate_cwd(&params.cwd)?;
        Self::reject_client_mcp_servers(&params.mcp_servers)?;
        let agents = self
            .access
            .read_view(&AgentList::new(&self.node_did))
            .await
            .map_err(AcpError::from_err)?;
        if agents.is_empty() {
            return Err(AcpError::Runtime(
                "this client reads no agent on the node: its access may be revoked or not yet approved"
                    .to_owned(),
            ));
        }
        let session_id = uuid::Uuid::new_v4().to_string();
        self.register_session(
            session_id.clone(),
            SessionRecord {
                cwd,
                agent_did: self.default_agent_did.clone(),
            },
        );
        Ok(NewSessionResult { session_id })
    }

    pub(super) fn prepare_prompt(
        &self,
        session_id: String,
        params: PromptParams,
    ) -> Result<PreparedPrompt, AcpError> {
        let record = self
            .session_record(&session_id)
            .ok_or_else(|| AcpError::SessionNotFound(session_id.clone()))?;
        let (content, attachments) = convert_prompt_blocks(params.prompt)?;
        let probe = RequestInput {
            attachments: attachments.clone(),
            ..RequestInput::default()
        };
        probe
            .validate_attachments()
            .map_err(|error| AcpError::InvalidParams(error.to_string()))?;
        Ok(PreparedPrompt {
            session_id,
            cwd: record.cwd,
            agent_did: record.agent_did,
            content,
            attachments,
        })
    }
}

pub(super) async fn send_update(
    outgoing: &mpsc::Sender<String>,
    session_id: &str,
    update: SessionUpdate,
) {
    let frame = encode_notification(
        "session/update",
        &SessionUpdateNotification {
            session_id: session_id.to_owned(),
            update,
        },
    );
    let _ = outgoing.send(frame).await;
}

pub(super) fn parse_json_or_string(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.to_owned()))
}

pub(super) fn convert_prompt_blocks(
    blocks: Vec<ContentBlock>,
) -> Result<(String, Vec<RequestAttachment>), AcpError> {
    let mut parts = Vec::new();
    let mut attachments = Vec::new();
    for (index, block) in blocks.into_iter().enumerate() {
        match block {
            ContentBlock::Text { text } => {
                if !text.is_empty() {
                    parts.push(text);
                }
            }
            ContentBlock::Resource { resource } => match resource {
                EmbeddedResource::Text { uri, text, .. } => {
                    parts.push(format!("[resource: {uri}]\n{text}"));
                }
                EmbeddedResource::Blob {
                    uri,
                    mime_type,
                    blob,
                } => {
                    let media_type = mime_type.ok_or_else(|| {
                        AcpError::InvalidParams(format!(
                            "embedded binary resource {uri} requires mimeType"
                        ))
                    })?;
                    let name = resource_name_from_uri(Some(&uri), index, "resource");
                    attachments.push(RequestAttachment {
                        name,
                        media_type,
                        data: blob,
                    });
                }
            },
            ContentBlock::ResourceLink {
                uri,
                name,
                title,
                description,
                ..
            } => {
                let label = title
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or(name);
                match description.filter(|desc| !desc.trim().is_empty()) {
                    Some(desc) => parts.push(format!("[resource: {label} ({uri}) — {desc}]")),
                    None => parts.push(format!("[resource: {label} ({uri})]")),
                }
            }
            ContentBlock::Image {
                data,
                mime_type,
                uri,
            } => {
                let name = resource_name_from_uri(uri.as_deref(), index, "image");
                attachments.push(RequestAttachment {
                    name,
                    media_type: mime_type,
                    data,
                });
            }
            ContentBlock::Audio { .. } => {
                return Err(AcpError::InvalidParams(
                    "audio content blocks are not supported".to_owned(),
                ));
            }
        }
    }
    let content = parts.join("\n\n");
    if content.trim().is_empty() && attachments.is_empty() {
        return Err(AcpError::InvalidParams(
            "prompt must contain at least one text, resource, or image block".to_owned(),
        ));
    }
    Ok((content, attachments))
}

fn resource_name_from_uri(uri: Option<&str>, index: usize, prefix: &str) -> String {
    uri.and_then(|value| value.rsplit('/').next())
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{prefix}-{index}"))
}
