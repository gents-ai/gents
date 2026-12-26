//! Immutable signed pending-input commands and runtime-owned terminal receipts.
use crate::{
    enrollment::canonical_domain_payload,
    request_admission::AgentRequestCreate,
    request_input::{
        AttachmentError, AttachmentFile, AttachmentReference, AuthoredRequestInput,
        RequestAttachment,
    },
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const SESSION_INPUT_EDIT_VERSION: u8 = 3;
pub const AUTHORED_QUEUE_EDIT_VERSION: u64 = 3;
pub const STATUS_AUTHORED_QUEUE_EDIT_FIELD: &str = "authored_queue_edit_version";

#[derive(Debug, thiserror::Error)]
pub enum SessionInputEditError {
    #[error("unsupported session input edit version")]
    UnsupportedVersion,
    #[error("empty session input edit identity")]
    EmptyIdentity,
    #[error("empty requester peer identity")]
    EmptyRequesterPeer,
    #[error(transparent)]
    Timestamp(#[from] chrono::ParseError),
    #[error("session input edit expiry must follow issuance")]
    ExpiryNotAfterIssue,
    #[error("invalid session input edit signature length")]
    InvalidSignatureLength,
    #[error("session input edit selects no requests")]
    NoRequestsSelected,
    #[error("message and presigned replacement counts differ")]
    ReplacementCountMismatch,
    #[error("native replacement evidence does not match replacement count")]
    ReplacementEvidenceCountMismatch,
    #[error("replacement credentials do not match replacement count")]
    ReplacementCredentialCountMismatch,
    #[error("replacement signer or physical targets differ from the edit")]
    ReplacementTargetsDiffer,
    #[error("unsupported session input edit receipt version")]
    UnsupportedReceiptVersion,
    #[error("invalid session input edit receipt signature length")]
    InvalidReceiptSignatureLength,
    #[error("replacement receipt identity counts differ")]
    ReceiptIdentityCountMismatch,
    #[error("rejected edit cannot contain replacements")]
    RejectedWithReplacements,
    #[error("session input edit receipt scope differs from intent")]
    ReceiptScopeDiffers,
    #[error("session input edit receipt replacements differ from intent")]
    ReceiptReplacementsDiffer,
}

type Result<T, E = SessionInputEditError> = std::result::Result<T, E>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingMessageEdit<A = AttachmentReference> {
    pub request_doc_id: String,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authored_input: Option<AuthoredRequestInput<A>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingQueueEdit<A = AttachmentReference> {
    pub expected_request_doc_ids: Vec<String>,
    pub selected_request_doc_ids: Vec<String>,
    pub messages: Vec<PendingMessageEdit<A>>,
}

impl PendingQueueEdit<RequestAttachment> {
    /// Splits the edit into the form its author signs and the files its session
    /// stores.
    pub fn freeze(
        self,
    ) -> std::result::Result<(PendingQueueEdit, Vec<AttachmentFile>), AttachmentError> {
        let mut files = Vec::new();
        let messages = self
            .messages
            .into_iter()
            .map(|message| {
                let authored_input = match message.authored_input {
                    Some(authored) => {
                        let (authored, attached) = authored.freeze()?;
                        files.extend(attached);
                        Some(authored)
                    }
                    None => None,
                };
                Ok(PendingMessageEdit {
                    request_doc_id: message.request_doc_id,
                    content: message.content,
                    authored_input,
                })
            })
            .collect::<std::result::Result<_, AttachmentError>>()?;
        let edit = PendingQueueEdit {
            expected_request_doc_ids: self.expected_request_doc_ids,
            selected_request_doc_ids: self.selected_request_doc_ids,
            messages,
        };
        Ok((edit, files))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingQueueReceipt {
    pub request_doc_ids: Vec<String>,
    pub request_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionInputEdit {
    /// A queued promotion applies only while this physical turn is running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_turn_doc_id: Option<String>,
    pub version: u8,
    pub command_id: String,
    pub requester_did: String,
    pub requester_peer_id: Option<String>,
    pub node_did: String,
    pub session_id: String,
    pub session_doc_id: String,
    pub agent_did: String,
    pub agent_doc_id: String,
    pub issued_at: String,
    pub expires_at: String,
    pub edit: PendingQueueEdit,
    pub replacements: Vec<AgentRequestCreate>,
    pub replacement_evidence: Vec<serde_json::Value>,
    /// For each replacement, the request-bound credentials its create carries
    /// for its User on a home whose document access runs on Vera, one for
    /// each policy command it sends (`Identity.UserDelegation.storedCreateCommands`);
    /// empty, or empty for each, on any other home.
    pub replacement_credentials: Vec<Vec<String>>,
    pub signature: Vec<u8>,
}

impl SessionInputEdit {
    pub fn signing_payload(&self) -> Vec<u8> {
        let mut fields = vec![
            self.version.to_string(),
            self.command_id.clone(),
            self.requester_did.clone(),
            self.node_did.clone(),
            self.session_id.clone(),
            self.session_doc_id.clone(),
            self.agent_did.clone(),
            self.agent_doc_id.clone(),
            self.issued_at.clone(),
            self.expires_at.clone(),
        ];
        match &self.requester_peer_id {
            Some(peer) => {
                fields.push("some".into());
                fields.push(peer.clone());
            }
            None => fields.push("none".into()),
        }
        for ids in [
            &self.edit.expected_request_doc_ids,
            &self.edit.selected_request_doc_ids,
        ] {
            fields.push(ids.len().to_string());
            fields.extend(ids.iter().cloned());
        }
        fields.push(self.edit.messages.len().to_string());
        for message in &self.edit.messages {
            fields.push(message.request_doc_id.clone());
            fields.push(message.content.clone());
        }
        if self
            .edit
            .messages
            .iter()
            .any(|message| message.authored_input.is_some())
        {
            fields.push("authored-input-v1".into());
            for message in &self.edit.messages {
                match &message.authored_input {
                    Some(authored) => {
                        fields.push("some".into());
                        fields.push(crate::digest::lower_hex(
                            serde_json::to_vec(authored).expect("authored input serializes"),
                        ));
                    }
                    None => fields.push("none".into()),
                }
            }
        }
        fields.push(self.replacements.len().to_string());
        for replacement in &self.replacements {
            fields.push(crate::digest::lower_hex(replacement.signing_payload()));
            fields.push(crate::digest::lower_hex(&replacement.admission.signature));
        }
        fields.push(self.replacement_evidence.len().to_string());
        for evidence in &self.replacement_evidence {
            fields.push(crate::digest::lower_hex(
                serde_json::to_vec(evidence).expect("native evidence serializes"),
            ));
        }
        fields.push(self.replacement_credentials.len().to_string());
        for credentials in &self.replacement_credentials {
            fields.push(credentials.len().to_string());
            fields.extend(credentials.iter().cloned());
        }
        if let Some(target) = &self.expected_turn_doc_id {
            fields.extend(["expected-turn".into(), target.clone()]);
        }
        canonical_domain_payload(
            "gents-session-input-edit-v2",
            fields.iter().map(String::as_str),
        )
    }

    /// Includes the author's signature so a receipt identifies one exact signed intent.
    pub fn computed_digest(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(canonical_domain_payload(
            "gents-session-input-edit-digest-v1",
            [
                crate::digest::lower_hex(self.signing_payload()),
                crate::digest::lower_hex(&self.signature),
            ]
            .iter()
            .map(String::as_str),
        ));
        format!("sha256:{}", crate::digest::lower_hex(hash.finalize()))
    }

    pub fn validate_shape(&self) -> Result<()> {
        if self.version != SESSION_INPUT_EDIT_VERSION {
            return Err(SessionInputEditError::UnsupportedVersion);
        }
        for value in [
            &self.command_id,
            &self.requester_did,
            &self.node_did,
            &self.session_id,
            &self.session_doc_id,
            &self.agent_did,
            &self.agent_doc_id,
        ] {
            if value.trim().is_empty() {
                return Err(SessionInputEditError::EmptyIdentity);
            }
        }
        if self
            .requester_peer_id
            .as_ref()
            .is_some_and(|peer| peer.trim().is_empty())
        {
            return Err(SessionInputEditError::EmptyRequesterPeer);
        }
        let issued = chrono::DateTime::parse_from_rfc3339(&self.issued_at)?;
        let expires = chrono::DateTime::parse_from_rfc3339(&self.expires_at)?;
        if expires <= issued {
            return Err(SessionInputEditError::ExpiryNotAfterIssue);
        }
        if self.signature.len() != 64 {
            return Err(SessionInputEditError::InvalidSignatureLength);
        }
        if self.edit.selected_request_doc_ids.is_empty() {
            return Err(SessionInputEditError::NoRequestsSelected);
        }
        if self.edit.messages.len() != self.replacements.len() {
            return Err(SessionInputEditError::ReplacementCountMismatch);
        }
        if self.replacement_evidence.len() != self.replacements.len() {
            return Err(SessionInputEditError::ReplacementEvidenceCountMismatch);
        }
        if !self.replacement_credentials.is_empty()
            && self.replacement_credentials.len() != self.replacements.len()
        {
            return Err(SessionInputEditError::ReplacementCredentialCountMismatch);
        }
        if self.replacements.iter().any(|create| {
            create.admission.signer_did != self.requester_did
                || create.node_did != self.node_did
                || create.session_id != self.session_id
                || create.session_doc_id.as_deref() != Some(self.session_doc_id.as_str())
                || create.agent_did != self.agent_did
                || create.agent_doc_id.as_deref() != Some(self.agent_doc_id.as_str())
        }) {
            return Err(SessionInputEditError::ReplacementTargetsDiffer);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionInputEditOutcome {
    Applied,
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionInputEditReceipt {
    pub version: u8,
    pub command_id: String,
    pub command_digest: String,
    pub requester_did: String,
    pub node_did: String,
    pub session_id: String,
    pub outcome: SessionInputEditOutcome,
    pub reason: String,
    pub request_doc_ids: Vec<String>,
    pub request_ids: Vec<String>,
    pub processed_at: String,
    pub signature: Vec<u8>,
}

impl SessionInputEditReceipt {
    pub fn signing_payload(&self) -> Vec<u8> {
        let mut fields = vec![
            self.version.to_string(),
            self.command_id.clone(),
            self.command_digest.clone(),
            self.requester_did.clone(),
            self.node_did.clone(),
            self.session_id.clone(),
            match self.outcome {
                SessionInputEditOutcome::Applied => "applied",
                SessionInputEditOutcome::Rejected => "rejected",
            }
            .into(),
            self.reason.clone(),
            self.processed_at.clone(),
        ];
        for ids in [&self.request_doc_ids, &self.request_ids] {
            fields.push(ids.len().to_string());
            fields.extend(ids.iter().cloned());
        }
        canonical_domain_payload(
            "gents-session-input-edit-receipt-v1",
            fields.iter().map(String::as_str),
        )
    }
    pub fn validate_shape(&self) -> Result<()> {
        if self.version != SESSION_INPUT_EDIT_VERSION {
            return Err(SessionInputEditError::UnsupportedReceiptVersion);
        }
        if self.signature.len() != 64 {
            return Err(SessionInputEditError::InvalidReceiptSignatureLength);
        }
        if self.request_doc_ids.len() != self.request_ids.len() {
            return Err(SessionInputEditError::ReceiptIdentityCountMismatch);
        }
        if self.outcome == SessionInputEditOutcome::Rejected && !self.request_ids.is_empty() {
            return Err(SessionInputEditError::RejectedWithReplacements);
        }
        chrono::DateTime::parse_from_rfc3339(&self.processed_at)?;
        Ok(())
    }

    /// The receipt is signed by `node_did`; verification uses its existing DID owner.
    pub fn validate_for(&self, command: &SessionInputEdit) -> Result<()> {
        self.validate_shape()?;
        if !(self.command_id == command.command_id
            && self.command_digest == command.computed_digest()
            && self.requester_did == command.requester_did
            && self.node_did == command.node_did
            && self.session_id == command.session_id)
        {
            return Err(SessionInputEditError::ReceiptScopeDiffers);
        }
        if self.outcome == SessionInputEditOutcome::Applied
            && self.request_ids
                != command
                    .replacements
                    .iter()
                    .map(|r| r.request_id.clone())
                    .collect::<Vec<_>>()
        {
            return Err(SessionInputEditError::ReceiptReplacementsDiffer);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_edit(ids: &[&str]) -> SessionInputEdit {
        SessionInputEdit {
            expected_turn_doc_id: None,
            version: SESSION_INPUT_EDIT_VERSION,
            command_id: "command".into(),
            requester_did: "author".into(),
            requester_peer_id: None,
            node_did: "node".into(),
            session_id: "session".into(),
            session_doc_id: "session-doc".into(),
            agent_did: "agent".into(),
            agent_doc_id: "agent-doc".into(),
            issued_at: "2026-01-01T00:00:00Z".into(),
            expires_at: "2026-01-01T00:01:00Z".into(),
            edit: PendingQueueEdit {
                expected_request_doc_ids: ids.iter().map(|id| (*id).into()).collect(),
                selected_request_doc_ids: ids.iter().map(|id| (*id).into()).collect(),
                messages: ids
                    .iter()
                    .map(|id| PendingMessageEdit {
                        request_doc_id: (*id).into(),
                        content: "edited".into(),
                        authored_input: None,
                    })
                    .collect(),
            },
            replacements: Vec::new(),
            replacement_evidence: Vec::new(),
            replacement_credentials: Vec::new(),
            signature: vec![1; 64],
        }
    }

    #[test]
    fn signed_edit_binds_native_author_targets_selection_and_graph() {
        use crate::request_admission::{AgentRequestAdmissionRecord, RequestPurpose, RequestScope};
        let mut replacement = AgentRequestCreate::base(
            RequestPurpose::Normal,
            "replacement",
            RequestScope::new("node", "session-user", "agent", "session"),
            "edited",
            "interactive",
            "2026-01-01T00:00:00Z",
            AgentRequestAdmissionRecord::client("author"),
        );
        replacement.session_doc_id = Some("session-doc".into());
        replacement.agent_doc_id = Some("agent-doc".into());
        replacement.admission.signature = vec![1; 64];
        let mut command = base_edit(&["selected"]);
        command.replacements = vec![replacement];
        command.replacement_evidence = vec![serde_json::json!({"signature": [1, 2]})];
        command.validate_shape().unwrap();
        let unbound = command.signing_payload();
        command.expected_turn_doc_id = Some("physical-turn".into());
        let payload = command.signing_payload();
        assert_ne!(unbound, payload);
        let original = serde_json::to_value(&command).unwrap();
        for pointer in [
            "/expected_turn_doc_id",
            "/requester_did",
            "/node_did",
            "/session_id",
            "/session_doc_id",
            "/agent_did",
            "/agent_doc_id",
            "/edit/selected_request_doc_ids/0",
            "/replacements/0/admission/signature/0",
            "/replacement_evidence/0/signature/0",
        ] {
            let mut changed = original.clone();
            let field = changed.pointer_mut(pointer).unwrap();
            *field = if field.is_number() {
                serde_json::json!(3)
            } else {
                serde_json::json!("different")
            };
            let changed: SessionInputEdit = serde_json::from_value(changed).unwrap();
            assert_ne!(changed.signing_payload(), payload, "{pointer}");
        }
        for pointer in ["/session_doc_id", "/agent_did", "/agent_doc_id"] {
            let mut changed = original.clone();
            *changed.pointer_mut(pointer).unwrap() = serde_json::json!("different");
            let changed: SessionInputEdit = serde_json::from_value(changed).unwrap();
            assert!(
                matches!(
                    changed.validate_shape(),
                    Err(SessionInputEditError::ReplacementTargetsDiffer)
                ),
                "{pointer}"
            );
        }
    }

    #[test]
    fn signature_binds_authored_input_to_its_message() {
        let mut command = base_edit(&["one", "two"]);
        let legacy = command.signing_payload();
        let input = crate::request_input::AuthoredRequestInput {
            selected_skill_ids: vec!["review".into()],
            ..Default::default()
        };
        command.edit.messages[0].authored_input = Some(input.clone());
        let first = command.signing_payload();
        assert_ne!(first, legacy);
        command.edit.messages[0].authored_input = None;
        command.edit.messages[1].authored_input = Some(input);
        assert_ne!(first, command.signing_payload());
    }
}
