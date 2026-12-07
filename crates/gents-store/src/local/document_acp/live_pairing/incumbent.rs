use std::io::{ErrorKind, Read as _, Write as _};
use std::path::Path;

use anyhow::{ensure, Context as _};
use serde::{Deserialize, Serialize};
use vera_embedded::DeviceTransportEvidence;

use super::{DeviceTransportKeys, LivePairingHost, VeraDeploymentAnchor, VeraJoinRequest};
use crate::identity::NodeIdentity;
use crate::local::{home, store_key};

pub(super) const ADMISSION_RECORD: &str = "vera-host-admission.json";
const ADMISSION_MAX_BYTES: usize = vera_node::HybridTermAuthorization::RPC_RESPONSE_BYTES;

/// Public pairing provenance saved in the home data directory at
/// `vera-host-admission.json`. Private credentials stay in the home keyring.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VeraHostAdmission {
    pub anchor: VeraDeploymentAnchor,
    pub request: VeraJoinRequest,
    pub admission: u64,
    pub evidence: DeviceTransportEvidence,
}

/// Read the recorded provenance. A caller must verify the signed request and
/// certified evidence against the installed deployment before using it to open a role.
pub fn recorded_host_admission(data: &Path) -> anyhow::Result<Option<VeraHostAdmission>> {
    let file = match std::fs::File::open(data.join(ADMISSION_RECORD)) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    file.take((ADMISSION_MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= ADMISSION_MAX_BYTES,
        "Vera host admission record is too large"
    );
    Ok(Some(serde_json::from_slice(&bytes)?))
}

/// Admit the running host's locally protected device key under its existing
/// deployment and operator policy.
pub async fn enroll_host(
    home: &Path,
    host: &dyn NodeIdentity,
    account: &dyn NodeIdentity,
) -> anyhow::Result<VeraHostAdmission> {
    let data = home::default_data_dir(home);
    let pairing = LivePairingHost::for_home(&data, host, account).await?;
    let key = store_key::open_home_store_key(home, &data).await?;
    pairing
        .enroll_incumbent(&data, &DeviceTransportKeys::for_home(home, &key))
        .await
}

impl LivePairingHost<'_> {
    pub(super) async fn enroll_incumbent(
        &self,
        data: &Path,
        keys: &DeviceTransportKeys,
    ) -> anyhow::Result<VeraHostAdmission> {
        let (_, state, _) = self.administration(0).await?;
        ensure!(
            self.host.did() != self.account.did()
                && [self.host.did(), self.account.did()].iter().all(|did| state
                    .policy
                    .keys
                    .iter()
                    .any(|operator| operator == *did)),
            "host enrollment requires the recorded host and account operators"
        );
        let request = VeraJoinRequest::stage(keys, self.anchor.genesis_id, self.host).await?;
        let challenge = self.challenge(&request).await?;
        let enrollment = keys.stage(&challenge.transport)?;
        let (admission, evidence) = self.certify_enrollment(&request, &enrollment).await?;
        let record = VeraHostAdmission {
            anchor: challenge.anchor,
            request,
            admission,
            evidence,
        };
        let directory = data.to_owned();
        let bytes = serde_json::to_vec(&record)?;
        ensure!(
            bytes.len() <= ADMISSION_MAX_BYTES,
            "Vera host admission record is too large"
        );
        tokio::task::spawn_blocking(move || publish(&directory, &bytes))
            .await?
            .context("record the certified Vera host admission")?;
        Ok(record)
    }
}

fn publish(data: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut staged = tempfile::NamedTempFile::new_in(data)?;
    staged.write_all(bytes)?;
    staged.as_file().sync_all()?;
    staged.persist(data.join(ADMISSION_RECORD))?;
    #[cfg(unix)]
    std::fs::File::open(data)?.sync_all()?;
    Ok(())
}
