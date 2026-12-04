use std::io::{self, Write};
use std::path::{Path, PathBuf};

use gents_protocol::enrollment::{
    AuthorizationRevisionKind, AuthorizationRevisionRecord, EnrollmentDecisionRecord,
    EnrollmentRequestRecord,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use vera_embedded::SignedAdministrativeRequest;

use super::{DocumentAcpError, HomeDevice, Result};

/// The exact signed enrollment records to publish after Vera admits a device.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairingPublication {
    pub decision: EnrollmentDecisionRecord,
    pub revision: AuthorizationRevisionRecord,
}

impl PairingPublication {
    pub(super) fn validate(&self, request: &EnrollmentRequestRecord) -> Result<()> {
        let invalid = |_| DocumentAcpError::PairingMismatch;
        self.decision
            .validate_against_request(request)
            .map_err(invalid)?;
        self.revision
            .validate_against_approval(request, &self.decision)
            .map_err(invalid)?;
        let issued = chrono::DateTime::parse_from_rfc3339(&request.issued_at)
            .map_err(|_| DocumentAcpError::PairingMismatch)?;
        let expires = chrono::DateTime::parse_from_rfc3339(&request.expires_at)
            .map_err(|_| DocumentAcpError::PairingMismatch)?;
        let decided = chrono::DateTime::parse_from_rfc3339(&self.decision.decided_at)
            .map_err(|_| DocumentAcpError::PairingMismatch)?;
        if self.decision.sealed_answer.is_none()
            || self.revision.kind != AuthorizationRevisionKind::Active
            || self.revision.issued_at != self.decision.decided_at
            || !(issued..=expires).contains(&decided)
        {
            return Err(DocumentAcpError::PairingMismatch);
        }
        let verified = |did: &str, payload: &[u8], signature: &[u8]| {
            crate::identity::verify_did_signature(did, payload, signature)
                .map_err(|_| DocumentAcpError::PairingMismatch)
        };
        if !verified(
            &self.decision.signer_did,
            &self.decision.signing_payload(),
            &self.decision.admin_sig,
        )? || !verified(
            &self.revision.signer_did,
            &self.revision.signing_payload(),
            &self.revision.admin_sig,
        )? {
            return Err(DocumentAcpError::PairingMismatch);
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PairingJournal {
    pub(super) request: EnrollmentRequestRecord,
    pub(super) registration: serde_json::Value,
    pub(super) device: HomeDevice,
    pub(super) approval: SignedAdministrativeRequest,
    pub(super) publication: PairingPublication,
}

impl PairingJournal {
    fn path(data: &Path, request_id: &str) -> PathBuf {
        let id = hex::encode(Sha256::digest(request_id.as_bytes()));
        data.join(format!("vera-pairing-{id}.json"))
    }

    pub(super) fn read(data: &Path, request: &EnrollmentRequestRecord) -> Result<Option<Self>> {
        let Some(journal) = Self::read_id(data, &request.request_id)? else {
            return Ok(None);
        };
        if journal.request != *request {
            return Err(DocumentAcpError::PairingMismatch);
        }
        Ok(Some(journal))
    }

    pub(super) fn read_id(data: &Path, request_id: &str) -> Result<Option<Self>> {
        let path = Self::path(data, request_id);
        let loaded = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<Self>(&bytes).map_err(io::Error::from),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => Err(error),
        };
        let journal = loaded.map_err(|source| DocumentAcpError::Inspect { path, source })?;
        if journal.request.request_id != request_id {
            return Err(DocumentAcpError::PairingMismatch);
        }
        journal.publication.validate(&journal.request)?;
        Ok(Some(journal))
    }

    pub(super) fn stage(&self, data: &Path) -> Result<()> {
        let path = Self::path(data, &self.request.request_id);
        let write = || -> io::Result<()> {
            let mut staged = tempfile::NamedTempFile::new_in(data)?;
            serde_json::to_writer(&mut staged, self)?;
            staged.flush()?;
            staged.as_file().sync_all()?;
            staged
                .persist_noclobber(&path)
                .map_err(|error| error.error)?;
            Self::sync_directory(data)
        };
        write().map_err(|source| DocumentAcpError::Inspect { path, source })
    }

    pub(super) fn remove(data: &Path, request: &EnrollmentRequestRecord) -> Result<()> {
        let path = Self::path(data, &request.request_id);
        match std::fs::remove_file(&path) {
            Ok(()) => Self::sync_directory(data),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
        .map_err(|source| DocumentAcpError::Inspect { path, source })
    }

    fn sync_directory(data: &Path) -> io::Result<()> {
        #[cfg(unix)]
        std::fs::File::open(data)?.sync_all()?;
        #[cfg(not(unix))]
        let _ = data;
        Ok(())
    }
}
