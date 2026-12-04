use std::io::{self, Write};
use std::path::{Path, PathBuf};

use gents_protocol::enrollment::EnrollmentRequestRecord;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use vera_embedded::SignedAdministrativeRequest;

use super::{DocumentAcpError, HomeDevice, Result};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PairingJournal {
    pub(super) request: EnrollmentRequestRecord,
    pub(super) registration: serde_json::Value,
    pub(super) device: HomeDevice,
    pub(super) approval: SignedAdministrativeRequest,
    pub(super) sealed: String,
}

impl PairingJournal {
    fn path(data: &Path, request: &EnrollmentRequestRecord) -> PathBuf {
        let id = hex::encode(Sha256::digest(request.request_id.as_bytes()));
        data.join(format!("vera-pairing-{id}.json"))
    }

    pub(super) fn read(data: &Path, request: &EnrollmentRequestRecord) -> Result<Option<Self>> {
        let path = Self::path(data, request);
        let loaded = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<Self>(&bytes).map_err(io::Error::from),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => Err(error),
        };
        let journal = loaded.map_err(|source| DocumentAcpError::Inspect { path, source })?;
        if journal.request != *request {
            return Err(DocumentAcpError::PairingMismatch);
        }
        Ok(Some(journal))
    }

    pub(super) fn stage(&self, data: &Path) -> Result<()> {
        let path = Self::path(data, &self.request);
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
        let path = Self::path(data, request);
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
